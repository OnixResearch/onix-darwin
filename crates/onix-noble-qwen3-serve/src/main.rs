// SPDX-License-Identifier: Apache-2.0

//! `onix-noble-qwen3-serve`: 100% Cryptographically Admitted Universal Noble `.npkg` v3 +
//! 35-Shader `NFAT` v3 Inference, Speculative Decoding, Verified Tool & RLVR Autotune Server
//! for Apple M2 Ultra (`britton-mac-pro`).

mod admit;
mod metal;
mod qwen3;
mod tokenizer;
mod vulkan;
mod wave100x;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::admit::{
    admit_noble_bundle, admit_noble_metal_bundle, verify_and_exec_npkg_v3,
    NobleAdmissionAttestation,
};
use crate::qwen3::{ModelConfig, NobleQwen3Engine};
use crate::tokenizer::BpeTokenizer;

struct AppState {
    bundle_dir: PathBuf,
    model_id: String,
    device_name: String,
    model_config: ModelConfig,
    draft_config: Option<ModelConfig>,
    stop_token_ids: Vec<u32>,
    attestation: NobleAdmissionAttestation,
    tokenizer: BpeTokenizer,
    engine: Mutex<NobleQwen3Engine>,
    draft_engine: Option<Mutex<NobleQwen3Engine>>,
    suffix_spec_enabled: bool,
    last_decode_tok_s: Mutex<f64>,
    last_spec_accepted: Mutex<f64>,
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn decode_hex(s: &str) -> Result<Vec<u8>, String> {
    let clean = s.trim();
    if !clean.len().is_multiple_of(2) {
        return Err("odd hex length".into());
    }
    let bytes = clean.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16).ok_or("invalid hex char")?;
        let lo = (pair[1] as char).to_digit(16).ok_or("invalid hex char")?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

fn write_http(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn handle_client(mut stream: TcpStream, state: Arc<AppState>) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 {
        write_http(&mut stream, "400 Bad Request", "application/json", r#"{"error":"bad request"}"#);
        return;
    }
    let method = parts[0];
    let path = parts[1].split('?').next().unwrap_or(parts[1]);

    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse::<usize>().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_len.min(8 * 1024 * 1024)];
    if content_len > 0 && reader.read_exact(&mut body).is_err() {
        write_http(&mut stream, "400 Bad Request", "application/json", r#"{"error":"truncated body"}"#);
        return;
    }

    match (method, path) {
        ("GET", "/health") | ("GET", "/noble/attestation") => {
            let (toks, disps, rc_entries, rc_hits, rc_hit_toks) = {
                let eng = state.engine.lock().expect("engine lock");
                let (e, h, ht) = eng.radix_cache_stats();
                (
                    eng.total_tokens.load(Ordering::Relaxed),
                    eng.total_noble_dispatches.load(Ordering::Relaxed),
                    e,
                    h,
                    ht,
                )
            };
            let last_tps = *state.last_decode_tok_s.lock().expect("tps lock");
            let last_acc = *state.last_spec_accepted.lock().expect("acc lock");
            let payload = json!({
                "status": "ok",
                "engine": "onix-noble-qwen3-serve (100% Noble .npkg v3 + 53-shader Borealis SPIR-V NFAT v3 [28/53 .nssa.gpu] + 29-shader Native Apple Metal 3.1 MSL NFAT v3, DeepSeek Absorbed MLA + CoopMat/simdgroup_matrix 16x32 + Fused MoE + Continuous Batching + Radix Q4-KV + Suffix SpecDecode + Verified Tool + RLVR)",
                "model_id": state.model_id,
                "model_config": state.model_config,
                "draft_model_config": state.draft_config,
                "vulkan_device": state.device_name,
                "attestation": state.attestation,
                "live_telemetry": {
                    "total_tokens_generated": toks,
                    "total_noble_shader_dispatches": disps,
                    "last_decode_tok_s": (last_tps * 100.0).round() / 100.0,
                    "last_spec_mean_accepted": last_acc,
                    "speculative_decoding_active": state.draft_engine.is_some() || state.suffix_spec_enabled,
                    "suffix_spec_enabled": state.suffix_spec_enabled,
                    "radix_kv_entries": rc_entries,
                    "radix_kv_hits": rc_hits,
                    "radix_kv_hit_tokens": rc_hit_toks
                }
            });
            write_http(&mut stream, "200 OK", "application/json", &payload.to_string());
        }
        ("GET", "/v1/models") => {
            let payload = json!({
                "object": "list",
                "data": [{
                    "id": state.model_id,
                    "object": "model",
                    "created": unix_secs(),
                    "owned_by": "noble-lang-pcc-v3"
                }]
            });
            write_http(&mut stream, "200 OK", "application/json", &payload.to_string());
        }
        ("POST", "/v1/noble/verify-and-exec") => {
            let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let op = req_json["op"].as_str().unwrap_or("amx_v2_int4_lut_and_xnor1b");
            let candidate_bytes: Option<Vec<u8>> = if let Some(hex_str) = req_json["npkg_hex"].as_str() {
                match decode_hex(hex_str) {
                    Ok(b) => Some(b),
                    Err(e) => {
                        write_http(&mut stream, "400 Bad Request", "application/json", &json!({"error": e}).to_string());
                        return;
                    }
                }
            } else if let Some(tamper_idx) = req_json["tamper_byte_index"].as_u64() {
                // Live adversarial forgery test: mutate 1 byte of the real .npkg v3 and prove fail-closed 403!
                match std::fs::read(state.bundle_dir.join("noble_qwen3_m2_ultra.npkg")) {
                    Ok(mut b) => {
                        let idx = (tamper_idx as usize).min(b.len().saturating_sub(1));
                        b[idx] ^= 0x01;
                        Some(b)
                    }
                    Err(e) => {
                        write_http(&mut stream, "500 Internal Server Error", "application/json", &json!({"error": e.to_string()}).to_string());
                        return;
                    }
                }
            } else {
                None
            };
            match verify_and_exec_npkg_v3(&state.bundle_dir, candidate_bytes.as_deref(), op) {
                Ok(receipt) => write_http(&mut stream, "200 OK", "application/json", &receipt.to_string()),
                Err(reason) => write_http(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    &json!({"admitted": false, "fail_closed": true, "error": reason}).to_string(),
                ),
            }
        }
        ("GET", "/v1/noble/bench-sub4bit") => {
            let eng = state.engine.lock().expect("engine lock");
            match eng.bench_sub4bit_silicon() {
                Ok(res) => write_http(&mut stream, "200 OK", "application/json", &res.to_string()),
                Err(e) => write_http(&mut stream, "500 Internal Server Error", "application/json", &json!({"error": e}).to_string()),
            }
        }
        ("POST", "/v1/noble/bench-batch") => {
            let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let prompt = req_json["prompt"]
                .as_str()
                .unwrap_or("Write a concise Rust fn fib(n: u32) -> u64.");
            let steps = req_json["decode_steps"].as_u64().unwrap_or(24).clamp(8, 64) as usize;
            let formatted = state.tokenizer.format_chat(&[("user".to_string(), prompt.to_string())], true);
            let ids = state.tokenizer.encode(&formatted);
            let eng = state.engine.lock().expect("engine lock");
            match eng.bench_continuous_batch(&ids, steps) {
                Ok(res) => write_http(&mut stream, "200 OK", "application/json", &res.to_string()),
                Err(e) => write_http(&mut stream, "500 Internal Server Error", "application/json", &json!({"error": e}).to_string()),
            }
        }
        ("POST", "/v1/noble/autotune") => {
            let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let prompt = req_json["prompt"]
                .as_str()
                .unwrap_or("Explain how Vulkan subgroup operations accelerate quantized GEMV on Apple Silicon in 3 sentences.");
            let gen_len = req_json["gen_tokens"].as_u64().unwrap_or(32).clamp(8, 128) as usize;
            let formatted = state.tokenizer.format_chat(&[("user".to_string(), prompt.to_string())], true);
            let ids = state.tokenizer.encode(&formatted);
            let mut eng = state.engine.lock().expect("engine lock");
            match eng.run_rlvr_autotune(&ids, gen_len) {
                Ok(receipt) => write_http(&mut stream, "200 OK", "application/json", &receipt.to_string()),
                Err(e) => write_http(&mut stream, "500 Internal Server Error", "application/json", &json!({"error": e}).to_string()),
            }
        }
        ("POST", "/v1/chat/completions") => {
            let req_json: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    write_http(&mut stream, "400 Bad Request", "application/json", &json!({"error": e.to_string()}).to_string());
                    return;
                }
            };
            let max_tokens = req_json["max_tokens"].as_u64().unwrap_or(128).clamp(1, 1024) as usize;
            let stream_mode = req_json["stream"].as_bool().unwrap_or(false);
            let use_spec = req_json["speculative"].as_bool().unwrap_or(true);
            let use_cache = req_json["prefix_cache"].as_bool().unwrap_or(true);
            let mut msgs: Vec<(String, String)> = Vec::new();
            if let Some(arr) = req_json["messages"].as_array() {
                for m in arr {
                    let role = m["role"].as_str().unwrap_or("user").to_string();
                    let content = m["content"].as_str().unwrap_or("").to_string();
                    msgs.push((role, content));
                }
            }
            if msgs.is_empty() {
                write_http(&mut stream, "400 Bad Request", "application/json", r#"{"error":"messages required"}"#);
                return;
            }
            let prompt_text = state.tokenizer.format_chat(&msgs, true);
            let prompt_ids = state.tokenizer.encode(&prompt_text);
            let prompt_len = prompt_ids.len();
            let req_id = format!("chatcmpl-noble-{}", unix_secs());

            if stream_mode {
                let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
                if stream.write_all(hdr.as_bytes()).is_err() {
                    return;
                }
            }

            let eng = state.engine.lock().expect("engine lock");
            let disp_before = eng.total_noble_dispatches.load(Ordering::Relaxed);
            let (gen_ids, prefill_ms, prefix_hit_toks, dec_tps, mean_spec_acc) = if use_spec && !stream_mode && let Some(ref draft_mtx) = state.draft_engine {
                let draft = draft_mtx.lock().expect("draft lock");
                match eng.speculative_generate(&draft, &prompt_ids, max_tokens, &state.stop_token_ids) {
                    Ok((ids, stats)) => (ids, stats.prefill_ms, stats.prefix_cache_hit_tokens, stats.decode_tok_s, stats.mean_accepted_per_step),
                    Err(e) => {
                        write_http(&mut stream, "500 Internal Server Error", "application/json", &json!({"error": e}).to_string());
                        return;
                    }
                }
            } else if use_spec && !stream_mode && state.suffix_spec_enabled && (eng.config.kv_quant_q4 || eng.config.mla_latent_absorb) {
                match eng.suffix_speculative_generate(&prompt_ids, max_tokens, &state.stop_token_ids, use_cache) {
                    Ok((ids, stats)) => (ids, stats.prefill_ms, stats.prefix_cache_hit_tokens, stats.decode_tok_s, stats.mean_accepted_per_step),
                    Err(e) => {
                        write_http(&mut stream, "500 Internal Server Error", "application/json", &json!({"error": e}).to_string());
                        return;
                    }
                }
            } else {
                let t_prefill = Instant::now();
                let (first_tok, hit_toks) = match eng.prefill_and_sample_with_cache(&prompt_ids, use_cache) {
                    Ok(t) => t,
                    Err(e) => {
                        if !stream_mode {
                            write_http(&mut stream, "500 Internal Server Error", "application/json", &json!({"error": e}).to_string());
                        }
                        return;
                    }
                };
                let pf_ms = t_prefill.elapsed().as_secs_f64() * 1000.0;
                let mut gids = Vec::with_capacity(max_tokens);
                let mut cur_tok = first_tok;
                let mut pos = prompt_len;
                let t_dec = Instant::now();
                for step in 0..max_tokens {
                    if state.stop_token_ids.contains(&cur_tok) {
                        break;
                    }
                    gids.push(cur_tok);
                    if stream_mode {
                        let piece = state.tokenizer.decode_token(cur_tok);
                        let chunk = json!({
                            "id": req_id,
                            "object": "chat.completion.chunk",
                            "created": unix_secs(),
                            "model": state.model_id,
                            "choices": [{"index": 0, "delta": {"content": piece}, "finish_reason": Value::Null}]
                        });
                        let frame = format!("data: {chunk}\n\n");
                        if stream.write_all(frame.as_bytes()).is_err() || stream.flush().is_err() {
                            break;
                        }
                    }
                    if step + 1 >= max_tokens || pos >= eng.max_seq {
                        break;
                    }
                    match eng.decode_step(cur_tok, pos) {
                        Ok(next) => { cur_tok = next; pos += 1; }
                        Err(_) => break,
                    }
                }
                let dec_s = t_dec.elapsed().as_secs_f64();
                let decode_toks = gids.len().saturating_sub(1);
                let tps = if dec_s > 0.0 && decode_toks > 0 { (decode_toks as f64) / dec_s } else { 0.0 };
                (gids, pf_ms, hit_toks, tps, 0.0)
            };
            let disp_used = eng.total_noble_dispatches.load(Ordering::Relaxed) - disp_before;
            drop(eng);

            if dec_tps > 0.0 {
                *state.last_decode_tok_s.lock().expect("tps lock") = dec_tps;
            }
            if mean_spec_acc > 0.0 {
                *state.last_spec_accepted.lock().expect("acc lock") = mean_spec_acc;
            }
            eprintln!(
                "[onix-noble-qwen3-serve] prompt={prompt_len}t (hit={prefix_hit_toks}t, {prefill_ms:.1}ms) gen={}t ({dec_tps:.2} tok/s, spec_acc={mean_spec_acc:.2}) noble_dispatches={disp_used}",
                gen_ids.len()
            );

            if stream_mode {
                let done = json!({
                    "id": req_id,
                    "object": "chat.completion.chunk",
                    "created": unix_secs(),
                    "model": state.model_id,
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
                });
                let _ = stream.write_all(format!("data: {done}\n\ndata: [DONE]\n\n").as_bytes());
                let _ = stream.flush();
            } else {
                let text = state.tokenizer.decode(&gen_ids);
                let resp = json!({
                    "id": req_id,
                    "object": "chat.completion",
                    "created": unix_secs(),
                    "model": state.model_id,
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": text},
                        "finish_reason": "stop"
                    }],
                    "usage": {
                        "prompt_tokens": prompt_len,
                        "completion_tokens": gen_ids.len(),
                        "total_tokens": prompt_len + gen_ids.len()
                    },
                    "noble_proof": {
                        "npkg_v3_blake3": state.attestation.npkg_v3_blake3,
                        "nfat_v3_blake3": state.attestation.nfat_v3_blake3,
                        "noble_shader_dispatches": disp_used,
                        "prefill_ms": (prefill_ms * 10.0).round() / 10.0,
                        "prefix_cache_hit_tokens": prefix_hit_toks,
                        "decode_tok_s": (dec_tps * 100.0).round() / 100.0,
                        "kv_quant": if state.model_config.mla_latent_absorb { "mla_latent_fp32" } else if state.model_config.kv_quant_q4 { "q4" } else { "fp32" },
                        "moe_expert_bits": state.model_config.moe_expert_bits,
                        "spec_mean_accepted": mean_spec_acc
                    }
                });
                write_http(&mut stream, "200 OK", "application/json", &resp.to_string());
            }
        }
        _ => write_http(&mut stream, "404 Not Found", "application/json", r#"{"error":"not found"}"#),
    }
}

fn main() -> Result<(), String> {
    let mut bundle_dir = PathBuf::from("/var/lib/noble-qwen3-serve/bundle");
    let mut model_dir = PathBuf::from("/nix/store/7ycvwdnzvlar60l66sw8i9dms4czkcl9-mlx-review-assets/model");
    let mut draft_model_dir: Option<PathBuf> = None;
    let mut tokenizer_path: Option<PathBuf> = None;
    let mut bind = "127.0.0.1:13306".to_string();
    let mut model_id = "noble/qwen3-4b-4bit".to_string();
    let mut max_seq = 1024usize;
    let mut kv_quant_q4 = false;
    let mut moe_expert_quant_q2 = false;
    let mut kv_cache_dir: Option<PathBuf> = None;
    let mut suffix_spec_enabled = true;
    let mut prompt_once: Option<String> = None;
    let mut max_gen_once = 96usize;
    let mut profile_mode = std::env::var("NOBLE_PROFILE").is_ok();
    let mut verify_spec_parity = false;
    let mut verify_suffix_spec_parity = false;
    let mut bench_sub4bit = false;
    let mut bench_batch = false;
    let mut autotune_mode = false;
    let mut verify_metal_bundle = false;

    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--bundle-dir" => { i += 1; bundle_dir = PathBuf::from(&args[i]); }
            "--model-dir" => { i += 1; model_dir = PathBuf::from(&args[i]); }
            "--draft-model-dir" => { i += 1; draft_model_dir = Some(PathBuf::from(&args[i])); }
            "--tokenizer-path" => { i += 1; tokenizer_path = Some(PathBuf::from(&args[i])); }
            "--kv-cache-dir" => { i += 1; kv_cache_dir = Some(PathBuf::from(&args[i])); }
            "--bind" => { i += 1; bind = args[i].clone(); }
            "--model-id" => { i += 1; model_id = args[i].clone(); }
            "--max-seq" => { i += 1; max_seq = args[i].parse().map_err(|e| format!("max-seq: {e}"))?; }
            "--kv-quant" => {
                i += 1;
                kv_quant_q4 = match args[i].as_str() {
                    "q4" => true,
                    "fp32" => false,
                    other => return Err(format!("unknown --kv-quant {other} (expected fp32 or q4)")),
                };
            }
            "--moe-expert-quant" => {
                i += 1;
                moe_expert_quant_q2 = match args[i].as_str() {
                    "q2" => true,
                    "q4" => false,
                    other => return Err(format!("unknown --moe-expert-quant {other} (expected q4 or q2)")),
                };
            }
            "--suffix-spec" => { suffix_spec_enabled = true; }
            "--no-suffix-spec" => { suffix_spec_enabled = false; }
            "--prompt" => { i += 1; prompt_once = Some(args[i].clone()); }
            "--max-tokens" => { i += 1; max_gen_once = args[i].parse().map_err(|e| format!("max-tokens: {e}"))?; }
            "--profile" => { profile_mode = true; }
            "--verify-spec-parity" => { verify_spec_parity = true; }
            "--verify-suffix-spec-parity" => { verify_suffix_spec_parity = true; }
            "--bench-sub4bit" => { bench_sub4bit = true; }
            "--bench-batch" => { bench_batch = true; }
            "--autotune" => { autotune_mode = true; }
            "--verify-metal-bundle" => { verify_metal_bundle = true; }
            other => return Err(format!("unknown arg: {other}")),
        }
        i += 1;
    }

    if verify_metal_bundle {
        let admitted_metal = admit_noble_metal_bundle(&bundle_dir)?;
        assert_eq!(
            admitted_metal.metal_msl_by_arch.len(),
            admitted_metal.attestation.metal_shaders.len()
        );
        for &arch_id in admitted_metal.metal_msl_by_arch.keys() {
            if metal::lookup_metal_contract(arch_id).is_none() {
                return Err(format!("FAIL-CLOSED: missing Metal contract for arch_id={arch_id}"));
            }
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&admitted_metal.attestation)
                .map_err(|e| format!("serialize metal attestation: {e}"))?
        );
        return Ok(());
    }

    eprintln!("[onix-noble-qwen3-serve] Step 1/3: Fail-closed Lean 4.35 + LMS .npkg v3 & 53-shader SPIR-V + 29-shader Metal 3.1 NFAT v3 admission...");
    let admitted = admit_noble_bundle(&bundle_dir)?;
    eprintln!(
        "[onix-noble-qwen3-serve] ADMITTED: npkg={}B (b3={}) spirv_nfat3={}B (b3={}) spirv_shaders={} metal_nfat3={}B (metal_shaders={} pinned={}) lean4_replay={:.2}ms symbols={} tamper_rejected={} amx_wx={} (lut_err={} xnor_err={})",
        admitted.attestation.npkg_v3_bytes,
        &admitted.attestation.npkg_v3_blake3[..16],
        admitted.attestation.nfat_v3_bytes,
        &admitted.attestation.nfat_v3_blake3[..16],
        admitted.attestation.shaders.len(),
        admitted.attestation.metal_nfat_v3_bytes.unwrap_or(0),
        admitted.attestation.metal_shaders_admitted,
        admitted.attestation.lms_pinned_metal_nfat_match,
        admitted.attestation.lean4_replay_ms,
        admitted.attestation.lean4_replayed_symbols,
        admitted.attestation.tamper_self_test_rejected,
        admitted.attestation.amx_wx_rx_executed,
        admitted.attestation.amx_wx_int4_lut_max_abs_err,
        admitted.attestation.amx_wx_xnor_1bit_max_abs_err,
    );

    let tok_file = tokenizer_path.unwrap_or_else(|| model_dir.join("tokenizer.json"));
    eprintln!(
        "[onix-noble-qwen3-serve] Step 2/3: Loading BPE tokenizer ({}) & target model ({}) into Borealis Vulkan GPU...",
        tok_file.display(),
        model_dir.display()
    );
    let tokenizer = BpeTokenizer::from_file(&tok_file)?;
    let mut engine = NobleQwen3Engine::load(
        &model_dir,
        &admitted,
        max_seq,
        kv_quant_q4,
        moe_expert_quant_q2,
        kv_cache_dir.clone(),
    )?;
    let device_name = engine.vk.device_name.clone();
    let model_config = engine.config.clone();
    let stop_token_ids = tokenizer.stop_token_ids(&model_config.eos_token_ids);

    let (draft_engine_opt, draft_config) = if let Some(ref ddir) = draft_model_dir {
        eprintln!("[onix-noble-qwen3-serve] Loading speculative draft model ({})...", ddir.display());
        let d_eng = NobleQwen3Engine::load(ddir, &admitted, max_seq, kv_quant_q4, false, None)?;
        let d_cfg = d_eng.config.clone();
        (Some(d_eng), Some(d_cfg))
    } else {
        (None, None)
    };
    eprintln!(
        "[onix-noble-qwen3-serve] GPU READY: device=\"{device_name}\" max_seq={max_seq} kv_q4={kv_quant_q4} moe_q2={moe_expert_quant_q2} suffix_spec={suffix_spec_enabled} spec_draft={}",
        draft_config.is_some()
    );

    if bench_sub4bit {
        let res = engine.bench_sub4bit_silicon()?;
        println!("NOBLE_SUB4BIT_BENCH: {res}");
        return Ok(());
    }
    if bench_batch {
        let p = prompt_once.as_deref().unwrap_or("Write a concise Rust fn fib(n: u32) -> u64.");
        let formatted = tokenizer.format_chat(&[("user".to_string(), p.to_string())], true);
        let ids = tokenizer.encode(&formatted);
        let res = engine.bench_continuous_batch(&ids, 24)?;
        println!("NOBLE_BATCH_BENCH: {res}");
        return Ok(());
    }
    if profile_mode {
        engine.profile_breakdown()?;
        return Ok(());
    }
    if autotune_mode {
        let p = prompt_once.as_deref().unwrap_or("Explain how Vulkan subgroup operations accelerate quantized GEMV on Apple Silicon in 3 sentences.");
        let formatted = tokenizer.format_chat(&[("user".to_string(), p.to_string())], true);
        let ids = tokenizer.encode(&formatted);
        let receipt = engine.run_rlvr_autotune(&ids, 48)?;
        println!("NOBLE_RLVR_AUTOTUNE: {receipt}");
        return Ok(());
    }

    if let Some(user_prompt) = prompt_once {
        let formatted = tokenizer.format_chat(&[("user".to_string(), user_prompt)], true);
        let ids = tokenizer.encode(&formatted);
        if verify_suffix_spec_parity {
            // 1. Measure our fastest single-token decode (GemvMode::Auto) for honest speedup comparison
            let mut vanilla_ids = Vec::new();
            let t_v0 = Instant::now();
            let mut t = engine.prefill_and_sample(&ids)?;
            let v_pf_ms = t_v0.elapsed().as_secs_f64() * 1000.0;
            let t_vd = Instant::now();
            for (step, pos) in (0..max_gen_once).zip(ids.len()..) {
                if stop_token_ids.contains(&t) { break; }
                vanilla_ids.push(t);
                if step + 1 >= max_gen_once || pos >= max_seq { break; }
                t = engine.decode_step(t, pos)?;
            }
            let v_tps = if vanilla_ids.len() > 1 { ((vanilla_ids.len() - 1) as f64) / t_vd.elapsed().as_secs_f64() } else { 0.0 };

            // 2. Measure exact B=1 batch_decode_step reference (same arch_id=43+44+45 FP32 reduction order)
            let mut b1_ids = Vec::new();
            let mut bt = engine.prefill_and_sample(&ids)?;
            let t_b1d = Instant::now();
            for (step, pos) in (0..max_gen_once).zip(ids.len()..) {
                if stop_token_ids.contains(&bt) { break; }
                b1_ids.push(bt);
                if step + 1 >= max_gen_once || pos >= max_seq { break; }
                bt = engine.batch_decode_step(&[bt], &[pos as u32], &[0], true)?[0];
            }
            let b1_tps = if b1_ids.len() > 1 { ((b1_ids.len() - 1) as f64) / t_b1d.elapsed().as_secs_f64() } else { 0.0 };

            // 3. Measure cold (miss + insert) AND warm (Radix Q4-KV prefix cache hit!) suffix-speculative runs
            let (spec_ids, stats_cold) = engine.suffix_speculative_generate(&ids, max_gen_once, &stop_token_ids, true)?;
            let (spec_ids_warm, stats_warm) = engine.suffix_speculative_generate(&ids, max_gen_once, &stop_token_ids, true)?;
            let parity_b1 = b1_ids == spec_ids;
            let parity_radix = spec_ids == spec_ids_warm;
            if !parity_b1 || !parity_radix {
                return Err(format!(
                    "FAIL-CLOSED SUFFIX SPEC PARITY MISMATCH: b1_parity={parity_b1} radix_parity={parity_radix} b1_len={} cold_len={} warm_len={}",
                    b1_ids.len(),
                    spec_ids.len(),
                    spec_ids_warm.len(),
                ));
            }
            println!(
                "NOBLE_SUFFIX_SPEC_PARITY: model={} vanilla_auto={:.2} tok/s (pf={:.1}ms) b1_ref={:.2} tok/s suffix_spec_cold={:.2} tok/s (pf={:.1}ms hit={}t) suffix_spec_warm={:.2} tok/s (pf={:.1}ms hit={}t) verify_steps={} mean_acc={:.2} parity_b1=true parity_radix=true speedup_vs_auto={:.2}x speedup_vs_b1={:.2}x\nREPLY: {}",
                model_id,
                v_tps,
                v_pf_ms,
                b1_tps,
                stats_cold.decode_tok_s,
                stats_cold.prefill_ms,
                stats_cold.prefix_cache_hit_tokens,
                stats_warm.decode_tok_s,
                stats_warm.prefill_ms,
                stats_warm.prefix_cache_hit_tokens,
                stats_warm.target_verify_steps,
                stats_warm.mean_accepted_per_step,
                if v_tps > 0.0 { stats_warm.decode_tok_s / v_tps } else { 1.0 },
                if b1_tps > 0.0 { stats_warm.decode_tok_s / b1_tps } else { 1.0 },
                tokenizer.decode(&spec_ids_warm),
            );
            return Ok(());
        }
        if let Some(ref draft) = draft_engine_opt {
            // Optional shift-left greedy parity check against vanilla sequential decode
            let vanilla_ids = if verify_spec_parity {
                let mut v = Vec::new();
                let mut t = engine.prefill_and_sample(&ids)?;
                for (step, pos) in (0..max_gen_once).zip(ids.len()..) {
                    if stop_token_ids.contains(&t) { break; }
                    v.push(t);
                    if step + 1 >= max_gen_once || pos >= max_seq { break; }
                    t = engine.decode_step(t, pos)?;
                }
                Some(v)
            } else {
                None
            };
            let (gen_ids, stats) = engine.speculative_generate(draft, &ids, max_gen_once, &stop_token_ids)?;
            let parity = vanilla_ids.as_ref().map(|v| *v == gen_ids);
            if parity == Some(false) {
                return Err(format!(
                    "FAIL-CLOSED SPEC PARITY MISMATCH: vanilla_len={} spec_len={}",
                    vanilla_ids.as_ref().map_or(0, Vec::len),
                    gen_ids.len()
                ));
            }
            println!(
                "NOBLE_SPEC_ONCE: model={} prompt={}t ({:.1}ms) gen={}t ({:.2} tok/s) steps={} mean_acc={:.2} parity={:?}\nREPLY: {}",
                model_id,
                ids.len(),
                stats.prefill_ms,
                gen_ids.len(),
                stats.decode_tok_s,
                stats.target_verify_steps,
                stats.mean_accepted_per_step,
                parity,
                tokenizer.decode(&gen_ids)
            );
            return Ok(());
        }

        let t0 = Instant::now();
        let mut tok = engine.prefill_and_sample(&ids)?;
        let pf_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t_dec = Instant::now();
        let mut gen_ids = Vec::new();
        for (step, pos) in (0..max_gen_once).zip(ids.len()..) {
            if stop_token_ids.contains(&tok) { break; }
            gen_ids.push(tok);
            if step + 1 >= max_gen_once || pos >= max_seq { break; }
            tok = engine.decode_step(tok, pos)?;
        }
        let dec_s = t_dec.elapsed().as_secs_f64();
        let tps = if dec_s > 0.0 && gen_ids.len() > 1 { ((gen_ids.len() - 1) as f64) / dec_s } else { 0.0 };
        println!(
            "NOBLE_GENERIC_ONCE: model={} ({}L/H={}/moe={}/kv_q4={}) prompt={}t ({:.1}ms) gen={}t ({:.2} tok/s) dispatches={}\nREPLY: {}",
            model_id,
            model_config.num_hidden_layers,
            model_config.hidden_size,
            model_config.is_moe,
            kv_quant_q4,
            ids.len(),
            pf_ms,
            gen_ids.len(),
            tps,
            engine.total_noble_dispatches.load(Ordering::Relaxed),
            tokenizer.decode(&gen_ids)
        );
        return Ok(());
    }

    eprintln!("[onix-noble-qwen3-serve] Step 3/3: Listening on http://{bind} (model_id={model_id})");
    let state = Arc::new(AppState {
        bundle_dir,
        model_id,
        device_name,
        model_config,
        draft_config,
        stop_token_ids,
        attestation: admitted.attestation,
        tokenizer,
        engine: Mutex::new(engine),
        draft_engine: draft_engine_opt.map(Mutex::new),
        suffix_spec_enabled,
        last_decode_tok_s: Mutex::new(0.0),
        last_spec_accepted: Mutex::new(0.0),
    });
    let listener = TcpListener::bind(&bind).map_err(|e| format!("bind {bind}: {e}"))?;
    for stream in listener.incoming().flatten() {
        let _ = stream.set_nodelay(true);
        let st = Arc::clone(&state);
        std::thread::spawn(move || handle_client(stream, st));
    }
    Ok(())
}
