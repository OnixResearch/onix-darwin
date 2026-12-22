// SPDX-License-Identifier: Apache-2.0

//! `onix-noble-qwen3-serve`: 100% Cryptographically Admitted Noble `.npkg` v3 + `NFAT` v3
//! Qwen3-4B-4bit Inference Server for Apple M2 Ultra (`britton-mac-pro`).

mod admit;
mod qwen3;
mod tokenizer;
mod vulkan;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::admit::{admit_noble_bundle, NobleAdmissionAttestation};
use crate::qwen3::{ModelConfig, NobleQwen3Engine};
use crate::tokenizer::BpeTokenizer;

struct AppState {
    model_id: String,
    device_name: String,
    model_config: ModelConfig,
    stop_token_ids: Vec<u32>,
    attestation: NobleAdmissionAttestation,
    tokenizer: BpeTokenizer,
    engine: Mutex<NobleQwen3Engine>,
    last_decode_tok_s: Mutex<f64>,
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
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
    let mut body = vec![0u8; content_len.min(4 * 1024 * 1024)];
    if content_len > 0 && reader.read_exact(&mut body).is_err() {
        write_http(&mut stream, "400 Bad Request", "application/json", r#"{"error":"truncated body"}"#);
        return;
    }

    match (method, path) {
        ("GET", "/health") | ("GET", "/noble/attestation") => {
            let (toks, disps) = {
                let eng = state.engine.lock().expect("engine lock");
                (
                    eng.total_tokens.load(Ordering::Relaxed),
                    eng.total_noble_dispatches.load(Ordering::Relaxed),
                )
            };
            let last_tps = *state.last_decode_tok_s.lock().expect("tps lock");
            let payload = json!({
                "status": "ok",
                "engine": "onix-noble-qwen3-serve (100% Noble .npkg v3 + 29-shader generic NFAT v3 SPIR-V 1.5, zero Python/MLX/llama.cpp)",
                "model_id": state.model_id,
                "model_config": state.model_config,
                "vulkan_device": state.device_name,
                "attestation": state.attestation,
                "live_telemetry": {
                    "total_tokens_generated": toks,
                    "total_noble_shader_dispatches": disps,
                    "last_decode_tok_s": (last_tps * 100.0).round() / 100.0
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
            let t_prefill = Instant::now();
            let first_tok = match eng.prefill_and_sample(&prompt_ids) {
                Ok(t) => t,
                Err(e) => {
                    if !stream_mode {
                        write_http(&mut stream, "500 Internal Server Error", "application/json", &json!({"error": e}).to_string());
                    }
                    return;
                }
            };
            let prefill_ms = t_prefill.elapsed().as_secs_f64() * 1000.0;

            let mut gen_ids = Vec::with_capacity(max_tokens);
            let mut cur_tok = first_tok;
            let mut pos = prompt_len;
            let t_dec = Instant::now();
            for step in 0..max_tokens {
                if state.stop_token_ids.contains(&cur_tok) {
                    break;
                }
                gen_ids.push(cur_tok);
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
                    Ok(next) => {
                        cur_tok = next;
                        pos += 1;
                    }
                    Err(_) => break,
                }
            }
            let dec_s = t_dec.elapsed().as_secs_f64();
            let disp_used = eng.total_noble_dispatches.load(Ordering::Relaxed) - disp_before;
            drop(eng);

            let decode_toks = gen_ids.len().saturating_sub(1);
            let dec_tps = if dec_s > 0.0 && decode_toks > 0 {
                (decode_toks as f64) / dec_s
            } else {
                0.0
            };
            if dec_tps > 0.0 {
                *state.last_decode_tok_s.lock().expect("tps lock") = dec_tps;
            }
            eprintln!(
                "[onix-noble-qwen3-serve] prompt={prompt_len}t ({prefill_ms:.1}ms) gen={}t ({dec_tps:.2} tok/s) noble_dispatches={disp_used}",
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
                        "decode_tok_s": (dec_tps * 100.0).round() / 100.0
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
    let mut tokenizer_path: Option<PathBuf> = None;
    let mut bind = "127.0.0.1:13306".to_string();
    let mut model_id = "noble/qwen3-4b-4bit".to_string();
    let mut max_seq = 1024usize;
    let mut prompt_once: Option<String> = None;
    let mut max_gen_once = 96usize;
    let mut profile_mode = std::env::var("NOBLE_PROFILE").is_ok();

    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--bundle-dir" => { i += 1; bundle_dir = PathBuf::from(&args[i]); }
            "--model-dir" => { i += 1; model_dir = PathBuf::from(&args[i]); }
            "--tokenizer-path" => { i += 1; tokenizer_path = Some(PathBuf::from(&args[i])); }
            "--bind" => { i += 1; bind = args[i].clone(); }
            "--model-id" => { i += 1; model_id = args[i].clone(); }
            "--max-seq" => { i += 1; max_seq = args[i].parse().map_err(|e| format!("max-seq: {e}"))?; }
            "--prompt" => { i += 1; prompt_once = Some(args[i].clone()); }
            "--max-tokens" => { i += 1; max_gen_once = args[i].parse().map_err(|e| format!("max-tokens: {e}"))?; }
            "--profile" => { profile_mode = true; }
            other => return Err(format!("unknown arg: {other}")),
        }
        i += 1;
    }

    eprintln!("[onix-noble-qwen3-serve] Step 1/3: Fail-closed Lean 4.35 + LMS .npkg v3 & 29-shader NFAT v3 admission...");
    let admitted = admit_noble_bundle(&bundle_dir)?;
    eprintln!(
        "[onix-noble-qwen3-serve] ADMITTED: npkg={}B (b3={}) nfat3={}B (b3={}) shaders={} lean4_replay={:.2}ms symbols={} tamper_rejected={} amx_wx={} (lut_err={} xnor_err={})",
        admitted.attestation.npkg_v3_bytes,
        &admitted.attestation.npkg_v3_blake3[..16],
        admitted.attestation.nfat_v3_bytes,
        &admitted.attestation.nfat_v3_blake3[..16],
        admitted.attestation.shaders.len(),
        admitted.attestation.lean4_replay_ms,
        admitted.attestation.lean4_replayed_symbols,
        admitted.attestation.tamper_self_test_rejected,
        admitted.attestation.amx_wx_rx_executed,
        admitted.attestation.amx_wx_int4_lut_max_abs_err,
        admitted.attestation.amx_wx_xnor_1bit_max_abs_err,
    );

    let tok_file = tokenizer_path.unwrap_or_else(|| model_dir.join("tokenizer.json"));
    eprintln!(
        "[onix-noble-qwen3-serve] Step 2/3: Loading BPE tokenizer ({}) & model ({}) directly into Borealis Vulkan GPU...",
        tok_file.display(),
        model_dir.display()
    );
    let tokenizer = BpeTokenizer::from_file(&tok_file)?;
    let engine = NobleQwen3Engine::load(&model_dir, &admitted, max_seq)?;
    let device_name = engine.vk.device_name.clone();
    let model_config = engine.config.clone();
    let stop_token_ids = tokenizer.stop_token_ids(&model_config.eos_token_ids);
    eprintln!(
        "[onix-noble-qwen3-serve] GPU READY: device=\"{device_name}\" max_seq={max_seq} stop_ids={stop_token_ids:?}"
    );

    if profile_mode {
        engine.profile_breakdown()?;
        return Ok(());
    }

    if let Some(user_prompt) = prompt_once {
        let formatted = tokenizer.format_chat(&[("user".to_string(), user_prompt)], true);
        let ids = tokenizer.encode(&formatted);
        let t0 = Instant::now();
        let mut tok = engine.prefill_and_sample(&ids)?;
        let pf_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t_dec = Instant::now();
        let mut gen_ids = Vec::new();
        for (step, pos) in (0..max_gen_once).zip(ids.len()..) {
            if stop_token_ids.contains(&tok) {
                break;
            }
            gen_ids.push(tok);
            if step + 1 >= max_gen_once || pos >= max_seq {
                break;
            }
            tok = engine.decode_step(tok, pos)?;
        }
        let dec_s = t_dec.elapsed().as_secs_f64();
        let tps = if dec_s > 0.0 && gen_ids.len() > 1 {
            ((gen_ids.len() - 1) as f64) / dec_s
        } else {
            0.0
        };
        println!(
            "NOBLE_GENERIC_ONCE: model={} ({}L/H={}/I={}) prompt={}t ({:.1}ms) gen={}t ({:.2} tok/s) dispatches={}\nREPLY: {}",
            model_id,
            model_config.num_hidden_layers,
            model_config.hidden_size,
            model_config.intermediate_size,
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
        model_id,
        device_name,
        model_config,
        stop_token_ids,
        attestation: admitted.attestation,
        tokenizer,
        engine: Mutex::new(engine),
        last_decode_tok_s: Mutex::new(0.0),
    });
    let listener = TcpListener::bind(&bind).map_err(|e| format!("bind {bind}: {e}"))?;
    for stream in listener.incoming().flatten() {
        let _ = stream.set_nodelay(true);
        let st = Arc::clone(&state);
        std::thread::spawn(move || handle_client(stream, st));
    }
    Ok(())
}
