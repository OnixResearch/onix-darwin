// SPDX-License-Identifier: Apache-2.0

//! Camera bridge supervisor (`camera-bridge`) with `cam-ctl.sock` NDJSON server
//! and unified media status telemetry (`media-status`).

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use onix_darwin_core::time::now_monotonic_ns;
use serde_json::{Map, Value, json};

use crate::audio::query_wpctl_target;
use crate::cam_ring_core::{
    find_cam_ring_bin, parse_cam_ring_header, read_cam_ring_active_payload,
};
use crate::probe::{discover_cameras, probe_audio};
use crate::util::{
    accept_with_stop, bind_unix_socket, default_runtime_dir, expand_and_abs,
    install_signal_handlers, read_bridge_state, remove_state_file, signal_stop_requested,
    unix_timestamp_f64, unlink_socket_safe, which, write_state_file,
};
use crate::{CAMERA_BRIDGE_SCHEMA, MEDIA_STATUS_SCHEMA, VERSION, crc32_ieee, fnv1a_64};

struct CamControlServer {
    ctl_sock: PathBuf,
    stop: Arc<AtomicBool>,
    requests_handled: Arc<AtomicU64>,
    thread: Option<thread::JoinHandle<()>>,
}

impl CamControlServer {
    fn start(
        ctl_sock: PathBuf,
        ring_path: PathBuf,
        source_mode: String,
        source_name: String,
        stop: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let srv = bind_unix_socket(&ctl_sock).map_err(|e| e.to_string())?;
        let requests_handled = Arc::new(AtomicU64::new(0));
        let req_count = Arc::clone(&requests_handled);
        let stop_t = Arc::clone(&stop);
        let ctl_str = ctl_sock.to_string_lossy().into_owned();
        let ring_str = ring_path.to_string_lossy().into_owned();

        let handle = thread::spawn(move || {
            while !stop_t.load(Ordering::SeqCst) && !signal_stop_requested() {
                let Ok(Some(mut conn)) =
                    accept_with_stop(&srv, &stop_t, Duration::from_millis(20))
                else {
                    break;
                };
                let _ = conn.set_read_timeout(Some(Duration::from_secs(3)));
                let _ = conn.set_write_timeout(Some(Duration::from_secs(3)));
                let Ok(clone_stream) = conn.try_clone() else {
                    continue;
                };
                let mut reader = BufReader::new(clone_stream);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            let resp = match serde_json::from_str::<Value>(trimmed) {
                                Ok(Value::Object(req)) => {
                                    req_count.fetch_add(1, Ordering::Relaxed);
                                    handle_cam_ctl_req(
                                        &req,
                                        &ring_path,
                                        &ring_str,
                                        &ctl_str,
                                        &source_mode,
                                        &source_name,
                                        &stop_t,
                                    )
                                }
                                Ok(_) => json!({
                                    "ok": false,
                                    "schema": CAMERA_BRIDGE_SCHEMA,
                                    "error": "request must be a JSON object",
                                }),
                                Err(e) => json!({
                                    "ok": false,
                                    "schema": CAMERA_BRIDGE_SCHEMA,
                                    "error": e.to_string(),
                                }),
                            };
                            let mut payload =
                                serde_json::to_string(&resp).expect("serializable JSON");
                            payload.push('\n');
                            if conn.write_all(payload.as_bytes()).is_err() {
                                break;
                            }
                            if resp
                                .get("shutting_down")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                            {
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            ctl_sock,
            stop,
            requests_handled,
            thread: Some(handle),
        })
    }

    fn requests_handled(&self) -> u64 {
        self.requests_handled.load(Ordering::Relaxed)
    }

    fn close(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        unlink_socket_safe(&self.ctl_sock);
    }
}

impl Drop for CamControlServer {
    fn drop(&mut self) {
        self.close();
    }
}

fn handle_cam_ctl_req(
    req: &Map<String, Value>,
    ring_path: &Path,
    ring_str: &str,
    ctl_str: &str,
    source_mode: &str,
    source_name: &str,
    stop: &Arc<AtomicBool>,
) -> Value {
    let action = req
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("status")
        .trim()
        .to_ascii_lowercase();

    match action.as_str() {
        "status" | "header" => {
            let hdr = parse_cam_ring_header(ring_path);
            json!({
                "ok": true,
                "schema": CAMERA_BRIDGE_SCHEMA,
                "action": action,
                "mode": source_mode,
                "source": source_name,
                "ring_path": ring_str,
                "ctl_sock": ctl_str,
                "header": hdr,
            })
        }
        "wait_frame" => {
            let after_seq = req.get("after_seq").and_then(Value::as_u64).unwrap_or(0);
            let timeout_ms = req
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(2000)
                .clamp(50, 10_000);
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            while Instant::now() < deadline
                && !stop.load(Ordering::SeqCst)
                && !signal_stop_requested()
            {
                let hdr = parse_cam_ring_header(ring_path);
                if hdr["valid"].as_bool().unwrap_or(false)
                    && hdr["seq"].as_u64().unwrap_or(0) > after_seq
                {
                    return json!({
                        "ok": true,
                        "schema": CAMERA_BRIDGE_SCHEMA,
                        "action": "wait_frame",
                        "event": "frame",
                        "seq": hdr["seq"],
                        "active_slot": hdr["active_slot"],
                        "timestamp_ns": hdr["timestamp_ns"],
                        "width": hdr["width"],
                        "height": hdr["height"],
                        "fourcc": hdr["fourcc"],
                        "frame_bytes": hdr["frame_bytes"],
                    });
                }
                thread::sleep(Duration::from_millis(10));
            }
            json!({
                "ok": false,
                "schema": CAMERA_BRIDGE_SCHEMA,
                "action": "wait_frame",
                "error": format!("timed out waiting for frame seq > {after_seq}"),
            })
        }
        "shutdown" => {
            stop.store(true, Ordering::SeqCst);
            json!({
                "ok": true,
                "schema": CAMERA_BRIDGE_SCHEMA,
                "action": "shutdown",
                "shutting_down": true,
            })
        }
        _ => json!({
            "ok": false,
            "schema": CAMERA_BRIDGE_SCHEMA,
            "error": format!("unknown camera-bridge ctl action: {action:?}"),
            "supported_actions": ["status", "header", "wait_frame", "shutdown"],
        }),
    }
}

pub struct CameraBridgeArgs {
    pub device: String,
    pub pattern: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub fourcc: String,
    pub slots: u32,
    pub ring: Option<String>,
    pub frames: u64,
    pub ctl_sock: Option<String>,
    pub cam_ring_bin: Option<String>,
    pub runtime_dir: Option<String>,
    pub state_file: Option<String>,
    pub dev_dir: String,
    pub sys_dir: String,
    pub no_fallback: bool,
    pub dry_run: bool,
    pub emit_json: bool,
}

pub fn cmd_camera_bridge(args: &CameraBridgeArgs) -> Result<i32, String> {
    let rt = args
        .runtime_dir
        .as_deref()
        .map(expand_and_abs)
        .unwrap_or_else(default_runtime_dir);
    let ring_path = args
        .ring
        .as_deref()
        .map(expand_and_abs)
        .unwrap_or_else(|| rt.join("onix-ios-cam.ring"));
    let ctl_sock = args.ctl_sock.as_deref().map(expand_and_abs);
    let state_file = args
        .state_file
        .as_deref()
        .map(expand_and_abs)
        .unwrap_or_else(|| rt.join("onix-ios-cam-bridge.json"));

    let cam_ring_bin = find_cam_ring_bin(args.cam_ring_bin.as_deref());
    let mut fallback_to_pattern = false;

    let (source_mode, source_name) = if args.device == "test-pattern" {
        ("pattern".to_string(), args.pattern.clone())
    } else if args.device == "auto" {
        let cams = discover_cameras(Path::new(&args.dev_dir), Path::new(&args.sys_dir));
        let usable = cams
            .into_iter()
            .find(|c| c.get("readable").and_then(Value::as_bool).unwrap_or(false));
        if let Some(cam) = usable {
            (
                "v4l2".to_string(),
                cam["device"].as_str().unwrap_or_default().to_string(),
            )
        } else if !args.no_fallback {
            fallback_to_pattern = true;
            ("pattern".to_string(), args.pattern.clone())
        } else {
            let doc = json!({
                "ok": false,
                "schema": CAMERA_BRIDGE_SCHEMA,
                "error": "no readable V4L2 /dev/video* device found and --no-fallback is set",
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&doc).expect("serializable JSON")
            );
            return Ok(1);
        }
    } else {
        ("v4l2".to_string(), args.device.clone())
    };

    let exe = cam_ring_bin
        .clone()
        .unwrap_or_else(|| "onix-ios-cam-ring".to_string());
    let mut cmd: Vec<String> = vec![exe];
    if source_mode == "pattern" {
        cmd.push("--pattern".to_string());
        cmd.push(source_name.clone());
    } else {
        cmd.push("--device".to_string());
        cmd.push(source_name.clone());
    }
    cmd.extend([
        "--width".to_string(),
        args.width.to_string(),
        "--height".to_string(),
        args.height.to_string(),
        "--fps".to_string(),
        args.fps.to_string(),
        "--fourcc".to_string(),
        args.fourcc.clone(),
        "--slots".to_string(),
        args.slots.to_string(),
        "--ring".to_string(),
        ring_path.to_string_lossy().into_owned(),
    ]);
    if args.frames > 0 {
        cmd.push("--frames".to_string());
        cmd.push(args.frames.to_string());
    }

    if args.dry_run {
        let doc = json!({
            "ok": true,
            "schema": CAMERA_BRIDGE_SCHEMA,
            "version": VERSION,
            "dry_run": true,
            "mode": source_mode,
            "source": source_name,
            "fallback_to_pattern": fallback_to_pattern,
            "cam_ring_bin": cam_ring_bin,
            "ring_path": ring_path.to_string_lossy(),
            "ctl_sock": ctl_sock.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "command": cmd,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("serializable JSON")
        );
        return Ok(0);
    }

    let Some(ref real_bin) = cam_ring_bin else {
        let doc = json!({
            "ok": false,
            "schema": CAMERA_BRIDGE_SCHEMA,
            "error": "onix-ios-cam-ring binary not found (checked sibling bin dir and PATH)",
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("serializable JSON")
        );
        return Ok(1);
    };

    if let Some(parent) = ring_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    install_signal_handlers();
    let stop = Arc::new(AtomicBool::new(false));
    let summary_path = env::temp_dir().join(format!(
        "onix-cam-summary-{}-{}.json",
        std::process::id(),
        now_monotonic_ns()
    ));

    let mut ctl_server = if let Some(ref csock) = ctl_sock {
        Some(CamControlServer::start(
            csock.clone(),
            ring_path.clone(),
            source_mode.clone(),
            source_name.clone(),
            Arc::clone(&stop),
        )?)
    } else {
        None
    };

    let mut cmd_args: Vec<String> = cmd[1..].to_vec();
    cmd_args.push("--summary-file".to_string());
    cmd_args.push(summary_path.to_string_lossy().into_owned());

    let mut child = Command::new(real_bin)
        .args(&cmd_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed spawning {real_bin}: {e}"))?;

    // Drain stdout/stderr concurrently in background threads so >64 KiB output
    // can never fill the pipe buffer and deadlock `try_wait()`.
    fn spawn_pipe_drainer<R: Read + Send + 'static>(pipe: Option<R>) -> thread::JoinHandle<Vec<u8>> {
        const MAX_CAPTURE: usize = 1024 * 1024;
        thread::spawn(move || {
            let mut captured = Vec::new();
            if let Some(mut r) = pipe {
                let mut chunk = [0u8; 8192];
                loop {
                    match r.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            let rem = MAX_CAPTURE.saturating_sub(captured.len());
                            if rem > 0 {
                                captured.extend_from_slice(&chunk[..n.min(rem)]);
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            }
            captured
        })
    }

    let t_stdout = spawn_pipe_drainer(child.stdout.take());
    let t_stderr = spawn_pipe_drainer(child.stderr.take());

    write_state_file(
        Some(&state_file),
        &json!({
            "schema": CAMERA_BRIDGE_SCHEMA,
            "pid": std::process::id(),
            "producer_pid": child.id(),
            "mode": source_mode,
            "source": source_name,
            "ring_path": ring_path.to_string_lossy(),
            "ctl_sock": ctl_sock.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "width": args.width,
            "height": args.height,
            "fps": args.fps,
            "fourcc": args.fourcc,
            "started_at": unix_timestamp_f64(),
        }),
    );

    let mut ready_announced = false;
    loop {
        let exited = child.try_wait().map_err(|e| e.to_string())?;
        let hdr_now = parse_cam_ring_header(&ring_path);
        if hdr_now["valid"].as_bool().unwrap_or(false) {
            let cur_seq = hdr_now["seq"].as_u64().unwrap_or(0);
            if args.frames == 0 && !ready_announced && cur_seq >= 1 {
                ready_announced = true;
                let ready = json!({
                    "ok": true,
                    "schema": CAMERA_BRIDGE_SCHEMA,
                    "version": VERSION,
                    "event": "ready",
                    "mode": source_mode,
                    "source": source_name,
                    "ring_path": ring_path.to_string_lossy(),
                    "ctl_sock": ctl_sock.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    "seq": cur_seq,
                    "width": hdr_now["width"],
                    "height": hdr_now["height"],
                    "fourcc": hdr_now["fourcc"],
                });
                println!(
                    "{}",
                    serde_json::to_string(&ready).expect("serializable JSON")
                );
                let _ = std::io::stdout().flush();
            }
        }

        if exited.is_some() {
            break;
        }
        if stop.load(Ordering::SeqCst) || signal_stop_requested() {
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if child.try_wait().ok().flatten().is_some() {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
            }
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    let status = child.wait().map_err(|e| e.to_string())?;
    let rc = status.code().unwrap_or(-1);
    let stdout_bytes = t_stdout.join().unwrap_or_default();
    let stderr_bytes = t_stderr.join().unwrap_or_default();
    let stdout_text = String::from_utf8_lossy(&stdout_bytes).trim().to_string();
    let stderr_text = String::from_utf8_lossy(&stderr_bytes).trim().to_string();

    let producer_summary: Option<Value> = fs::read_to_string(&summary_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());

    let final_hdr = parse_cam_ring_header(&ring_path);
    let mut payload_check = json!({ "verified": false });
    if final_hdr["valid"].as_bool().unwrap_or(false)
        && final_hdr["seq"].as_u64().unwrap_or(0) > 0
        && let Ok(payload) = read_cam_ring_active_payload(&ring_path, &final_hdr)
    {
        let payload_crc32 = crc32_ieee(&payload);
        let nonzero = payload.iter().take(4096).any(|&b| b != 0)
            || payload.iter().any(|&b| b != 0);
        let expected_fb = final_hdr["frame_bytes"].as_u64().unwrap_or(0);
        let mut pmap = Map::new();
        pmap.insert("verified".to_string(), Value::Bool(true));
        pmap.insert(
            "active_slot".to_string(),
            final_hdr["active_slot"].clone(),
        );
        pmap.insert("payload_bytes".to_string(), json!(payload.len()));
        pmap.insert("expected_frame_bytes".to_string(), json!(expected_fb));
        pmap.insert(
            "size_match".to_string(),
            Value::Bool(payload.len() as u64 == expected_fb),
        );
        pmap.insert("nonzero_pixels".to_string(), Value::Bool(nonzero));
        pmap.insert(
            "crc32".to_string(),
            Value::String(format!("0x{payload_crc32:08x}")),
        );
        if let Some(ref ps) = producer_summary
            && let Some(prod_fnv) = ps.get("pixel_checksum_fnv1a64").and_then(Value::as_str)
        {
            pmap.insert(
                "pixel_checksum_fnv1a64".to_string(),
                Value::String(prod_fnv.to_string()),
            );
            if payload.len() <= 1024 * 1024 {
                let py_fnv = format!("0x{:016x}", fnv1a_64(&payload));
                pmap.insert("fnv1a64_match".to_string(), Value::Bool(py_fnv == prod_fnv));
                pmap.insert("python_fnv1a64".to_string(), Value::String(py_fnv));
            }
        }
        payload_check = Value::Object(pmap);
    }

    let final_seq = if final_hdr["valid"].as_bool().unwrap_or(false) {
        final_hdr["seq"].as_u64().unwrap_or(0)
    } else {
        0
    };
    let seq_advanced = if args.frames > 0 {
        final_seq >= args.frames.max(1)
    } else {
        final_seq >= 1
    };

    let ok = rc == 0
        && final_hdr["valid"].as_bool().unwrap_or(false)
        && seq_advanced
        && payload_check["verified"].as_bool().unwrap_or(false)
        && payload_check["size_match"].as_bool().unwrap_or(false)
        && payload_check["nonzero_pixels"].as_bool().unwrap_or(false);

    let ctl_reqs = ctl_server.as_ref().map_or(0, CamControlServer::requests_handled);
    if let Some(ref mut srv) = ctl_server {
        srv.close();
    }
    remove_state_file(Some(&state_file));
    let _ = fs::remove_file(&summary_path);

    let mut res_map = Map::new();
    res_map.insert("ok".to_string(), Value::Bool(ok));
    res_map.insert(
        "schema".to_string(),
        Value::String(CAMERA_BRIDGE_SCHEMA.to_string()),
    );
    res_map.insert("version".to_string(), Value::String(VERSION.to_string()));
    res_map.insert("mode".to_string(), Value::String(source_mode));
    res_map.insert("source".to_string(), Value::String(source_name));
    res_map.insert(
        "fallback_to_pattern".to_string(),
        Value::Bool(fallback_to_pattern),
    );
    res_map.insert("cam_ring_bin".to_string(), json!(cam_ring_bin));
    res_map.insert(
        "ring_path".to_string(),
        Value::String(ring_path.to_string_lossy().into_owned()),
    );
    res_map.insert(
        "ctl_sock".to_string(),
        json!(ctl_sock.as_ref().map(|p| p.to_string_lossy().into_owned())),
    );
    res_map.insert("ctl_requests_handled".to_string(), json!(ctl_reqs));
    res_map.insert("producer_returncode".to_string(), json!(rc));
    res_map.insert("seq_advanced".to_string(), Value::Bool(seq_advanced));
    res_map.insert("final_seq".to_string(), json!(final_seq));
    res_map.insert("header".to_string(), final_hdr);
    res_map.insert("payload".to_string(), payload_check);
    res_map.insert(
        "producer_summary".to_string(),
        producer_summary.unwrap_or(Value::Null),
    );
    if !ok {
        res_map.insert("stderr".to_string(), Value::String(stderr_text));
        if !stdout_text.is_empty() {
            res_map.insert("stdout".to_string(), Value::String(stdout_text));
        }
    }

    if args.emit_json || !ok || args.frames > 0 {
        println!(
            "{}",
            serde_json::to_string_pretty(&Value::Object(res_map)).expect("serializable JSON")
        );
    }

    Ok(if ok { 0 } else { 1 })
}

// ---------- Subcommand: media-status ----------

pub struct MediaStatusArgs {
    pub runtime_dir: Option<String>,
    pub dev_dir: String,
    pub sys_dir: String,
    pub ring: Option<String>,
    pub audio_state: Option<String>,
    pub camera_state: Option<String>,
    pub skip_wpctl: bool,
}

pub fn cmd_media_status(args: &MediaStatusArgs) -> i32 {
    let rt = args
        .runtime_dir
        .as_deref()
        .map(expand_and_abs)
        .unwrap_or_else(default_runtime_dir);
    let audio_probe = probe_audio(args.runtime_dir.as_deref());
    let cameras = discover_cameras(Path::new(&args.dev_dir), Path::new(&args.sys_dir));

    let audio_state_path = args
        .audio_state
        .as_deref()
        .map(expand_and_abs)
        .unwrap_or_else(|| rt.join("onix-ios-audio-bridge.json"));
    let cam_state_path = args
        .camera_state
        .as_deref()
        .map(expand_and_abs)
        .unwrap_or_else(|| rt.join("onix-ios-cam-bridge.json"));

    let audio_bridge_state = read_bridge_state(&audio_state_path);
    let cam_bridge_state = read_bridge_state(&cam_state_path);

    let ring_path = if let Some(ref r) = args.ring {
        expand_and_abs(r)
    } else if let Some(p) = cam_bridge_state.get("ring_path").and_then(Value::as_str) {
        PathBuf::from(p)
    } else {
        rt.join("onix-ios-cam.ring")
    };

    let ring_telemetry = parse_cam_ring_header(&ring_path);

    let pw_avail = audio_probe["pipewire_available"].as_bool().unwrap_or(false);
    let (sink_status, source_status) = if args.skip_wpctl || !pw_avail {
        let reason = if args.skip_wpctl {
            "skipped"
        } else {
            "pipewire socket unavailable"
        };
        (
            json!({
                "available": false,
                "target": "@DEFAULT_AUDIO_SINK@",
                "reason": reason,
            }),
            json!({
                "available": false,
                "target": "@DEFAULT_AUDIO_SOURCE@",
                "reason": reason,
            }),
        )
    } else {
        (
            query_wpctl_target("@DEFAULT_AUDIO_SINK@"),
            query_wpctl_target("@DEFAULT_AUDIO_SOURCE@"),
        )
    };

    let v4l2_count = cameras.len();
    let doc = json!({
        "ok": true,
        "schema": MEDIA_STATUS_SCHEMA,
        "version": VERSION,
        "runtime_dir": rt.to_string_lossy(),
        "audio": {
            "probe": audio_probe,
            "tools": {
                "pw_cat": which("pw-cat"),
                "pw_play": which("pw-play"),
                "pw_record": which("pw-record"),
                "pacat": which("pacat"),
                "wpctl": which("wpctl"),
            },
            "default_sink": sink_status,
            "default_source": source_status,
            "active_bridge": audio_bridge_state,
        },
        "camera": {
            "v4l2_devices": cameras,
            "v4l2_count": v4l2_count,
            "cam_ring_bin": find_cam_ring_bin(None),
            "active_bridge": cam_bridge_state,
            "ring_telemetry": ring_telemetry,
        },
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&doc).expect("serializable JSON")
    );
    0
}
