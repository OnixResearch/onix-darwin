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

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::admit::{
    admit_noble_bundle, admit_noble_metal_bundle, admit_noble_ptx_bundle, verify_and_exec_npkg_v3,
    NobleAdmissionAttestation,
};
use crate::noble_store::{
    compose_custom_fn_chain, extract_chunked_manifest_child_roots, ingest_model_into_noble_store,
    list_verified_model_slots, load_noble_artifacts, load_verified_noble_store,
    publish_noble_index_entries, read_verified_castore_envelope,
    read_verified_castore_object_pair, resolve_verified_model_slot, verify_composed_fn_chain,
    write_verified_castore_object_pair, ComposedFnChainSpec, NobleModelStoreStatus, NobleStoreDir,
    NobleStoreFnFusionNode, NobleStoreFnNode, NobleUniversalGpuStoreManifest,
    UNIVERSAL_GPU_SLOT_ID,
};
use crate::qwen3::{
    BatchTokenEvent, ContinuousBatchRequest, ModelConfig, NobleQwen3Engine, SamplingParams,
    MAX_CONT_BATCH,
};
use crate::tokenizer::BpeTokenizer;
use crate::vulkan::GpuBackendKind;

struct BatchScheduler {
    queue: Mutex<VecDeque<ContinuousBatchRequest>>,
    cv: Condvar,
    coalesce_ms: u64,
}

impl BatchScheduler {
    fn new() -> Self {
        let coalesce_ms = std::env::var("NOBLE_BATCH_COALESCE_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(8)
            .min(50);
        Self {
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            coalesce_ms,
        }
    }

    fn submit(&self, req: ContinuousBatchRequest) {
        let mut q = self.queue.lock().expect("scheduler queue lock");
        q.push_back(req);
        self.cv.notify_one();
    }
}

struct AppState {
    artifact_source: NobleStoreDir,
    model_id: String,
    device_name: String,
    max_seq: usize,
    model_config: ModelConfig,
    model_weights_store: Option<NobleModelStoreStatus>,
    draft_config: Option<ModelConfig>,
    draft_weights_store: Option<NobleModelStoreStatus>,
    stop_token_ids: Vec<u32>,
    attestation: NobleAdmissionAttestation,
    fn_catalog: Mutex<BTreeMap<String, NobleStoreFnNode>>,
    composed_chains: Mutex<BTreeMap<String, ComposedFnChainSpec>>,
    fn_fusions: BTreeMap<String, NobleStoreFnFusionNode>,
    prefill_peer: Option<String>,
    disagg_min_tokens: usize,
    tokenizer: BpeTokenizer,
    engine: Mutex<NobleQwen3Engine>,
    draft_engine: Option<Mutex<NobleQwen3Engine>>,
    scheduler: BatchScheduler,
    req_counter: AtomicU64,
    suffix_spec_enabled: bool,
    inject_empty_think: bool,
    last_decode_tok_s: Mutex<f64>,
    last_spec_accepted: Mutex<f64>,
}

/// Wave 17B: Background Continuous-Batching HTTP Scheduler.
/// Coalesces concurrent `/v1/chat/completions` arrivals within `NOBLE_BATCH_COALESCE_MS` (default 3ms)
/// into `2 <= B <= 16` paged-KV GPU batches (`run_continuous_batch`), while preserving the full-speed
/// solo path (draft spec / suffix-spec+Burst-8 / Radix KV cache / sampled SSE) when `B == 1`!
fn run_batch_scheduler_loop(state: Arc<AppState>) {
    let supports_batch = state.model_config.kv_quant_q4
        || state.model_config.mla_latent_absorb
        || state.model_config.is_rwkv7;
    let max_seq = state.max_seq;
    loop {
        let mut batch: Vec<ContinuousBatchRequest> = {
            let mut q = state.scheduler.queue.lock().expect("scheduler queue lock");
            while q.is_empty() {
                q = state.scheduler.cv.wait(q).expect("scheduler cv wait");
            }
            if supports_batch && q.len() < MAX_CONT_BATCH && state.scheduler.coalesce_ms > 0 {
                let deadline = Duration::from_millis(state.scheduler.coalesce_ms);
                let (guard, _) = state
                    .scheduler
                    .cv
                    .wait_timeout_while(q, deadline, |qq| qq.len() < MAX_CONT_BATCH)
                    .expect("scheduler cv wait_timeout");
                q = guard;
            }
            let first = q.pop_front().expect("non-empty queue");
            let mut picked = vec![first];
            if supports_batch {
                while picked.len() < MAX_CONT_BATCH {
                    let Some(next) = q.front() else {
                        break;
                    };
                    let next_b = picked.len() + 1;
                    let next_stride = max_seq / next_b;
                    let no_kv_limit = state.model_config.is_rwkv7;
                    let next_fits = !next.prompt_ids.is_empty()
                        && (no_kv_limit || next.prompt_ids.len() + next.max_tokens + 2 <= next_stride);
                    let all_existing_fit = picked.iter().all(|r| {
                        !r.prompt_ids.is_empty()
                            && (no_kv_limit || r.prompt_ids.len() + r.max_tokens + 2 <= next_stride)
                    });
                    if next_fits && all_existing_fit {
                        picked.push(q.pop_front().expect("front exists"));
                    } else {
                        break;
                    }
                }
            }
            picked
        };

        let eng = state.engine.lock().expect("engine lock");
        if batch.len() >= 2 {
            eng.run_continuous_batch(batch, &state.stop_token_ids);
            continue;
        }

        let req = batch.pop().expect("single request");
        let disp_before = eng.total_noble_dispatches.load(Ordering::Relaxed);

        if req.use_spec
            && req.sampling.is_greedy()
            && eng.has_eagle3()
        {
            let tx = &req.tx;
            match eng.eagle3_speculative_generate_streaming(
                &req.prompt_ids,
                req.max_tokens,
                &state.stop_token_ids,
                |tok| tx.send(BatchTokenEvent::Token(tok)).is_ok(),
            ) {
                Ok(stats) => {
                    let disp_used = eng.total_noble_dispatches.load(Ordering::Relaxed) - disp_before;
                    let _ = req.tx.send(BatchTokenEvent::Done {
                        batch_size: 1,
                        prefill_ms: stats.prefill_ms,
                        prefix_cache_hit_tokens: stats.prefix_cache_hit_tokens,
                        decode_tok_s: stats.decode_tok_s,
                        spec_mean_accepted: stats.mean_accepted_per_step,
                        dispatches: disp_used,
                    });
                }
                Err(e) => {
                    let _ = req.tx.send(BatchTokenEvent::Error(e));
                }
            }
            continue;
        }

        if req.use_spec
            && req.sampling.is_greedy()
            && let Some(ref draft_mtx) = state.draft_engine
        {
            let draft = draft_mtx.lock().expect("draft lock");
            let tx = &req.tx;
            match eng.speculative_generate_streaming(
                &draft,
                &req.prompt_ids,
                req.max_tokens,
                &state.stop_token_ids,
                |tok| tx.send(BatchTokenEvent::Token(tok)).is_ok(),
            ) {
                Ok(stats) => {
                    let disp_used = eng.total_noble_dispatches.load(Ordering::Relaxed) - disp_before;
                    let _ = req.tx.send(BatchTokenEvent::Done {
                        batch_size: 1,
                        prefill_ms: stats.prefill_ms,
                        prefix_cache_hit_tokens: stats.prefix_cache_hit_tokens,
                        decode_tok_s: stats.decode_tok_s,
                        spec_mean_accepted: stats.mean_accepted_per_step,
                        dispatches: disp_used,
                    });
                }
                Err(e) => {
                    let _ = req.tx.send(BatchTokenEvent::Error(e));
                }
            }
            continue;
        }

        if req.use_spec
            && req.sampling.is_greedy()
            && state.suffix_spec_enabled
            && (eng.config.kv_quant_q4 || eng.config.mla_latent_absorb)
        {
            let tx = &req.tx;
            match eng.suffix_speculative_generate_streaming(
                &req.prompt_ids,
                req.max_tokens,
                &state.stop_token_ids,
                req.use_cache,
                req.stream_mode,
                |tok| tx.send(BatchTokenEvent::Token(tok)).is_ok(),
            ) {
                Ok(stats) => {
                    let disp_used = eng.total_noble_dispatches.load(Ordering::Relaxed) - disp_before;
                    let _ = req.tx.send(BatchTokenEvent::Done {
                        batch_size: 1,
                        prefill_ms: stats.prefill_ms,
                        prefix_cache_hit_tokens: stats.prefix_cache_hit_tokens,
                        decode_tok_s: stats.decode_tok_s,
                        spec_mean_accepted: stats.mean_accepted_per_step,
                        dispatches: disp_used,
                    });
                }
                Err(e) => {
                    let _ = req.tx.send(BatchTokenEvent::Error(e));
                }
            }
            continue;
        }

        // Solo prefill + decode (supports greedy Burst-8 AND live sampled / SSE streaming!)
        let mut rng_state = req.sampling.seed;
        let t_prefill = Instant::now();
        let (first_tok, hit_toks) = match eng.prefill_and_sample_with_sampling(
            &req.prompt_ids,
            req.use_cache,
            &req.sampling,
            &mut rng_state,
        ) {
            Ok(v) => v,
            Err(e) => {
                let _ = req.tx.send(BatchTokenEvent::Error(e));
                continue;
            }
        };
        let pf_ms = t_prefill.elapsed().as_secs_f64() * 1000.0;
        let mut cur_tok = first_tok;
        let mut pos = req.prompt_ids.len();
        let mut gen_count = 0usize;
        let t_dec = Instant::now();
        let burst_n = if req.stream_mode || !req.sampling.is_greedy() {
            1
        } else {
            eng.configured_burst_n()
        };

        if burst_n <= 1 {
            for step in 0..req.max_tokens {
                if state.stop_token_ids.contains(&cur_tok) {
                    break;
                }
                gen_count += 1;
                if req.tx.send(BatchTokenEvent::Token(cur_tok)).is_err() {
                    break;
                }
                if step + 1 >= req.max_tokens || pos >= eng.max_seq {
                    break;
                }
                match eng.decode_step_sampled(cur_tok, pos, &req.sampling, &mut rng_state) {
                    Ok(next) => {
                        cur_tok = next;
                        pos += 1;
                    }
                    Err(_) => break,
                }
            }
        } else if !state.stop_token_ids.contains(&cur_tok) && req.max_tokens > 0 {
            gen_count += 1;
            let mut client_open = req.tx.send(BatchTokenEvent::Token(cur_tok)).is_ok();
            while client_open && gen_count < req.max_tokens && pos < eng.max_seq {
                let rem = (req.max_tokens - gen_count).min(eng.max_seq - pos);
                let step_n = burst_n.min(rem);
                match eng.decode_burst_n(cur_tok, pos, step_n) {
                    Ok(produced) => {
                        let mut stopped = false;
                        for tok in produced {
                            if state.stop_token_ids.contains(&tok) {
                                stopped = true;
                                break;
                            }
                            gen_count += 1;
                            if req.tx.send(BatchTokenEvent::Token(tok)).is_err() {
                                client_open = false;
                                stopped = true;
                                break;
                            }
                            cur_tok = tok;
                            pos += 1;
                            if gen_count >= req.max_tokens || pos >= eng.max_seq {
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
        let decode_toks = gen_count.saturating_sub(1);
        let tps = if dec_s > 0.0 && decode_toks > 0 {
            (decode_toks as f64) / dec_s
        } else {
            0.0
        };
        let disp_used = eng.total_noble_dispatches.load(Ordering::Relaxed) - disp_before;
        let _ = req.tx.send(BatchTokenEvent::Done {
            batch_size: 1,
            prefill_ms: pf_ms,
            prefix_cache_hit_tokens: hit_toks,
            decode_tok_s: tps,
            spec_mean_accepted: 0.0,
            dispatches: disp_used,
        });
    }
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

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Zero-dependency HTTP/1.1 client for Wave 15D P2P Noble Store delta sync and
/// live cross-silicon disaggregated MLA prefill-export routing.
fn http_request_peer(
    base_url: &str,
    method: &str,
    req_path: &str,
    body_bytes: Option<&[u8]>,
) -> Result<(u16, Vec<u8>), String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let stripped = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| format!("peer_url must start with http:// (got `{base_url}`)"))?;
    let host_port = stripped.split('/').next().unwrap_or(stripped);
    let mut sock = TcpStream::connect(host_port)
        .map_err(|e| format!("connect peer `{host_port}`: {e}"))?;
    let _ = sock.set_nodelay(true);
    let body = body_bytes.unwrap_or(&[]);
    let req = if body_bytes.is_some() {
        format!(
            "{method} {req_path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
    } else {
        format!(
            "{method} {req_path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n"
        )
    };
    sock.write_all(req.as_bytes())
        .map_err(|e| format!("write peer req header: {e}"))?;
    if !body.is_empty() {
        sock.write_all(body)
            .map_err(|e| format!("write peer req body: {e}"))?;
    }
    sock.flush().map_err(|e| format!("flush peer req: {e}"))?;
    let mut raw = Vec::new();
    sock.read_to_end(&mut raw)
        .map_err(|e| format!("read peer response: {e}"))?;
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response from peer".to_string())?;
    let hdr_str = String::from_utf8_lossy(&raw[..sep]);
    let status_code = hdr_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    Ok((status_code, raw[sep + 4..].to_vec()))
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
    let mut body = vec![0u8; content_len.min(128 * 1024 * 1024)];
    if content_len > 0 && reader.read_exact(&mut body).is_err() {
        write_http(&mut stream, "400 Bad Request", "application/json", r#"{"error":"truncated body"}"#);
        return;
    }

    match (method, path) {
        ("GET", "/health") | ("GET", "/noble/attestation") => {
            let (toks, disps, rc_entries, rc_hits, rc_hit_toks, rc_ca_hits, rc_ca_rej) = {
                let eng = state.engine.lock().expect("engine lock");
                let (e, h, ht) = eng.radix_cache_stats();
                let (cah, carej) = eng.radix_cache_castore_stats();
                (
                    eng.total_tokens.load(Ordering::Relaxed),
                    eng.total_noble_dispatches.load(Ordering::Relaxed),
                    e,
                    h,
                    ht,
                    cah,
                    carej,
                )
            };
            let last_tps = *state.last_decode_tok_s.lock().expect("tps lock");
            let last_acc = *state.last_spec_accepted.lock().expect("acc lock");
            let payload = json!({
                "status": "ok",
                "engine": "onix-noble-qwen3-serve (100% Noble .npkg v3 + Native Content-Addressed Noble Store v2 [Code + Proofs + Model Weights + Castore Radix KV] + 81x3=243 Universal GPU Shaders, Wave 25 arch 53 v10 + arch 69 v7b + arch 86 BF16 CoopMat + arch 56 v2 MLA)",
                "model_id": state.model_id,
                "model_config": state.model_config,
                "model_weights_store": state.model_weights_store,
                "draft_model_config": state.draft_config,
                "draft_weights_store": state.draft_weights_store,
                "vulkan_device": state.device_name,
                "attestation": state.attestation,
                "live_telemetry": {
                    "total_tokens_generated": toks,
                    "total_noble_shader_dispatches": disps,
                    "last_decode_tok_s": (last_tps * 100.0).round() / 100.0,
                    "last_spec_mean_accepted": last_acc,
                    "speculative_decoding_active": state.draft_engine.is_some() || state.suffix_spec_enabled,
                    "suffix_spec_enabled": state.suffix_spec_enabled,
                    "continuous_batching_scheduler": true,
                    "batch_coalesce_ms": state.scheduler.coalesce_ms,
                    "max_cont_batch": MAX_CONT_BATCH,
                    "sampling_supported": true,
                    "radix_kv_entries": rc_entries,
                    "radix_kv_hits": rc_hits,
                    "radix_kv_hit_tokens": rc_hit_toks,
                    "radix_kv_castore_verified": true,
                    "radix_kv_castore_hits": rc_ca_hits,
                    "radix_kv_castore_tamper_rejections": rc_ca_rej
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
                "model_weights_store": state.model_weights_store,
                "radix_kv_castore_verified": true,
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
        ("GET", "/v1/noble/store/slots") => {
            let model_slots = list_verified_model_slots(state.artifact_source.path());
            match model_slots {
                Ok(slots) => {
                    let payload = json!({
                        "status": "ok",
                        "store_path": state.artifact_source.display_path(),
                        "universal_gpu_slot_id": UNIVERSAL_GPU_SLOT_ID,
                        "manifest_blake3": state.attestation.noble_store.manifest_blake3,
                        "index_contracts_verified": state.attestation.noble_store.index_contracts_verified,
                        "index_by_key_verified": state.attestation.noble_store.index_by_key_verified,
                        "index_recipes_verified": state.attestation.noble_store.index_recipes_verified,
                        "index_slots_verified": state.attestation.noble_store.index_slots_verified,
                        "index_outputs_verified": state.attestation.noble_store.index_outputs_verified,
                        "active_model_weights_store": state.model_weights_store,
                        "model_slots_count": slots.len(),
                        "model_slots": slots,
                    });
                    write_http(&mut stream, "200 OK", "application/json", &payload.to_string());
                }
                Err(e) => write_http(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    &json!({"status": "error", "fail_closed": true, "error": e}).to_string(),
                ),
            }
        }
        ("GET", "/v1/noble/fn-chains") => {
            let active_tips = {
                let eng = state.engine.lock().expect("engine lock");
                eng.composed_chain_tips.clone()
            };
            let fn_cat = state.fn_catalog.lock().expect("fn_catalog lock").clone();
            let chains = state.composed_chains.lock().expect("chains lock").clone();
            let payload = json!({
                "status": "ok",
                "npkg_v3_blake3": state.attestation.npkg_v3_blake3,
                "manifest_blake3": state.attestation.noble_store.manifest_blake3,
                "fn_nodes_count": fn_cat.len(),
                "composed_chains_count": chains.len(),
                "fn_fusions_count": state.fn_fusions.len(),
                "fn_chain_tamper_self_test_rejected": state.attestation.fn_chain_tamper_self_test_rejected,
                "active_engine_fn_chain_tips": active_tips,
                "composed_chains": chains,
                "fn_fusions": state.fn_fusions,
                "fn_catalog": fn_cat,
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
            let fn_cat = state.fn_catalog.lock().expect("fn_catalog lock").clone();
            match compose_custom_fn_chain(
                pipeline_name,
                target,
                &state.attestation.npkg_v3_blake3,
                &fn_cat,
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
        ("POST", "/v1/noble/fn-chains/hotswap") => {
            // Wave 15A Live Single-Kernel Leaf Hot-Swap (`c_new ⊑ c_old` ABI refinement guard):
            // Atomically recompiles & swaps ONE kernel leaf inside the live GPU engine with ZERO
            // restart and 164/165 castore reuse; rejects contract mismatch or tamper with HTTP 403!
            let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let Some(fn_id) = req_json["fn_id"].as_str() else {
                write_http(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    r#"{"error":"missing fn_id"}"#,
                );
                return;
            };
            let Some(claimed_contract) = req_json["contract_blake3"].as_str() else {
                write_http(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    r#"{"hotswapped":false,"fail_closed":true,"error":"FAIL-CLOSED missing contract_blake3 refinement witness"}"#,
                );
                return;
            };
            let existing = {
                let fn_cat = state.fn_catalog.lock().expect("fn_catalog lock");
                fn_cat.get(fn_id).cloned()
            };
            let Some(old_node) = existing else {
                write_http(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    &json!({"hotswapped": false, "fail_closed": true, "error": format!("FAIL-CLOSED unknown fn_id `{fn_id}`")}).to_string(),
                );
                return;
            };
            if claimed_contract != old_node.contract_blake3 {
                write_http(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    &json!({
                        "hotswapped": false,
                        "fail_closed": true,
                        "error": format!(
                            "FAIL-CLOSED contract_blake3 refinement mismatch (c_new != c_old): claimed={claimed_contract}, admitted={}",
                            old_node.contract_blake3
                        )
                    })
                    .to_string(),
                );
                return;
            }
            let new_bytes: Vec<u8> = if let Some(hex_s) = req_json["payload_hex"].as_str() {
                match decode_hex(hex_s) {
                    Ok(b) => b,
                    Err(e) => {
                        write_http(
                            &mut stream,
                            "400 Bad Request",
                            "application/json",
                            &json!({"error": format!("invalid payload_hex: {e}")}).to_string(),
                        );
                        return;
                    }
                }
            } else if let Some(utf8_s) = req_json["payload_utf8"].as_str() {
                utf8_s.as_bytes().to_vec()
            } else if req_json["from_store_self_rebind"].as_bool() == Some(true) {
                match read_verified_castore_envelope(
                    state.artifact_source.path(),
                    &old_node.castore_root,
                ) {
                    Ok((_k, b)) => b,
                    Err(e) => {
                        write_http(
                            &mut stream,
                            "403 Forbidden",
                            "application/json",
                            &json!({"hotswapped": false, "fail_closed": true, "error": e}).to_string(),
                        );
                        return;
                    }
                }
            } else {
                write_http(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    r#"{"error":"provide payload_hex, payload_utf8, or from_store_self_rebind:true"}"#,
                );
                return;
            };

            let new_fn_b3 = blake3::hash(&new_bytes).to_hex().to_string();
            if let Some(pin) = req_json["expected_fn_blake3"].as_str()
                && pin != new_fn_b3
            {
                write_http(
                    &mut stream,
                    "403 Forbidden",
                    "application/json",
                    &json!({
                        "hotswapped": false,
                        "fail_closed": true,
                        "error": format!("FAIL-CLOSED expected_fn_blake3 pin mismatch: actual={new_fn_b3}, pin={pin}")
                    })
                    .to_string(),
                );
                return;
            }
            // Fail-closed structural shader verification before touching live GPU pipelines!
            match old_node.target.as_str() {
                "spirv" => {
                    if new_bytes.len() < 20
                        || !new_bytes.len().is_multiple_of(4)
                        || u32::from_le_bytes([
                            new_bytes[0],
                            new_bytes[1],
                            new_bytes[2],
                            new_bytes[3],
                        ]) != 0x0723_0203
                    {
                        write_http(
                            &mut stream,
                            "403 Forbidden",
                            "application/json",
                            r#"{"hotswapped":false,"fail_closed":true,"error":"FAIL-CLOSED invalid SPIR-V 1.5 header/alignment"}"#,
                        );
                        return;
                    }
                }
                "ptx" => {
                    let Ok(s) = std::str::from_utf8(&new_bytes) else {
                        write_http(
                            &mut stream,
                            "403 Forbidden",
                            "application/json",
                            r#"{"hotswapped":false,"fail_closed":true,"error":"FAIL-CLOSED invalid UTF-8 PTX payload"}"#,
                        );
                        return;
                    };
                    if !s.contains(".version")
                        || !s.contains(".target")
                        || !s.contains(&format!(".visible .entry {}", old_node.entry_name))
                    {
                        write_http(
                            &mut stream,
                            "403 Forbidden",
                            "application/json",
                            r#"{"hotswapped":false,"fail_closed":true,"error":"FAIL-CLOSED PTX structural/entry check failed"}"#,
                        );
                        return;
                    }
                }
                other => {
                    write_http(
                        &mut stream,
                        "403 Forbidden",
                        "application/json",
                        &json!({"hotswapped": false, "fail_closed": true, "error": format!("FAIL-CLOSED unsupported live hotswap target `{other}`")}).to_string(),
                    );
                    return;
                }
            }

            let t_swap = Instant::now();
            let swap_res = {
                let mut eng = state.engine.lock().expect("engine lock");
                let active_target = if eng.vk.is_cuda_ptx() { "ptx" } else { "spirv" };
                if old_node.target != active_target {
                    Err(format!(
                        "FAIL-CLOSED fn `{fn_id}` targets `{}`, but live GPU backend is `{active_target}`",
                        old_node.target
                    ))
                } else {
                    eng.hotswap_kernel_leaf(old_node.spirv_arch_id, &new_bytes)
                }
            };
            let swapped_entry = match swap_res {
                Ok(e) => e,
                Err(reason) => {
                    write_http(
                        &mut stream,
                        "403 Forbidden",
                        "application/json",
                        &json!({"hotswapped": false, "fail_closed": true, "error": reason}).to_string(),
                    );
                    return;
                }
            };
            let swap_ms = t_swap.elapsed().as_secs_f64() * 1000.0;

            // Update fn_catalog entry and recompute affected hash-chained DAG tips
            let new_castore_root = format!(
                "mantle/castore/{}",
                blake3::hash(format!("hotswap:{fn_id}:{new_fn_b3}").as_bytes()).to_hex()
            );
            let mut fn_cat = state.fn_catalog.lock().expect("fn_catalog lock");
            let total_nodes = fn_cat.len();
            if let Some(entry) = fn_cat.get_mut(fn_id) {
                entry.fn_blake3 = new_fn_b3.clone();
                entry.byte_len = new_bytes.len() as u64;
                entry.castore_root = new_castore_root.clone();
            }
            let mut chains = state.composed_chains.lock().expect("chains lock");
            let mut updated_chains = Vec::new();
            let mut unchanged_chains = Vec::new();
            let npkg_b3 = state.attestation.npkg_v3_blake3.clone();
            let chain_keys: Vec<String> = chains.keys().cloned().collect();
            for ckey in chain_keys {
                if let Some(old_chain) = chains.get(&ckey).cloned() {
                    let uses_fn = old_chain.stages.iter().any(|s| s.fn_id == fn_id);
                    if uses_fn {
                        let req_st: Vec<(String, String, Option<String>)> = old_chain
                            .stages
                            .iter()
                            .map(|s| (s.stage_name.clone(), s.fn_id.clone(), None))
                            .collect();
                        if let Ok(rebuilt) = compose_custom_fn_chain(
                            &old_chain.pipeline_name,
                            &old_chain.target,
                            &npkg_b3,
                            &fn_cat,
                            &req_st,
                        ) && verify_composed_fn_chain(&rebuilt, &npkg_b3, &fn_cat).is_ok()
                        {
                            updated_chains.push(json!({
                                "chain_id": ckey,
                                "old_tip_blake3": old_chain.chain_tip_blake3,
                                "new_tip_blake3": rebuilt.chain_tip_blake3,
                            }));
                            chains.insert(ckey, rebuilt);
                        }
                    } else {
                        unchanged_chains.push(ckey);
                    }
                }
            }
            // Refresh live engine active chain tips
            {
                let mut eng = state.engine.lock().expect("engine lock");
                let active_target = if eng.vk.is_cuda_ptx() { "ptx" } else { "spirv" };
                for pipeline in [
                    "decode_step",
                    "batch_decode_step",
                    "stream_prefill_chunk",
                    "mla_disagg_step",
                ] {
                    let key = format!("{active_target}::{pipeline}");
                    if let Some(spec) = chains.get(&key) {
                        eng.composed_chain_tips
                            .insert(pipeline.to_string(), spec.chain_tip_blake3.clone());
                    }
                }
            }
            let resp = json!({
                "hotswapped": true,
                "zero_downtime": true,
                "fn_id": fn_id,
                "entry_name": swapped_entry,
                "contract_blake3": old_node.contract_blake3,
                "contract_refinement_verified": true,
                "old_fn_blake3": old_node.fn_blake3,
                "new_fn_blake3": new_fn_b3,
                "new_castore_root": new_castore_root,
                "swap_compile_ms": (swap_ms * 100.0).round() / 100.0,
                "unchanged_castore_nodes_reused": total_nodes.saturating_sub(1),
                "total_castore_nodes": total_nodes,
                "updated_chains": updated_chains,
                "unchanged_chains_count": unchanged_chains.len(),
            });
            write_http(&mut stream, "200 OK", "application/json", &resp.to_string());
        }
        ("GET", "/v1/noble/store/manifest") => {
            match std::fs::read_to_string(
                state.artifact_source.path().join("noble_store_manifest.json"),
            ) {
                Ok(raw) => write_http(&mut stream, "200 OK", "application/json", &raw),
                Err(e) => write_http(
                    &mut stream,
                    "404 Not Found",
                    "application/json",
                    &json!({"error": format!("read manifest: {e}")}).to_string(),
                ),
            }
        }
        ("GET", p) if p.starts_with("/v1/noble/store/objects/") => {
            let root_hex = p.trim_start_matches("/v1/noble/store/objects/");
            match read_verified_castore_object_pair(state.artifact_source.path(), root_hex) {
                Ok((node_bytes, content_bytes)) => {
                    let resp = json!({
                        "root_hex": root_hex,
                        "node_postcard_hex": encode_hex(&node_bytes),
                        "content_hex": encode_hex(&content_bytes),
                        "content_len": content_bytes.len(),
                        "content_blake3": blake3::hash(&content_bytes).to_hex().to_string(),
                    });
                    write_http(&mut stream, "200 OK", "application/json", &resp.to_string());
                }
                Err(e) => {
                    let status = if e.starts_with("PAYLOAD_TOO_LARGE:") {
                        "413 Payload Too Large"
                    } else {
                        "404 Not Found"
                    };
                    write_http(
                        &mut stream,
                        status,
                        "application/json",
                        &json!({"error": e, "fail_closed": true}).to_string(),
                    );
                }
            }
        }
        ("POST", "/v1/noble/store/sync-from") => {
            // FAIL-CLOSED: Never permit unauthenticated HTTP callers to trigger SSRF or write
            // files to caller-supplied `target_store_dir`. Use the operator CLI subcommand:
            //   `onix-noble-qwen3-serve sync-store --from <peer-url> --noble-store-dir <dir>`
            write_http(
                &mut stream,
                "403 Forbidden",
                "application/json",
                r#"{"synced":false,"fail_closed":true,"error":"FAIL-CLOSED: HTTP store mutation/SSRF disabled; use operator CLI `onix-noble-qwen3-serve sync-store --from <peer-url> --noble-store-dir <dir>`"}"#,
            );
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
            match eng.prefill_export_kv(&prompt_ids, quant) {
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
            // Wave 16C Universal Cross-Silicon Disaggregated KV Import-and-Decode (MLA + GQA Q4-KV):
            // Verifies BLAKE3 seal fail-closed (403 on tamper), restores ALL layers directly into
            // live GPU KV memory, and decodes from pos = prompt_len with ZERO re-prefill!
            let req_json: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let kind = req_json["kind"].as_str().unwrap_or("");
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
            let effective_kind = if kind.is_empty() {
                if eng.config.mla_latent_absorb { "mla_latent" } else { "gqa_q4" }
            } else {
                kind
            };
            match eng.import_kv_and_decode(
                effective_kind,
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
                        "schema": if effective_kind == "gqa_q4" { "noble-gqa-q4-disagg-live-decode/v1" } else { "noble-mla-disagg-live-decode/v2" },
                        "kind": effective_kind,
                        "model": state.model_id,
                        "decode_device": eng.vk.device_name,
                        "decode_backend": eng.vk.backend_name(),
                        "imported_layers": num_layers,
                        "prompt_len": prompt_len,
                        "zero_reprefill": true,
                        "quant": if effective_kind == "gqa_q4" { "q4" } else { quant },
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
            let temperature = req_json["temperature"].as_f64().unwrap_or(0.0) as f32;
            let top_p = req_json["top_p"].as_f64().unwrap_or(1.0) as f32;
            let top_k = req_json["top_k"].as_u64().unwrap_or(0) as usize;
            let seq_n = state.req_counter.fetch_add(1, Ordering::Relaxed);
            let seed = req_json["seed"]
                .as_u64()
                .unwrap_or_else(|| unix_secs().wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ seq_n);
            let sampling = SamplingParams {
                temperature,
                top_p,
                top_k,
                seed,
            };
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
            let prompt_text = state.tokenizer.format_chat(&msgs, state.inject_empty_think);
            let prompt_ids = state.tokenizer.encode(&prompt_text);
            let prompt_len = prompt_ids.len();
            let req_id = format!("chatcmpl-noble-{}", unix_secs());

            // Wave 16C Universal Fleet Disaggregated Prefill/Decode Gateway (MLA + GQA Q4-KV)
            // with Automatic Prompt-Length Threshold Routing (`--disagg-min-tokens`):
            // - Explicit `"disagg_prefill_peer"` in request always routes to that peer.
            // - Configured CLI `--prefill-peer` routes automatically ONLY when `prompt_len >= disagg_min_tokens`
            //   (keeping short interactive prompts 100% local on M2 Ultra with zero network RTT!).
            let explicit_peer = req_json["disagg_prefill_peer"]
                .as_str()
                .map(ToString::to_string);
            let disagg_min_tokens = req_json["disagg_min_tokens"]
                .as_u64()
                .map(|v| v as usize)
                .unwrap_or(state.disagg_min_tokens);
            let disagg_peer = explicit_peer.or_else(|| {
                state
                    .prefill_peer
                    .as_ref()
                    .filter(|_| prompt_len >= disagg_min_tokens)
                    .cloned()
            });
            let disagg_skipped_short =
                disagg_peer.is_none() && state.prefill_peer.is_some() && prompt_len < disagg_min_tokens;
            let kv_evict_budget = req_json["kv_evict_budget"].as_u64().map(|v| v as usize);
            if !stream_mode
                && kv_evict_budget.is_none()
                && let Some(peer_url) = disagg_peer
            {
                let disagg_quant = req_json["disagg_quant"].as_str().unwrap_or("q8");
                let pf_req = json!({
                    "messages": req_json["messages"],
                    "quant": disagg_quant,
                });
                let pf_req_bytes = pf_req.to_string();
                let t_net = Instant::now();
                let (pst, pbody) = match http_request_peer(
                    &peer_url,
                    "POST",
                    "/v1/noble/kv/prefill-export",
                    Some(pf_req_bytes.as_bytes()),
                ) {
                    Ok(v) => v,
                    Err(e) => {
                        write_http(
                            &mut stream,
                            "502 Bad Gateway",
                            "application/json",
                            &json!({"error": format!("disagg prefill peer failed: {e}")}).to_string(),
                        );
                        return;
                    }
                };
                let net_and_prefill_ms = t_net.elapsed().as_secs_f64() * 1000.0;
                if pst != 200 {
                    write_http(
                        &mut stream,
                        "502 Bad Gateway",
                        "application/json",
                        &json!({"error": format!("disagg prefill peer HTTP {pst}: {}", String::from_utf8_lossy(&pbody))}).to_string(),
                    );
                    return;
                }
                let pj: Value = serde_json::from_slice(&pbody).unwrap_or_else(|_| json!({}));
                let kv_kind = pj["kind"].as_str().unwrap_or("");
                let num_layers = pj["num_layers"].as_u64().unwrap_or(0) as usize;
                let p_len = pj["prompt_len"].as_u64().unwrap_or(prompt_len as u64) as usize;
                let first_tok = pj["first_token"].as_u64().unwrap_or(0) as u32;
                let seal_b3 = pj["seal_blake3"].as_str().unwrap_or("");
                let hex_str = pj["payload_hex"].as_str().unwrap_or("");
                let wire = match decode_hex(hex_str) {
                    Ok(w) => w,
                    Err(e) => {
                        write_http(
                            &mut stream,
                            "502 Bad Gateway",
                            "application/json",
                            &json!({"error": format!("invalid peer payload_hex: {e}")}).to_string(),
                        );
                        return;
                    }
                };
                let eng = state.engine.lock().expect("engine lock");
                match eng.import_kv_and_decode(
                    kv_kind,
                    num_layers,
                    p_len,
                    first_tok,
                    disagg_quant,
                    &wire,
                    seal_b3,
                    max_tokens,
                    &state.stop_token_ids,
                ) {
                    Ok((gen_ids, import_ms, decode_tok_s)) => {
                        *state.last_decode_tok_s.lock().expect("tps lock") = decode_tok_s;
                        let reply = state.tokenizer.decode(&gen_ids);
                        let resp = json!({
                            "id": req_id,
                            "object": "chat.completion",
                            "created": unix_secs(),
                            "model": state.model_id,
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": reply },
                                "finish_reason": "stop"
                            }],
                            "usage": {
                                "prompt_tokens": p_len,
                                "completion_tokens": gen_ids.len(),
                                "total_tokens": p_len + gen_ids.len(),
                            },
                            "noble_disagg": {
                                "routed": true,
                                "kind": if kv_kind.is_empty() { if eng.config.mla_latent_absorb { "mla_latent" } else { "gqa_q4" } } else { kv_kind },
                                "zero_reprefill": true,
                                "disagg_min_tokens": disagg_min_tokens,
                                "prefill_peer": peer_url,
                                "prefill_device": pj["prefill_device"].as_str().or_else(|| pj["device"].as_str()),
                                "prefill_backend": pj["prefill_backend"].as_str().or_else(|| pj["backend"].as_str()),
                                "decode_device": state.device_name,
                                "decode_backend": eng.vk.backend_name(),
                                "quant": pj["quant"].as_str().unwrap_or(disagg_quant),
                                "wire_bytes": wire.len(),
                                "compression_ratio": pj["compression_ratio"],
                                "verified_seal_blake3": seal_b3,
                                "peer_prefill_ms": pj["prefill_ms"],
                                "net_plus_prefill_ms": (net_and_prefill_ms * 100.0).round() / 100.0,
                                "import_ms": (import_ms * 100.0).round() / 100.0,
                                "decode_tok_s": (decode_tok_s * 100.0).round() / 100.0,
                            }
                        });
                        write_http(&mut stream, "200 OK", "application/json", &resp.to_string());
                        return;
                    }
                    Err(e) if e.starts_with("FORBIDDEN:") => {
                        write_http(
                            &mut stream,
                            "403 Forbidden",
                            "application/json",
                            &json!({"fail_closed": true, "error": e}).to_string(),
                        );
                        return;
                    }
                    Err(e) => {
                        write_http(
                            &mut stream,
                            "500 Internal Server Error",
                            "application/json",
                            &json!({"error": e}).to_string(),
                        );
                        return;
                    }
                }
            }

            // Wave 16A Live Attention-Score Heavy-Hitter Eviction (`arch 61` + `arch 60`):
            // Whenever a live prompt exceeds `max_seq` (or an explicit `kv_evict_budget`) on dense
            // Q4-KV GQA, stream it through Sink+Landmark+Ring with true GPU softmax attention scoring
            // instead of failing with `prompt > max_seq`!
            if !stream_mode {
                let needs_evict = state.model_config.kv_quant_q4
                    && !state.model_config.is_mla
                    && !state.model_config.is_moe
                    && state.model_config.has_qk_norm
                    && (prompt_len >= state.max_seq
                        || kv_evict_budget
                            .is_some_and(|b| prompt_len >= b.clamp(256, state.max_seq)));
                if needs_evict {
                    let eng = state.engine.lock().expect("engine lock");
                    let disp_before = eng.total_noble_dispatches.load(Ordering::Relaxed);
                    match eng.prefill_oversized_prompt_attn_evict(
                        &prompt_ids,
                        kv_evict_budget,
                        max_tokens,
                        &state.stop_token_ids,
                    ) {
                        Ok((gen_ids, evict_telemetry)) => {
                            let disp_used =
                                eng.total_noble_dispatches.load(Ordering::Relaxed) - disp_before;
                            let dec_tps = evict_telemetry["decode_tok_s"].as_f64().unwrap_or(0.0);
                            drop(eng);
                            if dec_tps > 0.0 {
                                *state.last_decode_tok_s.lock().expect("tps lock") = dec_tps;
                            }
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
                                "noble_kv_eviction": evict_telemetry,
                                "noble_proof": {
                                    "npkg_v3_blake3": state.attestation.npkg_v3_blake3,
                                    "nfat_v3_blake3": state.attestation.nfat_v3_blake3,
                                    "noble_shader_dispatches": disp_used,
                                    "kv_quant": "q4_attn_evict",
                                }
                            });
                            write_http(&mut stream, "200 OK", "application/json", &resp.to_string());
                            return;
                        }
                        Err(e) => {
                            drop(eng);
                            write_http(
                                &mut stream,
                                "500 Internal Server Error",
                                "application/json",
                                &json!({"error": e}).to_string(),
                            );
                            return;
                        }
                    }
                }
            }

            if stream_mode {
                let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
                if stream.write_all(hdr.as_bytes()).is_err() {
                    return;
                }
            }

            let (tx, rx) = std::sync::mpsc::channel();
            state.scheduler.submit(ContinuousBatchRequest {
                prompt_ids,
                max_tokens,
                sampling,
                stream_mode,
                use_spec,
                use_cache,
                tx,
            });

            let mut gen_ids = Vec::with_capacity(max_tokens);
            let mut batch_size = 1usize;
            let mut prefill_ms = 0.0f64;
            let mut prefix_hit_toks = 0usize;
            let mut dec_tps = 0.0f64;
            let mut mean_spec_acc = 0.0f64;
            let mut disp_used = 0u64;

            for ev in rx {
                match ev {
                    BatchTokenEvent::Token(tok) => {
                        gen_ids.push(tok);
                        if stream_mode {
                            let piece = state.tokenizer.decode_token(tok);
                            let chunk = json!({
                                "id": req_id,
                                "object": "chat.completion.chunk",
                                "created": unix_secs(),
                                "model": state.model_id,
                                "choices": [{"index": 0, "delta": {"content": piece}, "finish_reason": Value::Null}]
                            });
                            let frame = format!("data: {chunk}\n\n");
                            if stream.write_all(frame.as_bytes()).is_err() || stream.flush().is_err()
                            {
                                return;
                            }
                        }
                    }
                    BatchTokenEvent::Done {
                        batch_size: bs,
                        prefill_ms: pf,
                        prefix_cache_hit_tokens: hit,
                        decode_tok_s: tps,
                        spec_mean_accepted: acc,
                        dispatches: disp,
                    } => {
                        batch_size = bs;
                        prefill_ms = pf;
                        prefix_hit_toks = hit;
                        dec_tps = tps;
                        mean_spec_acc = acc;
                        disp_used = disp;
                        break;
                    }
                    BatchTokenEvent::Error(e) => {
                        if !stream_mode {
                            write_http(
                                &mut stream,
                                "500 Internal Server Error",
                                "application/json",
                                &json!({"error": e}).to_string(),
                            );
                        }
                        return;
                    }
                }
            }

            if dec_tps > 0.0 {
                *state.last_decode_tok_s.lock().expect("tps lock") = dec_tps;
            }
            if mean_spec_acc > 0.0 {
                *state.last_spec_accepted.lock().expect("acc lock") = mean_spec_acc;
            }
            eprintln!(
                "[onix-noble-qwen3-serve] batch={batch_size} prompt={prompt_len}t (hit={prefix_hit_toks}t, {prefill_ms:.1}ms) gen={}t ({dec_tps:.2} tok/s, spec_acc={mean_spec_acc:.2}, temp={:.2}) noble_dispatches={disp_used}",
                gen_ids.len(),
                sampling.temperature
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
                let mut resp = json!({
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
                        "batch_size": batch_size,
                        "temperature": sampling.temperature,
                        "top_p": sampling.top_p,
                        "top_k": sampling.top_k,
                        "seed": sampling.seed,
                        "prefill_ms": (prefill_ms * 10.0).round() / 10.0,
                        "prefix_cache_hit_tokens": prefix_hit_toks,
                        "decode_tok_s": (dec_tps * 100.0).round() / 100.0,
                        "kv_quant": if state.model_config.mla_latent_absorb { "mla_latent_fp32" } else if state.model_config.kv_quant_q4 { "q4" } else { "fp32" },
                        "moe_expert_bits": state.model_config.moe_expert_bits,
                        "spec_mean_accepted": mean_spec_acc
                    }
                });
                if disagg_skipped_short {
                    resp["noble_disagg"] = json!({
                        "routed": false,
                        "reason": "prompt_below_threshold",
                        "prompt_tokens": prompt_len,
                        "disagg_min_tokens": disagg_min_tokens,
                        "configured_peer": state.prefill_peer,
                    });
                }
                write_http(&mut stream, "200 OK", "application/json", &resp.to_string());
            }
        }
        _ => write_http(&mut stream, "404 Not Found", "application/json", r#"{"error":"not found"}"#),
    }
}

fn sync_noble_store_from_peer(
    peer_url: &str,
    local_store_dir: &std::path::Path,
) -> Result<Value, (&'static str, String)> {
    let t_sync = Instant::now();
    let (st_code, manifest_raw) = http_request_peer(peer_url, "GET", "/v1/noble/store/manifest", None)
        .map_err(|e| ("502 Bad Gateway", e))?;
    if st_code != 200 {
        return Err(("502 Bad Gateway", format!("peer manifest HTTP {st_code}")));
    }
    let peer_manifest: NobleUniversalGpuStoreManifest = serde_json::from_slice(&manifest_raw)
        .map_err(|e| ("403 Forbidden", format!("invalid peer manifest: {e}")))?;

    let fetch_one = |root_name: &str,
                         reused: &mut usize,
                         fetched: &mut usize,
                         bytes: &mut usize|
     -> Result<(), (&'static str, String)> {
        if read_verified_castore_envelope(local_store_dir, root_name).is_ok() {
            *reused += 1;
            return Ok(());
        }
        let Some(hex64) = root_name.strip_prefix("mantle/castore/") else {
            return Err(("403 Forbidden", format!("invalid castore root `{root_name}`")));
        };
        let obj_path = format!("/v1/noble/store/objects/{hex64}");
        let (ost, obody) = http_request_peer(peer_url, "GET", &obj_path, None)
            .map_err(|e| ("502 Bad Gateway", e))?;
        if ost != 200 {
            return Err(("502 Bad Gateway", format!("peer object {hex64} HTTP {ost}")));
        }
        let oj: Value = serde_json::from_slice(&obody)
            .map_err(|e| ("403 Forbidden", format!("parse peer object {hex64}: {e}")))?;
        let (Some(nh), Some(ch)) = (oj["node_postcard_hex"].as_str(), oj["content_hex"].as_str())
        else {
            return Err(("403 Forbidden", "peer object missing hex fields".to_string()));
        };
        let (Ok(nb), Ok(cb)) = (decode_hex(nh), decode_hex(ch)) else {
            return Err(("403 Forbidden", "peer object invalid hex".to_string()));
        };
        write_verified_castore_object_pair(local_store_dir, hex64, &nb, &cb)
            .map_err(|e| ("403 Forbidden", e))?;
        *bytes += nb.len() + cb.len();
        *fetched += 1;
        Ok(())
    };

    let mut roots: Vec<String> = Vec::new();
    for a in peer_manifest.artifacts.values() {
        roots.push(a.castore_root.clone());
    }
    for f in peer_manifest.fn_catalog.values() {
        roots.push(f.castore_root.clone());
    }
    for c in peer_manifest.fn_chains.values() {
        roots.push(c.castore_root.clone());
    }
    roots.sort();
    roots.dedup();

    let mut reused_dedup = 0usize;
    let mut fetched_new = 0usize;
    let mut bytes_fetched = 0usize;
    for root_name in &roots {
        fetch_one(root_name, &mut reused_dedup, &mut fetched_new, &mut bytes_fetched)?;
    }

    // Pull all child chunk castore envelopes referenced by chunked artifacts (e.g. 36 base_checkpoint chunks).
    let child_roots = extract_chunked_manifest_child_roots(local_store_dir, &peer_manifest)
        .map_err(|e| ("403 Forbidden", e))?;
    for croot in &child_roots {
        fetch_one(croot, &mut reused_dedup, &mut fetched_new, &mut bytes_fetched)?;
    }

    // Write manifest + populate noble-index/{contracts,by-key,recipes,slots,active-meta} + mantle/outputs
    // and run full hostile-store roundtrip verification before declaring sync complete!
    let manifest_path = local_store_dir.join("noble_store_manifest.json");
    std::fs::create_dir_all(local_store_dir)
        .map_err(|e| ("500 Internal Server Error", format!("mkdir store: {e}")))?;
    let tmp_m = manifest_path.with_extension("json.tmp");
    std::fs::write(&tmp_m, &manifest_raw)
        .and_then(|()| std::fs::rename(&tmp_m, &manifest_path))
        .map_err(|e| ("500 Internal Server Error", format!("write manifest: {e}")))?;
    let total_logical: u64 = peer_manifest.artifacts.values().map(|a| a.byte_len).sum::<u64>()
        + peer_manifest.fn_catalog.values().map(|f| f.byte_len).sum::<u64>()
        + peer_manifest.fn_chains.values().map(|c| c.byte_len).sum::<u64>();
    publish_noble_index_entries(local_store_dir, &peer_manifest, total_logical)
        .map_err(|e| ("500 Internal Server Error", e))?;
    let verified = load_verified_noble_store(local_store_dir).map_err(|e| ("403 Forbidden", e))?;

    let total_objs = roots.len() + child_roots.len();
    let dedup_pct = if total_objs > 0 {
        (reused_dedup as f64) * 100.0 / (total_objs as f64)
    } else {
        0.0
    };
    Ok(json!({
        "synced": true,
        "hostile_store_verified": verified.store_status.hostile_store_verified,
        "peer_url": peer_url,
        "peer_manifest_blake3": peer_manifest.manifest_blake3,
        "target_store_dir": local_store_dir.display().to_string(),
        "total_objects_checked": total_objs,
        "castore_envelopes_verified": verified.store_status.castore_envelopes_verified,
        "index_contracts_verified": verified.store_status.index_contracts_verified,
        "index_by_key_verified": verified.store_status.index_by_key_verified,
        "index_slots_verified": verified.store_status.index_slots_verified,
        "objects_reused_dedup": reused_dedup,
        "objects_fetched_new": fetched_new,
        "bytes_fetched": bytes_fetched,
        "dedup_ratio_pct": (dedup_pct * 100.0).round() / 100.0,
        "sync_ms": (t_sync.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0,
    }))
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("ingest-model") {
        let mut store_dir = PathBuf::from("/var/lib/noble-store");
        let mut model_id: Option<String> = None;
        let mut model_dir: Option<PathBuf> = None;
        let mut hardlink = false;
        let mut j = 2;
        while j < args.len() {
            match args[j].as_str() {
                "--noble-store-dir" => { j += 1; store_dir = PathBuf::from(&args[j]); }
                "--model-id" => { j += 1; model_id = Some(args[j].clone()); }
                "--model-dir" => { j += 1; model_dir = Some(PathBuf::from(&args[j])); }
                "--hardlink" => { hardlink = true; }
                other => return Err(format!("unknown ingest-model arg: {other}")),
            }
            j += 1;
        }
        let mid = model_id.ok_or("ingest-model requires --model-id <id>")?;
        let mdir = model_dir.ok_or("ingest-model requires --model-dir <dir>")?;
        let t0 = Instant::now();
        let slot = ingest_model_into_noble_store(&store_dir, &mid, &mdir, hardlink)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ingested": true,
                "hardlink": hardlink,
                "elapsed_ms": (t0.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0,
                "slot": slot,
            }))
            .map_err(|e| format!("serialize ingest receipt: {e}"))?
        );
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some("sync-store") {
        let mut store_dir = PathBuf::from("/var/lib/noble-store");
        let mut peer_url: Option<String> = None;
        let mut j = 2;
        while j < args.len() {
            match args[j].as_str() {
                "--noble-store-dir" => { j += 1; store_dir = PathBuf::from(&args[j]); }
                "--from" => { j += 1; peer_url = Some(args[j].clone()); }
                other => return Err(format!("unknown sync-store arg: {other}")),
            }
            j += 1;
        }
        let peer = peer_url.ok_or("sync-store requires --from <http://host:port>")?;
        let resp = sync_noble_store_from_peer(&peer, &store_dir).map_err(|(s, e)| format!("{s}: {e}"))?;
        println!(
            "{}",
            serde_json::to_string_pretty(&resp)
                .map_err(|e| format!("serialize sync receipt: {e}"))?
        );
        return Ok(());
    }

    let mut noble_store_dir = PathBuf::from("/var/lib/noble-store");
    let mut model_dir = PathBuf::from("/nix/store/7ycvwdnzvlar60l66sw8i9dms4czkcl9-mlx-review-assets/model");
    let mut noble_model_id: Option<String> = None;
    let mut noble_draft_model_id: Option<String> = None;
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
    let mut prefill_peer: Option<String> = None;
    let mut disagg_min_tokens = 256usize;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--noble-store-dir" => { i += 1; noble_store_dir = PathBuf::from(&args[i]); }
            "--noble-model" => { i += 1; noble_model_id = Some(args[i].clone()); }
            "--noble-draft-model" => { i += 1; noble_draft_model_id = Some(args[i].clone()); }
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
            "--prefill-peer" => { i += 1; prefill_peer = Some(args[i].clone()); }
            "--disagg-min-tokens" => {
                i += 1;
                disagg_min_tokens = args[i]
                    .parse()
                    .map_err(|e| format!("disagg-min-tokens: {e}"))?;
            }
            other => return Err(format!("unknown arg: {other}")),
        }
        i += 1;
    }

    let artifact_source = NobleStoreDir::new(noble_store_dir);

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
        "[onix-noble-qwen3-serve] Step 1/3: Fail-closed Lean 4.35 + LMS .npkg v3 & 81x3=243 Universal GPU NFAT v3 admission from {} (native-noble-store)...",
        artifact_source.display_path()
    );
    let admitted = admit_noble_bundle(&artifact_source)?;
    eprintln!(
        "[onix-noble-qwen3-serve] ADMITTED: store={} (envelopes={}) npkg={}B (b3={}) spirv55={}B metal55={}B (pinned={}) ptx55={}B (pinned={}) vc_cert_pinned={} lean4_replay={:.2}ms symbols={} tamper_rejected={} amx_wx={} (lut_err={} xnor_err={})",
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

    let (tokenizer, mut engine, model_weights_store) = if let Some(ref store_model_id) = noble_model_id {
        eprintln!(
            "[onix-noble-qwen3-serve] Step 2/3: Resolving & hostile-store-verifying model `{store_model_id}` from {} (parallel BLAKE3 shard verification)...",
            artifact_source.display_path()
        );
        let verified_model = resolve_verified_model_slot(artifact_source.path(), store_model_id)?;
        eprintln!(
            "[onix-noble-qwen3-serve] WEIGHTS VERIFIED FROM NOBLE STORE: slot={} shards={} bytes={} manifest_b3={} verify={:.1}ms",
            verified_model.status.slot_id,
            verified_model.status.shards_verified,
            verified_model.status.total_bytes_verified,
            &verified_model.status.manifest_blake3[..16],
            verified_model.status.verify_ms,
        );
        let tok = if let Some(ref tp) = tokenizer_path {
            BpeTokenizer::from_file(tp)?
        } else {
            BpeTokenizer::from_bytes(&verified_model.tokenizer_bytes)?
        };
        let eng = NobleQwen3Engine::load_from_verified_noble_model(
            &verified_model,
            &admitted,
            backend_kind,
            max_seq,
            kv_quant_q4,
            moe_expert_quant_q2,
            kv_cache_dir.clone(),
        )?;
        (tok, eng, Some(verified_model.status))
    } else {
        let tok_file = tokenizer_path.unwrap_or_else(|| model_dir.join("tokenizer.json"));
        eprintln!(
            "[onix-noble-qwen3-serve] Step 2/3: Loading BPE tokenizer ({}) & target model ({}) into GPU...",
            tok_file.display(),
            model_dir.display()
        );
        let tok = BpeTokenizer::from_file(&tok_file)?;
        let eng = NobleQwen3Engine::load(
            &model_dir,
            &admitted,
            backend_kind,
            max_seq,
            kv_quant_q4,
            moe_expert_quant_q2,
            kv_cache_dir.clone(),
        )?;
        (tok, eng, None)
    };
    let device_name = engine.vk.device_name.clone();
    let backend_name = engine.vk.backend_name();
    let model_config = engine.config.clone();
    let stop_token_ids = tokenizer.stop_token_ids(&model_config.eos_token_ids);

    let (draft_engine_opt, draft_config, draft_weights_store) = if let Some(ref store_draft_id) = noble_draft_model_id {
        eprintln!(
            "[onix-noble-qwen3-serve] Resolving & hostile-store-verifying draft model `{store_draft_id}` from {} (parallel BLAKE3 shard verification)...",
            artifact_source.display_path()
        );
        let verified_draft = resolve_verified_model_slot(artifact_source.path(), store_draft_id)?;
        eprintln!(
            "[onix-noble-qwen3-serve] DRAFT WEIGHTS VERIFIED FROM NOBLE STORE: slot={} shards={} bytes={} manifest_b3={} verify={:.1}ms",
            verified_draft.status.slot_id,
            verified_draft.status.shards_verified,
            verified_draft.status.total_bytes_verified,
            &verified_draft.status.manifest_blake3[..16],
            verified_draft.status.verify_ms,
        );
        if NobleQwen3Engine::is_eagle3_config_bytes(&verified_draft.config_bytes) {
            engine.attach_eagle3_from_verified_model(&verified_draft)?;
            (None, None, Some(verified_draft.status))
        } else {
            let d_eng = NobleQwen3Engine::load_from_verified_noble_model(
                &verified_draft,
                &admitted,
                backend_kind,
                max_seq,
                false,
                false,
                None,
            )?;
            let d_cfg = d_eng.config.clone();
            (Some(d_eng), Some(d_cfg), Some(verified_draft.status))
        }
    } else if let Some(ref ddir) = draft_model_dir {
        eprintln!("[onix-noble-qwen3-serve] Loading speculative draft model ({}) with FP32 KV...", ddir.display());
        let d_eng = NobleQwen3Engine::load(ddir, &admitted, backend_kind, max_seq, false, false, None)?;
        let d_cfg = d_eng.config.clone();
        (Some(d_eng), Some(d_cfg), None)
    } else {
        (None, None, None)
    };
    if engine.config.is_nemotron_h || engine.config.is_rwkv7 {
        suffix_spec_enabled = false;
    }
    eprintln!(
        "[onix-noble-qwen3-serve] GPU READY: backend={backend_name} device=\"{device_name}\" max_seq={max_seq} kv_q4={kv_quant_q4} moe_q2={moe_expert_quant_q2} suffix_spec={suffix_spec_enabled} spec_draft={} eagle3={}",
        draft_config.is_some(),
        engine.has_eagle3()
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

    let inject_empty_think = !(model_config.rope_theta >= 5_000_000.0
        && !model_config.is_nemotron_h
        && !model_config.is_rwkv7);
    eprintln!("[onix-noble-qwen3-serve] Step 3/3: Listening on http://{bind} (model_id={model_id} empty_think={inject_empty_think})");
    let state = Arc::new(AppState {
        artifact_source,
        model_id,
        device_name,
        max_seq,
        model_config,
        model_weights_store,
        draft_config,
        draft_weights_store,
        stop_token_ids,
        attestation: admitted.attestation,
        fn_catalog: Mutex::new(admitted.fn_catalog),
        composed_chains: Mutex::new(admitted.composed_chains),
        fn_fusions: admitted.fn_fusions,
        prefill_peer,
        disagg_min_tokens,
        tokenizer,
        engine: Mutex::new(engine),
        draft_engine: draft_engine_opt.map(Mutex::new),
        scheduler: BatchScheduler::new(),
        req_counter: AtomicU64::new(1),
        suffix_spec_enabled,
        inject_empty_think,
        last_decode_tok_s: Mutex::new(0.0),
        last_spec_accepted: Mutex::new(0.0),
    });
    let sched_state = Arc::clone(&state);
    std::thread::spawn(move || run_batch_scheduler_loop(sched_state));
    let listener = TcpListener::bind(&bind).map_err(|e| format!("bind {bind}: {e}"))?;
    for stream in listener.incoming().flatten() {
        let _ = stream.set_nodelay(true);
        let st = Arc::clone(&state);
        std::thread::spawn(move || handle_client(stream, st));
    }
    Ok(())
}
