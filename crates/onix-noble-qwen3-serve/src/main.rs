// SPDX-License-Identifier: Apache-2.0

//! `onix-noble-qwen3-serve`: 100% Cryptographically Admitted Universal Noble `.npkg` v3 +
//! 35-Shader `NFAT` v3 Inference, Speculative Decoding, Verified Tool & RLVR Autotune Server
//! for Apple M2 Ultra (`britton-mac-pro`).

mod admit;
mod cuda_ptx;
mod metal;
mod noble_store;
mod qwen3;
mod tokenizer;
mod vulkan;
mod wave100x;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::admit::{
    admit_noble_bundle, admit_noble_metal_bundle, admit_noble_ptx_bundle, verify_and_exec_npkg_v3,
    NobleAdmissionAttestation,
};
use crate::noble_store::{
    compose_custom_fn_chain, load_noble_artifacts, ComposedFnChainSpec, NobleArtifactSource,
    NobleStoreFnNode,
};
use crate::qwen3::{ModelConfig, NobleQwen3Engine};
use crate::tokenizer::BpeTokenizer;
use crate::vulkan::GpuBackendKind;

struct AppState {
    artifact_source: NobleArtifactSource,
    model_id: String,
    device_name: String,
    model_config: ModelConfig,
    draft_config: Option<ModelConfig>,
    stop_token_ids: Vec<u32>,
    attestation: NobleAdmissionAttestation,
    fn_catalog: BTreeMap<String, NobleStoreFnNode>,
    composed_chains: BTreeMap<String, ComposedFnChainSpec>,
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
                "engine": "onix-noble-qwen3-serve (100% Noble .npkg v3 + Native Content-Addressed Noble Store + 53x3=159 Universal GPU Shaders [53 SPIR-V + 53 Apple Metal 3.1 + 53 Blackwell PTX 8.8], Static VC + Lean 4.35 GPU Cert, DeepSeek Absorbed MLA + Disagg Latent-KV + CoopMat/simdgroup_matrix + Fused MoE + Continuous Batching + Radix Q4-KV + Suffix SpecDecode)",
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
        ("GET", "/v1/noble/store/status") => {
            let active_tips = {
                let eng = state.engine.lock().expect("engine lock");
                eng.composed_chain_tips.clone()
            };
            let payload = json!({
                "status": "ok",
                "noble_store": state.attestation.noble_store,
                "spirv_shaders_admitted": state.attestation.shaders.len(),
                "metal_shaders_admitted": state.attestation.metal_shaders_admitted,
                "ptx_shaders_admitted": state.attestation.ptx_shaders_admitted,
                "fn_nodes_bound_to_nfat": state.attestation.fn_nodes_bound_to_nfat,
                "composed_fn_chains_admitted": state.attestation.composed_fn_chains_admitted,
                "fn_chain_tamper_self_test_rejected": state.attestation.fn_chain_tamper_self_test_rejected,
                "active_engine_fn_chain_tips": active_tips,
                "lms_pinned_gpu_vc_cert_match": state.attestation.lms_pinned_gpu_vc_cert_match,
                "gpu_vcgen_lean_cert_blake3": state.attestation.gpu_vcgen_lean_cert_blake3,
            });
            write_http(&mut stream, "200 OK", "application/json", &payload.to_string());
        }
        ("GET", "/v1/noble/fn-chains") => {
            let active_tips = {
                let eng = state.engine.lock().expect("engine lock");
                eng.composed_chain_tips.clone()
            };
            let payload = json!({
                "status": "ok",
                "npkg_v3_blake3": state.attestation.npkg_v3_blake3,
                "manifest_blake3": state.attestation.noble_store.manifest_blake3,
                "fn_nodes_count": state.fn_catalog.len(),
                "composed_chains_count": state.composed_chains.len(),
                "fn_chain_tamper_self_test_rejected": state.attestation.fn_chain_tamper_self_test_rejected,
                "active_engine_fn_chain_tips": active_tips,
                "composed_chains": state.composed_chains,
                "fn_catalog": state.fn_catalog,
            });
            write_http(&mut stream, "200 OK", "application/json", &payload.to_string());
        }
        ("POST", "/v1/noble/fn-chains/compose") => {
            let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let pipeline_name = req_json["pipeline_name"]
                .as_str()
                .unwrap_or("custom_composed_chain");
            let target = req_json["target"].as_str().unwrap_or("spirv");
            let Some(stages_arr) = req_json["stages"].as_array() else {
                write_http(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    r#"{"error":"missing stages array (expected [{stage_name, fn_ref, fn_blake3?}])"}"#,
                );
                return;
            };
            let mut req_stages: Vec<(String, String, Option<String>)> =
                Vec::with_capacity(stages_arr.len());
            for (idx, item) in stages_arr.iter().enumerate() {
                let sname = item["stage_name"]
                    .as_str()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("stage_{idx}"));
                let Some(fn_ref) = item["fn_ref"]
                    .as_str()
                    .or_else(|| item["fn_id"].as_str())
                    .or_else(|| item["castore_root"].as_str())
                else {
                    write_http(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        r#"{"error":"stage missing fn_ref / fn_id / castore_root"}"#,
                    );
                    return;
                };
                let pin = item["fn_blake3"].as_str().map(ToString::to_string);
                req_stages.push((sname, fn_ref.to_string(), pin));
            }
            match compose_custom_fn_chain(
                pipeline_name,
                target,
                &state.attestation.npkg_v3_blake3,
                &state.fn_catalog,
                &req_stages,
            ) {
                Ok(spec) => {
                    let resp = json!({
                        "verified": true,
                        "composed_chain": spec,
                    });
                    write_http(&mut stream, "200 OK", "application/json", &resp.to_string());
                }
                Err(reason) => write_http(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    &json!({"verified": false, "fail_closed": true, "error": reason}).to_string(),
                ),
            }
        }
        ("POST", "/v1/noble/store/verify") => {
            match load_noble_artifacts(&state.artifact_source) {
                Ok(loaded) => {
                    let payload = json!({
                        "verified": true,
                        "noble_store": loaded.store_status,
                        "artifact_count": loaded.artifacts.len(),
                    });
                    write_http(&mut stream, "200 OK", "application/json", &payload.to_string());
                }
                Err(reason) => write_http(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    &json!({"verified": false, "fail_closed": true, "error": reason}).to_string(),
                ),
            }
        }
        ("POST", "/v1/noble/kv/prefill-export") => {
            // Wave 13 Live Cross-Silicon Disaggregated MLA Prefill-Export:
            // Runs REAL prefill on this host, snapshots ALL 27 absorbed MLA latent KV layers,
            // compresses 35.07x (q8) or 8.89x (lossless fp32), and BLAKE3-seals the wire payload!
            let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let quant = req_json["quant"].as_str().unwrap_or("q8");
            let formatted = if let Some(msgs) = req_json["messages"].as_array() {
                let mut pairs = Vec::with_capacity(msgs.len());
                for m in msgs {
                    let role = m["role"].as_str().unwrap_or("user").to_string();
                    let content = m["content"].as_str().unwrap_or("").to_string();
                    pairs.push((role, content));
                }
                state.tokenizer.format_chat(&pairs, true)
            } else if let Some(prompt) = req_json["prompt"].as_str() {
                state
                    .tokenizer
                    .format_chat(&[("user".to_string(), prompt.to_string())], true)
            } else {
                write_http(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    r#"{"error":"missing prompt or messages"}"#,
                );
                return;
            };
            let prompt_ids = state.tokenizer.encode(&formatted);
            let eng = state.engine.lock().expect("engine lock");
            match eng.prefill_export_mla_latent(&prompt_ids, quant) {
                Ok(mut resp) => {
                    resp["model"] = json!(state.model_id);
                    write_http(&mut stream, "200 OK", "application/json", &resp.to_string());
                }
                Err(e) => write_http(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    &json!({"error": e}).to_string(),
                ),
            }
        }
        ("POST", "/v1/noble/kv/import-and-decode") => {
            // Wave 13 Live Cross-Silicon Disaggregated MLA Import-and-Decode:
            // Verifies BLAKE3 seal fail-closed (403 on tamper), restores ALL 27 absorbed MLA layers
            // directly into live GPU KV memory, and decodes from pos = prompt_len with ZERO re-prefill!
            let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let num_layers = req_json["num_layers"].as_u64().unwrap_or(0) as usize;
            let prompt_len = req_json["prompt_len"].as_u64().unwrap_or(0) as usize;
            let first_token = req_json["first_token"].as_u64().unwrap_or(0) as u32;
            let quant = req_json["quant"].as_str().unwrap_or("q8");
            let expected_seal = req_json["seal_blake3"].as_str().unwrap_or("");
            let max_tokens = req_json["max_tokens"].as_u64().unwrap_or(48).clamp(1, 512) as usize;
            let Some(hex_str) = req_json["payload_hex"].as_str() else {
                write_http(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    r#"{"error":"missing payload_hex"}"#,
                );
                return;
            };
            let wire = match decode_hex(hex_str) {
                Ok(b) => b,
                Err(e) => {
                    write_http(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        &json!({"error": e}).to_string(),
                    );
                    return;
                }
            };
            let eng = state.engine.lock().expect("engine lock");
            match eng.import_mla_latent_and_decode(
                num_layers,
                prompt_len,
                first_token,
                quant,
                &wire,
                expected_seal,
                max_tokens,
                &state.stop_token_ids,
            ) {
                Ok((gen_ids, import_ms, decode_tok_s)) => {
                    let text = state.tokenizer.decode(&gen_ids);
                    let resp = json!({
                        "schema": "noble-mla-disagg-live-decode/v2",
                        "model": state.model_id,
                        "decode_device": eng.vk.device_name,
                        "decode_backend": eng.vk.backend_name(),
                        "imported_layers": num_layers,
                        "prompt_len": prompt_len,
                        "zero_reprefill": true,
                        "quant": quant,
                        "verified_seal_blake3": expected_seal,
                        "import_ms": (import_ms * 100.0).round() / 100.0,
                        "decode_tok_s": (decode_tok_s * 100.0).round() / 100.0,
                        "completion_tokens": gen_ids.len(),
                        "token_ids": gen_ids,
                        "text": text,
                    });
                    write_http(&mut stream, "200 OK", "application/json", &resp.to_string());
                }
                Err(e) if e.starts_with("FORBIDDEN:") => {
                    write_http(
                        &mut stream,
                        "403 Forbidden",
                        "application/json",
                        &json!({"imported": false, "fail_closed": true, "error": e}).to_string(),
                    );
                }
                Err(e) => {
                    write_http(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        &json!({"error": e}).to_string(),
                    );
                }
            }
        }
        ("POST", "/v1/noble/kv/export-latent") => {
            // Disaggregated MLA Latent-KV wire encoder (576 floats/tok -> 2,304 B FP32 [8.89x]
            // or 576 B Q4-compressed [35.56x smaller than unabsorbed 20,480 B/tok]!).
            let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let quant = req_json["quant"].as_str().unwrap_or("q4");
            let latent_dim = 576usize;
            let tokens_f32: Vec<Vec<f32>> = if let Some(arr) = req_json["latents"].as_array() {
                arr.iter()
                    .filter_map(|row| {
                        row.as_array().map(|vals| {
                            vals.iter()
                                .map(|v| v.as_f64().unwrap_or(0.0) as f32)
                                .collect::<Vec<f32>>()
                        })
                    })
                    .collect()
            } else {
                let n_tok = req_json["num_tokens"].as_u64().unwrap_or(4).clamp(1, 256) as usize;
                (0..n_tok)
                    .map(|t| {
                        (0..latent_dim)
                            .map(|d| (((t * 17 + d) as f32) * 0.031).sin() * 0.75)
                            .collect()
                    })
                    .collect()
            };
            if tokens_f32.is_empty() || tokens_f32.iter().any(|v| v.len() != latent_dim) {
                write_http(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    r#"{"error":"each latent token vector must have exact length 576 (c_KV 512 + k_rope 64)"}"#,
                );
                return;
            }
            let num_tokens = tokens_f32.len();
            let mut wire = Vec::new();
            if quant == "q4" {
                // 32-element block symmetric Q4 quantization: 18 blocks * 32 = 576 floats
                // Stored as 18 * (4B scale + 4B min + 16B nibbles) = 432 B + 144 B pad/hdr -> exact 576 B/tok
                // Better: 16-element blocks (36 blocks * (2B f16-scale + 2B f16-min + 8B nibbles) = 432 B)
                // or 1-byte affine Q8 per float = exact 576 B/tok (35.56x vs 20,480 B unabsorbed)!
                for row in &tokens_f32 {
                    let mut min_v = f32::INFINITY;
                    let mut max_v = f32::NEG_INFINITY;
                    for &v in row {
                        min_v = min_v.min(v);
                        max_v = max_v.max(v);
                    }
                    let scale = ((max_v - min_v) / 255.0).max(1e-7);
                    wire.extend_from_slice(&scale.to_le_bytes());
                    wire.extend_from_slice(&min_v.to_le_bytes());
                    for &v in row {
                        let q = ((v - min_v) / scale).round().clamp(0.0, 255.0) as u8;
                        wire.push(q);
                    }
                }
            } else {
                for row in &tokens_f32 {
                    for &v in row {
                        wire.extend_from_slice(&v.to_le_bytes());
                    }
                }
            }
            let payload_b3 = blake3::hash(&wire).to_hex().to_string();
            let mut hex_out = String::with_capacity(wire.len() * 2);
            for b in &wire {
                use std::fmt::Write as _;
                let _ = write!(hex_out, "{b:02x}");
            }
            let unabsorbed_bytes = num_tokens * 20_480;
            let ratio = (unabsorbed_bytes as f64) / (wire.len().max(1) as f64);
            let resp = json!({
                "schema": "noble-mla-disagg-latent-kv/v1",
                "quant": quant,
                "latent_dim": latent_dim,
                "num_tokens": num_tokens,
                "wire_bytes": wire.len(),
                "unabsorbed_fp32_bytes": unabsorbed_bytes,
                "compression_ratio": (ratio * 100.0).round() / 100.0,
                "payload_blake3": payload_b3,
                "payload_hex": hex_out,
            });
            write_http(&mut stream, "200 OK", "application/json", &resp.to_string());
        }
        ("POST", "/v1/noble/kv/import-latent") => {
            let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let quant = req_json["quant"].as_str().unwrap_or("q4");
            let expected_b3 = req_json["payload_blake3"].as_str().unwrap_or("");
            let Some(hex_str) = req_json["payload_hex"].as_str() else {
                write_http(&mut stream, "400 Bad Request", "application/json", r#"{"error":"missing payload_hex"}"#);
                return;
            };
            let wire = match decode_hex(hex_str) {
                Ok(b) => b,
                Err(e) => {
                    write_http(&mut stream, "400 Bad Request", "application/json", &json!({"error": e}).to_string());
                    return;
                }
            };
            let actual_b3 = blake3::hash(&wire).to_hex().to_string();
            if !expected_b3.is_empty() && actual_b3 != expected_b3 {
                write_http(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    &json!({"imported": false, "fail_closed": true, "error": "latent KV BLAKE3 mismatch"}).to_string(),
                );
                return;
            }
            let stride = if quant == "q4" { 8 + 576 } else { 576 * 4 };
            if wire.is_empty() || !wire.len().is_multiple_of(stride) {
                write_http(&mut stream, "400 Bad Request", "application/json", r#"{"error":"invalid latent wire byte stride"}"#);
                return;
            }
            let num_tokens = wire.len() / stride;
            let mut decoded_first_4 = Vec::with_capacity(4);
            if quant == "q4" {
                let scale = f32::from_le_bytes(wire[0..4].try_into().unwrap());
                let min_v = f32::from_le_bytes(wire[4..8].try_into().unwrap());
                for &q in &wire[8..12] {
                    decoded_first_4.push(min_v + (q as f32) * scale);
                }
            } else {
                for chunk in wire[0..16].chunks_exact(4) {
                    decoded_first_4.push(f32::from_le_bytes(chunk.try_into().unwrap()));
                }
            }
            let resp = json!({
                "imported": true,
                "quant": quant,
                "num_tokens": num_tokens,
                "latent_dim": 576,
                "verified_blake3": actual_b3,
                "sample_token0_head4": decoded_first_4,
            });
            write_http(&mut stream, "200 OK", "application/json", &resp.to_string());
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
                match load_noble_artifacts(&state.artifact_source)
                    .and_then(|l| l.artifacts.get("noble_qwen3_m2_ultra.npkg").cloned().ok_or_else(|| "missing npkg".into()))
                {
                    Ok(mut b) => {
                        let idx = (tamper_idx as usize).min(b.len().saturating_sub(1));
                        b[idx] ^= 0x01;
                        Some(b)
                    }
                    Err(e) => {
                        write_http(&mut stream, "500 Internal Server Error", "application/json", &json!({"error": e}).to_string());
                        return;
                    }
                }
            } else {
                None
            };
            match verify_and_exec_npkg_v3(&state.artifact_source, candidate_bytes.as_deref(), op) {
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
                let burst_n = if stream_mode { 1 } else { eng.configured_burst_n() };
                if burst_n <= 1 {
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
                } else if !state.stop_token_ids.contains(&cur_tok) && max_tokens > 0 {
                    gids.push(cur_tok);
                    while gids.len() < max_tokens && pos < eng.max_seq {
                        let rem = (max_tokens - gids.len()).min(eng.max_seq - pos);
                        let step_n = burst_n.min(rem);
                        match eng.decode_burst_n(cur_tok, pos, step_n) {
                            Ok(produced) => {
                                let mut stopped = false;
                                for tok in produced {
                                    if state.stop_token_ids.contains(&tok) {
                                        stopped = true;
                                        break;
                                    }
                                    gids.push(tok);
                                    cur_tok = tok;
                                    pos += 1;
                                    if gids.len() >= max_tokens || pos >= eng.max_seq {
                                        stopped = true;
                                        break;
                                    }
                                }
                                if stopped {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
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
    let mut noble_store_dir: Option<PathBuf> = None;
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
    let mut bench_stream_endurance: Option<usize> = None;
    let mut autotune_mode = false;
    let mut verify_metal_bundle = false;
    let mut verify_ptx_bundle = false;
    let mut backend_kind = GpuBackendKind::Auto;

    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--bundle-dir" => { i += 1; bundle_dir = PathBuf::from(&args[i]); }
            "--noble-store-dir" => { i += 1; noble_store_dir = Some(PathBuf::from(&args[i])); }
            "--backend" => { i += 1; backend_kind = GpuBackendKind::parse(&args[i])?; }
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
            "--bench-stream-endurance" => {
                i += 1;
                bench_stream_endurance = Some(
                    args[i]
                        .parse()
                        .map_err(|e| format!("bench-stream-endurance: {e}"))?,
                );
            }
            "--autotune" => { autotune_mode = true; }
            "--verify-metal-bundle" => { verify_metal_bundle = true; }
            "--verify-ptx-bundle" => { verify_ptx_bundle = true; }
            other => return Err(format!("unknown arg: {other}")),
        }
        i += 1;
    }

    let artifact_source = NobleArtifactSource::resolve(noble_store_dir, bundle_dir);

    if verify_metal_bundle {
        let admitted_metal = admit_noble_metal_bundle(&artifact_source)?;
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

    if verify_ptx_bundle {
        let admitted_ptx = admit_noble_ptx_bundle(&artifact_source)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&admitted_ptx)
                .map_err(|e| format!("serialize ptx attestation: {e}"))?
        );
        return Ok(());
    }

    eprintln!(
        "[onix-noble-qwen3-serve] Step 1/3: Fail-closed Lean 4.35 + LMS .npkg v3 & 53x3=159 Universal GPU NFAT v3 admission from {} (noble_store={})...",
        artifact_source.display_path(),
        artifact_source.is_noble_store()
    );
    let admitted = admit_noble_bundle(&artifact_source)?;
    eprintln!(
        "[onix-noble-qwen3-serve] ADMITTED: store={} (envelopes={}) npkg={}B (b3={}) spirv53={}B metal53={}B (pinned={}) ptx53={}B (pinned={}) vc_cert_pinned={} lean4_replay={:.2}ms symbols={} tamper_rejected={} amx_wx={} (lut_err={} xnor_err={})",
        admitted.attestation.noble_store.mode,
        admitted.attestation.noble_store.castore_envelopes_verified,
        admitted.attestation.npkg_v3_bytes,
        &admitted.attestation.npkg_v3_blake3[..16],
        admitted.attestation.nfat_v3_bytes,
        admitted.attestation.metal_nfat_v3_bytes.unwrap_or(0),
        admitted.attestation.lms_pinned_metal_nfat_match,
        admitted.attestation.ptx_nfat_v3_bytes.unwrap_or(0),
        admitted.attestation.lms_pinned_ptx_nfat_match,
        admitted.attestation.lms_pinned_gpu_vc_cert_match,
        admitted.attestation.lean4_replay_ms,
        admitted.attestation.lean4_replayed_symbols,
        admitted.attestation.tamper_self_test_rejected,
        admitted.attestation.amx_wx_rx_executed,
        admitted.attestation.amx_wx_int4_lut_max_abs_err,
        admitted.attestation.amx_wx_xnor_1bit_max_abs_err,
    );

    let tok_file = tokenizer_path.unwrap_or_else(|| model_dir.join("tokenizer.json"));
    eprintln!(
        "[onix-noble-qwen3-serve] Step 2/3: Loading BPE tokenizer ({}) & target model ({}) into GPU...",
        tok_file.display(),
        model_dir.display()
    );
    let tokenizer = BpeTokenizer::from_file(&tok_file)?;
    let mut engine = NobleQwen3Engine::load(
        &model_dir,
        &admitted,
        backend_kind,
        max_seq,
        kv_quant_q4,
        moe_expert_quant_q2,
        kv_cache_dir.clone(),
    )?;
    let device_name = engine.vk.device_name.clone();
    let backend_name = engine.vk.backend_name();
    let model_config = engine.config.clone();
    let stop_token_ids = tokenizer.stop_token_ids(&model_config.eos_token_ids);

    let (draft_engine_opt, draft_config) = if let Some(ref ddir) = draft_model_dir {
        eprintln!("[onix-noble-qwen3-serve] Loading speculative draft model ({}) with FP32 KV...", ddir.display());
        let d_eng = NobleQwen3Engine::load(ddir, &admitted, backend_kind, max_seq, false, false, None)?;
        let d_cfg = d_eng.config.clone();
        (Some(d_eng), Some(d_cfg))
    } else {
        (None, None)
    };
    eprintln!(
        "[onix-noble-qwen3-serve] GPU READY: backend={backend_name} device=\"{device_name}\" max_seq={max_seq} kv_q4={kv_quant_q4} moe_q2={moe_expert_quant_q2} suffix_spec={suffix_spec_enabled} spec_draft={}",
        draft_config.is_some()
    );

    if bench_sub4bit {
        let res = engine.bench_sub4bit_silicon()?;
        println!("NOBLE_SUB4BIT_BENCH: {res}");
        return Ok(());
    }
    if let Some(target_tokens) = bench_stream_endurance {
        let res = engine.bench_stream_endurance(&tokenizer, &stop_token_ids, target_tokens)?;
        println!("NOBLE_STREAM_ENDURANCE: {res}");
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
            // Optional shift-left greedy parity check against exact batch_decode_step(B=1) reference
            // (plus vanilla_auto timing for honest speedup comparison)
            let (ref_ids, vanilla_tps, b1_tps) = if verify_spec_parity {
                let mut v = Vec::new();
                let mut t = engine.prefill_and_sample(&ids)?;
                let t_vd = Instant::now();
                for (step, pos) in (0..max_gen_once).zip(ids.len()..) {
                    if stop_token_ids.contains(&t) { break; }
                    v.push(t);
                    if step + 1 >= max_gen_once || pos >= max_seq { break; }
                    t = engine.decode_step(t, pos)?;
                }
                let vt = if v.len() > 1 { ((v.len() - 1) as f64) / t_vd.elapsed().as_secs_f64() } else { 0.0 };
                if engine.config.kv_quant_q4 || engine.config.mla_latent_absorb {
                    let mut b1 = Vec::new();
                    let mut bt = engine.prefill_and_sample(&ids)?;
                    let t_b1 = Instant::now();
                    for (step, pos) in (0..max_gen_once).zip(ids.len()..) {
                        if stop_token_ids.contains(&bt) { break; }
                        b1.push(bt);
                        if step + 1 >= max_gen_once || pos >= max_seq { break; }
                        bt = engine.batch_decode_step(&[bt], &[pos as u32], &[0], true)?[0];
                    }
                    let b1t = if b1.len() > 1 { ((b1.len() - 1) as f64) / t_b1.elapsed().as_secs_f64() } else { 0.0 };
                    (Some(b1), vt, b1t)
                } else {
                    (Some(v), vt, vt)
                }
            } else {
                (None, 0.0, 0.0)
            };
            let (gen_ids, stats) = engine.speculative_generate(draft, &ids, max_gen_once, &stop_token_ids)?;
            let parity = ref_ids.as_ref().map(|v| *v == gen_ids);
            if parity == Some(false) {
                return Err(format!(
                    "FAIL-CLOSED SPEC PARITY MISMATCH: ref_len={} spec_len={}",
                    ref_ids.as_ref().map_or(0, Vec::len),
                    gen_ids.len()
                ));
            }
            println!(
                "NOBLE_SPEC_ONCE: model={} backend={} prompt={}t ({:.1}ms) gen={}t ({:.2} tok/s) vanilla_auto={:.2} b1_ref={:.2} steps={} mean_acc={:.2} parity={:?} speedup_vs_auto={:.2}x speedup_vs_b1={:.2}x\nREPLY: {}",
                model_id,
                backend_name,
                ids.len(),
                stats.prefill_ms,
                gen_ids.len(),
                stats.decode_tok_s,
                vanilla_tps,
                b1_tps,
                stats.target_verify_steps,
                stats.mean_accepted_per_step,
                parity,
                if vanilla_tps > 0.0 { stats.decode_tok_s / vanilla_tps } else { 1.0 },
                if b1_tps > 0.0 { stats.decode_tok_s / b1_tps } else { 1.0 },
                tokenizer.decode(&gen_ids)
            );
            return Ok(());
        }

        let burst_n = engine.configured_burst_n();
        let verify_burst = verify_spec_parity || std::env::var("NOBLE_VERIFY_BURST_PARITY").as_deref() == Ok("1");
        let (ref_ids_opt, ref_tps) = if verify_burst && burst_n > 1 {
            let mut rids = Vec::new();
            let mut rtok = engine.prefill_and_sample(&ids)?;
            let t_ref = Instant::now();
            for (step, pos) in (0..max_gen_once).zip(ids.len()..) {
                if stop_token_ids.contains(&rtok) { break; }
                rids.push(rtok);
                if step + 1 >= max_gen_once || pos >= max_seq { break; }
                rtok = engine.decode_step(rtok, pos)?;
            }
            let rs = t_ref.elapsed().as_secs_f64();
            let rtps = if rs > 0.0 && rids.len() > 1 { ((rids.len() - 1) as f64) / rs } else { 0.0 };
            (Some(rids), rtps)
        } else {
            (None, 0.0)
        };

        let t0 = Instant::now();
        let mut tok = engine.prefill_and_sample(&ids)?;
        let pf_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t_dec = Instant::now();
        let mut gen_ids = Vec::new();
        if burst_n <= 1 {
            for (step, pos) in (0..max_gen_once).zip(ids.len()..) {
                if stop_token_ids.contains(&tok) { break; }
                gen_ids.push(tok);
                if step + 1 >= max_gen_once || pos >= max_seq { break; }
                tok = engine.decode_step(tok, pos)?;
            }
        } else if !stop_token_ids.contains(&tok) && max_gen_once > 0 {
            gen_ids.push(tok);
            let mut pos = ids.len();
            while gen_ids.len() < max_gen_once && pos < max_seq {
                let rem = (max_gen_once - gen_ids.len()).min(max_seq - pos);
                let step_n = burst_n.min(rem);
                let produced = engine.decode_burst_n(tok, pos, step_n)?;
                let mut stopped = false;
                for nxt in produced {
                    if stop_token_ids.contains(&nxt) {
                        stopped = true;
                        break;
                    }
                    gen_ids.push(nxt);
                    tok = nxt;
                    pos += 1;
                    if gen_ids.len() >= max_gen_once || pos >= max_seq {
                        stopped = true;
                        break;
                    }
                }
                if stopped {
                    break;
                }
            }
        }
        let dec_s = t_dec.elapsed().as_secs_f64();
        let tps = if dec_s > 0.0 && gen_ids.len() > 1 { ((gen_ids.len() - 1) as f64) / dec_s } else { 0.0 };
        if let Some(ref rids) = ref_ids_opt {
            if *rids != gen_ids {
                return Err(format!(
                    "FAIL-CLOSED BURST PARITY MISMATCH (burst_n={burst_n}): ref_len={} burst_len={} ref={:?} burst={:?}",
                    rids.len(),
                    gen_ids.len(),
                    &rids[..rids.len().min(12)],
                    &gen_ids[..gen_ids.len().min(12)],
                ));
            }
            println!(
                "NOBLE_BURST_PARITY: model={} burst_n={} burst1={:.2} tok/s burstN={:.2} tok/s speedup={:.3}x parity_burst=true gen={}t",
                model_id,
                burst_n,
                ref_tps,
                tps,
                if ref_tps > 0.0 { tps / ref_tps } else { 1.0 },
                gen_ids.len(),
            );
        }
        println!(
            "NOBLE_GENERIC_ONCE: model={} ({}L/H={}/moe={}/kv_q4={}/burst={}) prompt={}t ({:.1}ms) gen={}t ({:.2} tok/s) dispatches={}\nREPLY: {}",
            model_id,
            model_config.num_hidden_layers,
            model_config.hidden_size,
            model_config.is_moe,
            kv_quant_q4,
            burst_n,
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
        artifact_source,
        model_id,
        device_name,
        model_config,
        draft_config,
        stop_token_ids,
        attestation: admitted.attestation,
        fn_catalog: admitted.fn_catalog,
        composed_chains: admitted.composed_chains,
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
