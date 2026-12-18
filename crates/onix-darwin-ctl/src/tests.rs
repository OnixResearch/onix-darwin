// SPDX-License-Identifier: Apache-2.0

//! Comprehensive unit and in-process integration tests for `onix-darwin-ctl`
//! and `onix-apple-vault` covering all 4 `DeviceBackend` implementations,
//! MCP stdio JSON-RPC 2.0 (NDJSON + Content-Length), manifest verification,
//! Mach-O/IPA inspection, and CLI parsing.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::ctl::codec::{PNG_SIGNATURE, bgra_to_ppm_p6};
use crate::ctl::mcp::{Framing, handle_rpc_message, serve_io};
use crate::ctl::registry::{
    build_backend, default_priority_order, discover_devices, select_backend,
};
use crate::ctl::remote_mac::{
    MSG_FRAME_BGRA, MSG_META_JSON, PROTO_MAGIC, PROTO_VERSION, RemoteMacBackend, parse_onix_stream,
};
use crate::ctl::vphone::{VphoneBackend, norm_to_abs, parse_vsock_spec, vphoned_rpc};
use crate::ctl::x86sim::{SFBR_HEADER_SIZE, SFBR_MAGIC, SFBR_OFF_WANT_NS, X86SimBackend};
use crate::ctl::xnulinux::XnulinuxBackend;
use crate::ctl::{BackendOptions, DeviceBackend, make_unique_temp_dir};
use crate::vault::macho::{
    CPU_TYPE_ARM64, CPU_TYPE_X86_64, FAT_MAGIC_64, LC_ENCRYPTION_INFO, LC_VERSION_MIN_IPHONEOS,
    MH_MAGIC, MH_MAGIC_64, parse_macho,
};
use crate::vault::{MANIFEST_SCHEMA, init_vault, sha256_bytes_hex, verify_manifest};

fn make_sfbr_ring(path: &Path, width: u32, height: u32, slots: u32) {
    let stride = (width * 4).div_ceil(64) * 64 + 64;
    let slot_bytes = stride * height;
    let total = SFBR_HEADER_SIZE + (slots as usize) * (slot_bytes as usize);
    let mut data = vec![0u8; total];
    data[0..4].copy_from_slice(SFBR_MAGIC);
    data[4..8].copy_from_slice(&3u32.to_le_bytes());
    data[8..12].copy_from_slice(&slots.to_le_bytes());
    data[12..16].copy_from_slice(&slot_bytes.to_le_bytes());

    let base = SFBR_HEADER_SIZE;
    for y in 0..(height as usize) {
        for x in 0..(width as usize) {
            let off = base + y * (stride as usize) + x * 4;
            data[off] = ((x * 3) & 0xFF) as u8;
            data[off + 1] = ((y * 5) & 0xFF) as u8;
            data[off + 2] = 0xCC;
            data[off + 3] = 0xFF;
        }
    }
    // Slot 0 descriptor at offset 64: <QQIIII
    data[64..72].copy_from_slice(&1u64.to_le_bytes());
    data[72..80].copy_from_slice(&123_456u64.to_le_bytes());
    data[80..84].copy_from_slice(&width.to_le_bytes());
    data[84..88].copy_from_slice(&height.to_le_bytes());
    data[88..92].copy_from_slice(&stride.to_le_bytes());
    data[92..96].copy_from_slice(&0u32.to_le_bytes());
    // latest = 0, seq = 1
    data[40..44].copy_from_slice(&0u32.to_le_bytes());
    data[32..40].copy_from_slice(&1u64.to_le_bytes());

    fs::write(path, &data).expect("write sfbr ring");
}

fn verify_png_file(path: &Path, expected_w: u32, expected_h: u32) {
    let data = fs::read(path).expect("read png");
    assert_eq!(&data[0..8], PNG_SIGNATURE);
    assert_eq!(&data[12..16], b"IHDR");
    let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    assert_eq!((w, h), (expected_w, expected_h));
}

fn spawn_mock_simhid(path: PathBuf) -> (Arc<Mutex<Vec<String>>>, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = UnixListener::bind(&path).expect("bind simhid");
    listener.set_nonblocking(true).expect("nonblocking");
    let lines = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let lines_c = Arc::clone(&lines);
    let stop_c = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_c.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let reader = BufReader::new(stream);
                    for ln in reader.lines().map_while(Result::ok) {
                        let t = ln.trim().to_string();
                        if !t.is_empty() {
                            lines_c.lock().unwrap().push(t);
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (lines, stop, handle)
}

fn spawn_mock_qmp(
    path: PathBuf,
    width: u32,
    height: u32,
) -> (Arc<Mutex<Vec<String>>>, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = UnixListener::bind(&path).expect("bind qmp");
    listener.set_nonblocking(true).expect("nonblocking");
    let cmds = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let cmds_c = Arc::clone(&cmds);
    let stop_c = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_c.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.write_all(
                        b"{\"QMP\":{\"version\":{\"qemu\":{\"major\":10,\"minor\":2,\"micro\":2}},\"capabilities\":[\"oob\"]}}\r\n",
                    );
                    let _ = stream.flush();
                    let writer = stream.try_clone().expect("clone qmp");
                    let reader = BufReader::new(stream);
                    let mut w = writer;
                    for ln in reader.lines().map_while(Result::ok) {
                        let trimmed = ln.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let req: Value = serde_json::from_str(trimmed).unwrap_or(Value::Null);
                        let cmd = req
                            .get("execute")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        cmds_c.lock().unwrap().push(cmd.clone());
                        let resp = match cmd.as_str() {
                            "qmp_capabilities" | "input-send-event" | "send-key" => {
                                "{\"return\":{}}\r\n".to_string()
                            }
                            "query-status" => {
                                "{\"return\":{\"running\":true,\"singlestep\":false,\"status\":\"running\"}}\r\n".to_string()
                            }
                            "screendump" => {
                                if let Some(fname) = req
                                    .get("arguments")
                                    .and_then(|a| a.get("filename"))
                                    .and_then(Value::as_str)
                                {
                                    let bgra = [0x99u8, 0x44, 0x22, 0xFF]
                                        .repeat((width * height) as usize);
                                    let ppm = bgra_to_ppm_p6(width, height, &bgra).unwrap();
                                    fs::write(fname, ppm).unwrap();
                                }
                                "{\"return\":{}}\r\n".to_string()
                            }
                            _ => "{\"error\":{\"class\":\"CommandNotFound\"}}\r\n".to_string(),
                        };
                        let _ = w.write_all(resp.as_bytes());
                        let _ = w.flush();
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (cmds, stop, handle)
}

fn spawn_mock_vphoned(
    path: PathBuf,
    expect_hybrid: bool,
) -> (Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = UnixListener::bind(&path).expect("bind vphoned");
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_c.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    if expect_hybrid {
                        let mut line = Vec::new();
                        let mut b = [0u8; 1];
                        while stream.read(&mut b).unwrap_or(0) == 1 {
                            line.push(b[0]);
                            if b[0] == b'\n' {
                                break;
                            }
                        }
                        if line.starts_with(b"CONNECT 1339") {
                            let _ = stream.write_all(b"OK 1339\n");
                            let _ = stream.flush();
                        }
                    }
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let hdr_end = loop {
                        if let Some(p) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p;
                        }
                        let n = stream.read(&mut buf).unwrap_or(0);
                        if n == 0 {
                            break 0;
                        }
                        raw.extend_from_slice(&buf[..n]);
                    };
                    if hdr_end == 0 {
                        continue;
                    }
                    let head = String::from_utf8_lossy(&raw[..hdr_end]);
                    let mut cl = 0usize;
                    for ln in head.split("\r\n").skip(1) {
                        if let Some((k, v)) = ln.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            cl = v.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = raw[hdr_end + 4..].to_vec();
                    while body.len() < cl {
                        let n = stream.read(&mut buf).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        body.extend_from_slice(&buf[..n]);
                    }
                    let payload: Value = serde_json::from_slice(&body[..cl]).unwrap_or(Value::Null);
                    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
                    let result = match method {
                        "apps.list" => json!({"apps": [{"bundle_id": "com.example.vphone", "name": "VPhoneApp"}]}),
                        "apps.launch" => json!({"launched": true, "pid": 4242, "bundle_id": payload["params"]["bundle_id"]}),
                        "device.info" => json!({"model": "vresearch101", "os": "iOS-synthetic"}),
                        _ => json!({"ok": true}),
                    };
                    let resp_body = serde_json::to_vec(&json!({"id": 1, "result": result})).unwrap();
                    let resp_hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp_body.len()
                    );
                    let _ = stream.write_all(resp_hdr.as_bytes());
                    let _ = stream.write_all(&resp_body);
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (stop, handle)
}

fn spawn_mock_xnu_control(path: PathBuf) -> (Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = UnixListener::bind(&path).expect("bind xnu ctl");
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_c.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut writer = stream.try_clone().expect("clone xnu");
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        continue;
                    }
                    let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    let res = match method {
                        "apps.list" => json!({"apps": [{"bundle_id": "org.puredarwin.demo", "name": "PureDarwinDemo"}]}),
                        "apps.launch" => json!({"launched": true, "bundle_id": req["params"]["bundle_id"]}),
                        _ => json!({"ok": true}),
                    };
                    let mut out = serde_json::to_string(&json!({"id": 1, "result": res})).unwrap();
                    out.push('\n');
                    let _ = writer.write_all(out.as_bytes());
                    let _ = writer.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (stop, handle)
}

fn write_executable_script(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod script");
}

#[test]
fn registry_priority_order_for_all_three_platforms() {
    assert_eq!(
        default_priority_order(Some("darwin"), Some("aarch64"), None),
        vec!["remote-mac", "vphone", "xnulinux", "x86sim"]
    );
    assert_eq!(
        default_priority_order(Some("linux"), Some("aarch64"), None),
        vec!["vphone", "xnulinux", "remote-mac", "x86sim"]
    );
    assert_eq!(
        default_priority_order(Some("linux"), Some("x86_64"), None),
        vec!["x86sim", "vphone", "xnulinux", "remote-mac"]
    );
    let pref = vec!["xnulinux".to_string(), "remote-mac".to_string()];
    assert_eq!(
        default_priority_order(Some("linux"), Some("x86_64"), Some(&pref)),
        vec!["xnulinux", "remote-mac", "x86sim", "vphone"]
    );
}

#[test]
fn x86sim_backend_end_to_end() {
    let tmp = make_unique_temp_dir("onix-test-x86sim-").unwrap();
    let ring = tmp.join("simfb.ring");
    let hid = tmp.join("simhid.sock");
    let agent_sim = tmp.join("mock-agent-sim");
    make_sfbr_ring(&ring, 32, 24, 3);
    let (lines, stop, h) = spawn_mock_simhid(hid.clone());

    write_executable_script(
        &agent_sim,
        "#!/bin/sh\n\
         if [ \"$1\" = \"apps\" ] && [ \"$2\" = \"list\" ]; then\n\
           echo '[{\"bundle_id\":\"com.example.simapp\",\"name\":\"SimApp\"}]'\n\
         elif [ \"$1\" = \"apps\" ] && [ \"$2\" = \"launch\" ]; then\n\
           echo '{\"launched\":true}'\n\
         else\n\
           exit 2\n\
         fi\n",
    );

    let opts = BackendOptions {
        ring: Some(ring.to_string_lossy().into_owned()),
        hid_sock: Some(hid.to_string_lossy().into_owned()),
        agent_sim_bin: Some(agent_sim.to_string_lossy().into_owned()),
        ..BackendOptions::default()
    };
    let backend = X86SimBackend::from_options(&opts);
    let probe = backend.probe();
    assert_eq!(probe["ready"], true);

    let png_out = tmp.join("shot.png");
    let shot = backend
        .screenshot(&png_out.to_string_lossy(), None)
        .expect("screenshot");
    assert_eq!(shot["ok"], true);
    assert_eq!(shot["sfbr_seq"], 1);
    verify_png_file(&png_out, 32, 24);

    // Verify SFBR v3 want_ns demand stamp was written
    let ring_bytes = fs::read(&ring).unwrap();
    let want_ns = u64::from_le_bytes(
        ring_bytes[SFBR_OFF_WANT_NS..SFBR_OFF_WANT_NS + 8]
            .try_into()
            .unwrap(),
    );
    assert!(want_ns > 0);

    backend.input_tap(0.5, 0.5, 1).expect("tap");
    backend.input_swipe(0.2, 0.8, 0.2, 0.2, 200, 3).expect("swipe");
    backend.input_text("Hi").expect("text");
    backend.input_key("home", "press").expect("key");
    thread::sleep(Duration::from_millis(30));

    let captured = lines.lock().unwrap().clone();
    assert!(captured.iter().any(|l| l.starts_with("touch down 0.50000 0.50000")));
    assert!(captured.contains(&"button home down".to_string()));
    assert!(captured.contains(&"button home up".to_string()));
    assert!(captured.contains(&"key down 225".to_string()));

    let apps = backend.list_apps(false).expect("list_apps");
    assert_eq!(apps["count"], 1);
    assert_eq!(apps["apps"][0]["bundle_id"], "com.example.simapp");

    let launched = backend
        .launch_app("com.example.simapp", None, None)
        .expect("launch_app");
    assert_eq!(launched["launched"], true);

    stop.store(true, Ordering::Relaxed);
    let _ = h.join();
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn vphone_backend_end_to_end_and_hybrid_handshake() {
    let tmp = make_unique_temp_dir("onix-test-vphone-").unwrap();
    let qmp = tmp.join("qmp.sock");
    let vph = tmp.join("vphoned.sock");
    let vph_hybrid = tmp.join("vphoned-hybrid.sock");

    let (qmp_cmds, qmp_stop, qmp_h) = spawn_mock_qmp(qmp.clone(), 40, 30);
    let (vph_stop, vph_h) = spawn_mock_vphoned(vph.clone(), false);
    let (hyb_stop, hyb_h) = spawn_mock_vphoned(vph_hybrid.clone(), true);

    let opts = BackendOptions {
        qmp: Some(qmp.to_string_lossy().into_owned()),
        vphoned_unix: Some(vph.to_string_lossy().into_owned()),
        ..BackendOptions::default()
    };
    let backend = VphoneBackend::from_options(&opts);
    assert_eq!(backend.probe()["ready"], true);

    let png_out = tmp.join("vp.png");
    let shot = backend
        .screenshot(&png_out.to_string_lossy(), None)
        .expect("screenshot");
    assert_eq!(shot["ok"], true);
    verify_png_file(&png_out, 40, 30);

    backend.input_tap(0.25, 0.75, 1).expect("tap");
    backend.input_swipe(0.1, 0.5, 0.9, 0.5, 200, 2).expect("swipe");
    backend.input_text("Ok!").expect("text");
    backend.input_key("return", "press").expect("key");
    backend.input_key("esc", "down").expect("key down");

    let execs = qmp_cmds.lock().unwrap().clone();
    assert!(execs.contains(&"screendump".to_string()));
    assert!(execs.contains(&"input-send-event".to_string()));
    assert!(execs.contains(&"send-key".to_string()));

    let apps = backend.list_apps(false).expect("list_apps");
    assert_eq!(apps["count"], 1);
    assert_eq!(apps["apps"][0]["bundle_id"], "com.example.vphone");

    let launch = backend
        .launch_app("com.example.vphone", None, None)
        .expect("launch_app");
    assert_eq!(launch["result"]["pid"], 4242);

    let dinfo = backend.device_info();
    assert_eq!(dinfo["device_info"]["model"], "vresearch101");

    // Verify Firecracker UDS hybrid handshake
    let hyb_reply = vphoned_rpc(
        "device.info",
        &json!({}),
        None,
        Some(&vph_hybrid.to_string_lossy()),
        true,
        Duration::from_secs(5),
    )
    .expect("hybrid rpc");
    assert_eq!(hyb_reply["result"]["model"], "vresearch101");

    assert_eq!(norm_to_abs(0.5, 1.0), (16384, 32767));
    assert_eq!(parse_vsock_spec("3:1339").unwrap(), (3, 1339));
    assert_eq!(parse_vsock_spec("5").unwrap(), (5, 1339));

    qmp_stop.store(true, Ordering::Relaxed);
    vph_stop.store(true, Ordering::Relaxed);
    hyb_stop.store(true, Ordering::Relaxed);
    let _ = qmp_h.join();
    let _ = vph_h.join();
    let _ = hyb_h.join();
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn xnulinux_backend_end_to_end() {
    let tmp = make_unique_temp_dir("onix-test-xnu-").unwrap();
    let fb = tmp.join("xnu-fb");
    let input_in = tmp.join("xnu-input.evdev");
    let ctl = tmp.join("xnu-ctl.sock");

    fs::write(&fb, [0x10u8, 0x40, 0xE0, 0xFF].repeat(24 * 16)).unwrap();
    fs::write(
        format!("{}.meta.json", fb.display()),
        "{\"width\":24,\"height\":16}",
    )
    .unwrap();
    let (stop, h) = spawn_mock_xnu_control(ctl.clone());

    let opts = BackendOptions {
        fb_dump: Some(fb.to_string_lossy().into_owned()),
        input_in: Some(input_in.to_string_lossy().into_owned()),
        control_sock: Some(ctl.to_string_lossy().into_owned()),
        ..BackendOptions::default()
    };
    let backend = XnulinuxBackend::from_options(&opts);
    assert_eq!(backend.probe()["ready"], true);

    let png_out = tmp.join("xnu.png");
    let shot = backend
        .screenshot(&png_out.to_string_lossy(), None)
        .expect("screenshot");
    assert_eq!(shot["ok"], true);
    verify_png_file(&png_out, 24, 16);

    backend.input_tap(0.5, 0.5, 1).expect("tap");
    backend.input_swipe(0.1, 0.2, 0.8, 0.9, 150, 2).expect("swipe");
    backend.input_text("Ab!").expect("text");
    backend.input_key("enter", "press").expect("key");

    let ev_bytes = fs::read(&input_in).unwrap();
    assert!(!ev_bytes.is_empty());
    assert_eq!(ev_bytes.len() % 8, 0);

    let apps = backend.list_apps(false).expect("list_apps");
    assert_eq!(apps["count"], 1);
    assert_eq!(apps["apps"][0]["bundle_id"], "org.puredarwin.demo");

    let launched = backend
        .launch_app("org.puredarwin.demo", None, None)
        .expect("launch_app");
    assert_eq!(launched["ok"], true);

    stop.store(true, Ordering::Relaxed);
    let _ = h.join();
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn remote_mac_backend_and_stream_parser() {
    // Test framed stream parser directly
    let meta_bytes = b"{\"event\":\"ready\",\"protocol\":\"onix-ios-window-v1\"}";
    let mut stream = Vec::new();
    stream.extend_from_slice(PROTO_MAGIC);
    stream.extend_from_slice(&PROTO_VERSION.to_le_bytes());
    stream.extend_from_slice(&MSG_META_JSON.to_le_bytes());
    stream.extend_from_slice(&0u32.to_le_bytes());
    stream.extend_from_slice(&0u32.to_le_bytes());
    stream.extend_from_slice(&(meta_bytes.len() as u32).to_le_bytes());
    stream.extend_from_slice(meta_bytes);

    let bgra = [0x22u8, 0x88, 0xEE, 0xFF].repeat(4 * 3);
    stream.extend_from_slice(PROTO_MAGIC);
    stream.extend_from_slice(&PROTO_VERSION.to_le_bytes());
    stream.extend_from_slice(&MSG_FRAME_BGRA.to_le_bytes());
    stream.extend_from_slice(&4u32.to_le_bytes());
    stream.extend_from_slice(&3u32.to_le_bytes());
    stream.extend_from_slice(&(bgra.len() as u32).to_le_bytes());
    stream.extend_from_slice(&bgra);

    let (metas, frame) = parse_onix_stream(&stream).expect("parse stream");
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0]["event"], "ready");
    let (mtype, w, h, payload) = frame.expect("frame");
    assert_eq!((mtype, w, h, payload.len()), (MSG_FRAME_BGRA, 4, 3, 48));

    // Test RemoteMacBackend with mock host-cmd shell script
    let tmp = make_unique_temp_dir("onix-test-rmac-").unwrap();
    let mock_host = tmp.join("mock-host");
    let frame_bin = tmp.join("frame.bin");
    let log_path = tmp.join("events.ndjson");
    fs::write(&frame_bin, &stream).unwrap();

    write_executable_script(
        &mock_host,
        &format!(
            "#!/bin/sh\n\
             case \"$1\" in\n\
               check-permissions)\n\
                 echo '{{\"screen_recording_granted\":true,\"accessibility_granted\":true,\"gui_session_active\":true,\"instructions\":[]}}'\n\
                 ;;\n\
               list-apps)\n\
                 echo '[{{\"bundle_id\":\"com.apple.clock\",\"name\":\"Clock\"}}]'\n\
                 ;;\n\
               launch)\n\
                 echo '{{\"launched\":true}}'\n\
                 ;;\n\
               stream)\n\
                 cat >> '{}'\n\
                 cat '{}'\n\
                 ;;\n\
               *) exit 2 ;;\n\
             esac\n",
            log_path.display(),
            frame_bin.display()
        ),
    );

    let opts = BackendOptions {
        host_cmd: Some(mock_host.to_string_lossy().into_owned()),
        bundle_id: Some("com.apple.clock".to_string()),
        ..BackendOptions::default()
    };
    let backend = RemoteMacBackend::from_options(&opts);
    assert_eq!(backend.probe()["ready"], true);

    let tcc = backend.check_tcc().expect("check_tcc");
    assert_eq!(tcc["tcc"]["screen_recording_granted"], true);

    let apps = backend.list_apps(true).expect("list_apps");
    assert_eq!(apps["count"], 1);
    assert_eq!(apps["apps"][0]["bundle_id"], "com.apple.clock");

    let launch = backend
        .launch_app("com.apple.clock", None, None)
        .expect("launch");
    assert_eq!(launch["launched"], true);

    let png_out = tmp.join("rmac.png");
    let shot = backend
        .screenshot(&png_out.to_string_lossy(), None)
        .expect("screenshot");
    assert_eq!(shot["ok"], true);
    verify_png_file(&png_out, 4, 3);

    backend.input_tap(0.4, 0.6, 1).expect("tap");
    backend.input_text("hi").expect("text");
    backend.input_key("return", "press").expect("key");

    let logged = fs::read_to_string(&log_path).unwrap();
    assert!(logged.contains("\"mouse_down\""));
    assert!(logged.contains("\"text\""));
    assert!(logged.contains("\"key_down\""));
    assert!(logged.contains("\"quit\""));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_ndjson_and_content_length_and_errors() {
    let tmp = make_unique_temp_dir("onix-test-mcp-").unwrap();
    let ring = tmp.join("simfb.ring");
    make_sfbr_ring(&ring, 16, 12, 2);

    let vault_dir = tmp.join("vault");
    init_vault(&vault_dir).unwrap();
    let asset = vault_dir.join("ipsw/test.bin");
    fs::write(&asset, b"test-payload").unwrap();
    let sha = sha256_bytes_hex(b"test-payload");
    let manifest = vault_dir.join("manifests/good.json");
    fs::write(
        &manifest,
        serde_json::to_string(&json!({
            "schema": MANIFEST_SCHEMA,
            "vault_root": vault_dir.to_string_lossy(),
            "assets": [{"kind": "ipsw", "path": "ipsw/test.bin", "sha256": sha}],
            "non_claims": ["unit test fixture"],
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. NDJSON framing
    let ndjson_reqs = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
            "name": "device_screenshot",
            "arguments": {"backend": "x86sim", "ring": ring.to_string_lossy(), "include_base64": true},
        }}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
            "name": "vault_inspect",
            "arguments": {"manifest": manifest.to_string_lossy()},
        }}),
        json!({"jsonrpc": "2.0", "id": 6, "method": "unknown/method"}),
        json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "no_such_tool"}}),
    ];
    let mut input_str = String::new();
    for r in &ndjson_reqs {
        input_str.push_str(&serde_json::to_string(r).unwrap());
        input_str.push('\n');
    }
    input_str.push_str("{broken json\n");

    let mut reader = BufReader::new(Cursor::new(input_str.as_bytes()));
    let mut out = Vec::new();
    assert_eq!(serve_io(&mut reader, &mut out).unwrap(), 0);

    let out_str = String::from_utf8(out).unwrap();
    let resps: Vec<Value> = out_str
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // 8 responses (notification emits none; broken json emits parse error)
    assert_eq!(resps.len(), 8);
    assert_eq!(resps[0]["result"]["serverInfo"]["name"], "onix-darwin-ctl");
    assert_eq!(resps[1]["result"], json!({}));

    let tool_names: Vec<&str> = resps[2]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tool_names,
        vec![
            "devices_list",
            "backend_capabilities",
            "apps_list",
            "apps_launch",
            "device_screenshot",
            "device_input",
            "vault_inspect",
        ]
    );
    assert!(resps[3]["result"]["structuredContent"]["base64"].is_string());
    assert_eq!(resps[4]["result"]["structuredContent"]["ok"], true);
    assert_eq!(resps[4]["result"]["structuredContent"]["checked_hashes"], 1);
    assert_eq!(resps[5]["error"]["code"], -32601);
    assert_eq!(resps[6]["error"]["code"], -32602);
    assert_eq!(resps[7]["error"]["code"], -32700);

    // 2. Content-Length framing
    let frame_cl = |v: Value| -> Vec<u8> {
        let body = serde_json::to_vec(&v).unwrap();
        let mut framed = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        framed.extend_from_slice(&body);
        framed
    };
    let mut cl_in = frame_cl(json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "initialize",
        "params": {"protocolVersion": "2024-11-05"},
    }));
    cl_in.extend_from_slice(&frame_cl(json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": {"name": "backend_capabilities", "arguments": {"backend": "remote-mac"}},
    })));

    let mut cl_reader = BufReader::new(Cursor::new(&cl_in));
    let mut cl_out = Vec::new();
    assert_eq!(serve_io(&mut cl_reader, &mut cl_out).unwrap(), 0);

    let mut parsed_cl = Vec::new();
    let mut pos = 0usize;
    while pos < cl_out.len() {
        let sep = cl_out[pos..]
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("header sep");
        let hdr = std::str::from_utf8(&cl_out[pos..pos + sep]).unwrap();
        let len: usize = hdr.split_once(':').unwrap().1.trim().parse().unwrap();
        let start = pos + sep + 4;
        parsed_cl.push(serde_json::from_slice::<Value>(&cl_out[start..start + len]).unwrap());
        pos = start + len;
    }
    assert_eq!(parsed_cl.len(), 2);
    assert_eq!(parsed_cl[0]["id"], 10);
    assert_eq!(
        parsed_cl[1]["result"]["structuredContent"]["capabilities"]["tcc_check"],
        true
    );

    // Direct handle_rpc_message coverage for notification & framing enum
    let notif = json!({"jsonrpc": "2.0", "method": "notifications/progress"})
        .as_object()
        .unwrap()
        .clone();
    assert!(handle_rpc_message(&notif).is_none());
    assert_ne!(Framing::Ndjson, Framing::ContentLength);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn discovery_selection_and_cli_parsing() {
    let tmp = make_unique_temp_dir("onix-test-sel-").unwrap();
    let fb = tmp.join("xnu-fb");
    fs::write(&fb, vec![0xFFu8; 64]).unwrap();

    let opts = BackendOptions {
        fb_dump: Some(fb.to_string_lossy().into_owned()),
        ..BackendOptions::default()
    };
    let devs = discover_devices(&opts);
    assert_eq!(devs["ok"], true);
    assert!(
        devs["ready_backends"]
            .as_array()
            .unwrap()
            .contains(&json!("xnulinux"))
    );

    let sel = select_backend("xnulinux", &opts, None, true).unwrap();
    assert_eq!(sel["ok"], true);
    assert_eq!(sel["selected"], "xnulinux");

    assert!(build_backend("bogus", &opts).is_err());

    // CLI exit codes for both binaries
    assert_eq!(crate::ctl::cli::run(&["--version".to_string()]), 0);
    assert_eq!(crate::ctl::cli::run(&["--help".to_string()]), 0);
    assert_eq!(crate::ctl::cli::run(&[]), 2);
    assert_eq!(crate::ctl::cli::run(&["bogus".to_string()]), 2);
    assert_eq!(
        crate::ctl::cli::run(&[
            "capabilities".to_string(),
            "--backend".to_string(),
            "remote-mac".to_string(),
            "--json".to_string(),
        ]),
        0
    );

    assert_eq!(crate::vault::cli::run(&["--help".to_string()]), 0);
    assert_eq!(crate::vault::cli::run(&[]), 2);
    assert_eq!(crate::vault::cli::run(&["bogus".to_string()]), 2);
    assert_eq!(
        crate::vault::cli::run(&[
            "init".to_string(),
            "--vault-dir".to_string(),
            "/nix/store/forbidden-vault".to_string(),
            "--json".to_string(),
        ]),
        1
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn macho_32bit_legacy_and_fat64_and_manifest_edge_cases() {
    // 32-bit Mach-O with LC_VERSION_MIN_IPHONEOS + LC_ENCRYPTION_INFO (cryptid=1)
    let mut cmds = Vec::new();
    cmds.extend_from_slice(&LC_VERSION_MIN_IPHONEOS.to_le_bytes());
    cmds.extend_from_slice(&16u32.to_le_bytes());
    cmds.extend_from_slice(&((15u32 << 16) | (2u32 << 8)).to_le_bytes());
    cmds.extend_from_slice(&(16u32 << 16).to_le_bytes());

    cmds.extend_from_slice(&LC_ENCRYPTION_INFO.to_le_bytes());
    cmds.extend_from_slice(&20u32.to_le_bytes());
    cmds.extend_from_slice(&0x1000u32.to_le_bytes());
    cmds.extend_from_slice(&0x2000u32.to_le_bytes());
    cmds.extend_from_slice(&1u32.to_le_bytes());

    let mut mh32 = Vec::new();
    mh32.extend_from_slice(&MH_MAGIC.to_le_bytes());
    mh32.extend_from_slice(&12i32.to_le_bytes()); // CPU_TYPE_ARM
    mh32.extend_from_slice(&0i32.to_le_bytes());
    mh32.extend_from_slice(&2u32.to_le_bytes());
    mh32.extend_from_slice(&2u32.to_le_bytes());
    mh32.extend_from_slice(&(cmds.len() as u32).to_le_bytes());
    mh32.extend_from_slice(&0u32.to_le_bytes());
    mh32.extend_from_slice(&cmds);

    let slices = parse_macho(&mh32).expect("mh32");
    assert_eq!(slices.len(), 1);
    assert_eq!(slices[0]["arch"], "arm");
    assert_eq!(slices[0]["bits"], 32);
    assert_eq!(slices[0]["encrypted"], true);
    assert_eq!(slices[0]["platforms"], json!(["ios"]));
    assert_eq!(slices[0]["build_versions"][0]["minos"], "15.2.0");

    // FAT64 single slice wrapping a 64-bit arm64e binary
    let mut mh64 = Vec::new();
    mh64.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
    mh64.extend_from_slice(&CPU_TYPE_ARM64.to_le_bytes());
    mh64.extend_from_slice(&2i32.to_le_bytes()); // arm64e
    mh64.extend_from_slice(&2u32.to_le_bytes());
    mh64.extend_from_slice(&0u32.to_le_bytes());
    mh64.extend_from_slice(&0u32.to_le_bytes());
    mh64.extend_from_slice(&0u32.to_le_bytes());
    mh64.extend_from_slice(&0u32.to_le_bytes());

    let mut fat64 = Vec::new();
    fat64.extend_from_slice(&FAT_MAGIC_64.to_be_bytes());
    fat64.extend_from_slice(&1u32.to_be_bytes());
    fat64.extend_from_slice(&CPU_TYPE_ARM64.to_be_bytes());
    fat64.extend_from_slice(&2i32.to_be_bytes());
    fat64.extend_from_slice(&40u64.to_be_bytes()); // offset right after 8+32
    fat64.extend_from_slice(&(mh64.len() as u64).to_be_bytes());
    fat64.extend_from_slice(&14u32.to_be_bytes());
    fat64.extend_from_slice(&0u32.to_be_bytes());
    fat64.extend_from_slice(&mh64);

    let fat_slices = parse_macho(&fat64).expect("fat64");
    assert_eq!(fat_slices.len(), 1);
    assert_eq!(fat_slices[0]["arch"], "arm64e");
    assert_eq!(fat_slices[0]["bits"], 64);

    // Manifest fail-closed negative cases: missing file, bad json, secret marker, sha mismatch
    let tmp = make_unique_temp_dir("onix-test-manifest-").unwrap();
    let missing = tmp.join("does-not-exist.json");
    assert!(!verify_manifest(&missing, false).ok);

    let bad_json = tmp.join("bad.json");
    fs::write(&bad_json, "{not-json").unwrap();
    assert!(!verify_manifest(&bad_json, true).ok);

    let asset = tmp.join("a.bin");
    fs::write(&asset, b"actual").unwrap();
    let wrong_sha = sha256_bytes_hex(b"different");
    let mismatch = tmp.join("mismatch.json");
    fs::write(
        &mismatch,
        serde_json::to_string(&json!({
            "schema": MANIFEST_SCHEMA,
            "assets": [{"path": asset.to_string_lossy(), "sha256": wrong_sha}],
            "non_claims": ["test"],
        }))
        .unwrap(),
    )
    .unwrap();
    let vr = verify_manifest(&mismatch, false);
    assert!(!vr.ok);
    assert_eq!(vr.checked_hashes, 1);

    // Also test CPU_TYPE_X86_64 constant usage
    assert_eq!(
        crate::vault::macho::cpu_arch_name(CPU_TYPE_X86_64, 3),
        "x86_64"
    );

    let _ = fs::remove_dir_all(&tmp);
    let _ = File::open("/dev/null");
}

#[test]
fn test_mcp_screenshot_cleanup_format_and_framing_hardening() {
    use crate::ctl::mcp::{Framing, dispatch_tool, handle_rpc_message, read_mcp_message};
    use std::io::Cursor;

    // 1. Framing hardening: >16 MiB Content-Length rejected, truncated body returns EOF,
    //    arbitrary line with ':' does not enter LSP header mode.
    let huge = format!("Content-Length: {}\r\n\r\n", 16 * 1024 * 1024 + 1);
    let mut r_huge = Cursor::new(huge.into_bytes());
    let err = read_mcp_message(&mut r_huge).expect_err("must reject >16 MiB");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

    let trunc = b"Content-Length: 40\r\n\r\n{\"jsonrpc\":\"2.0\"}";
    let mut r_trunc = Cursor::new(&trunc[..]);
    let err2 = read_mcp_message(&mut r_trunc).expect_err("must reject truncated body");
    assert_eq!(err2.kind(), std::io::ErrorKind::UnexpectedEof);

    let colon_line = b"note: not-a-header\n";
    let mut r_colon = Cursor::new(&colon_line[..]);
    let (framing, raw) = read_mcp_message(&mut r_colon)
        .expect("read")
        .expect("some");
    assert_eq!(framing, Framing::Ndjson);
    assert_eq!(raw, b"note: not-a-header");

    // 2. Notification without "id" must suppress response for ANY method.
    let ping_notif = json!({"jsonrpc": "2.0", "method": "ping"});
    assert!(handle_rpc_message(ping_notif.as_object().unwrap()).is_none());
    let list_notif = json!({"jsonrpc": "2.0", "method": "tools/list"});
    assert!(handle_rpc_message(list_notif.as_object().unwrap()).is_none());

    // 3. device_screenshot: validate format & verify inverted cleanup_tmp fix!
    let tmp = make_unique_temp_dir("onix-test-mcp-shot-").unwrap();
    let ring = tmp.join("simfb.ring");
    make_sfbr_ring(&ring, 32, 24, 2);
    let ring_s = ring.to_string_lossy().into_owned();

    // Format traversal must be rejected.
    let mut bad_fmt = serde_json::Map::new();
    bad_fmt.insert("backend".to_string(), json!("x86sim"));
    bad_fmt.insert("ring".to_string(), json!(ring_s));
    bad_fmt.insert("format".to_string(), json!("../pwn"));
    assert!(dispatch_tool("device_screenshot", &bad_fmt).is_err());

    // include_base64=false without out_path MUST keep temp file on disk!
    let mut keep_args = serde_json::Map::new();
    keep_args.insert("backend".to_string(), json!("x86sim"));
    keep_args.insert("ring".to_string(), json!(ring_s));
    keep_args.insert("include_base64".to_string(), json!(false));
    let res_keep = dispatch_tool("device_screenshot", &keep_args).expect("keep shot");
    let kept_path = res_keep["path"].as_str().expect("path");
    assert!(
        Path::new(kept_path).is_file(),
        "temp screenshot must exist when include_base64=false"
    );
    let _ = fs::remove_file(kept_path);

    // include_base64=true without out_path MUST delete temp file after encoding!
    let mut b64_args = serde_json::Map::new();
    b64_args.insert("backend".to_string(), json!("x86sim"));
    b64_args.insert("ring".to_string(), json!(ring_s));
    b64_args.insert("include_base64".to_string(), json!(true));
    let res_b64 = dispatch_tool("device_screenshot", &b64_args).expect("b64 shot");
    assert!(res_b64["base64"].as_str().is_some_and(|s| !s.is_empty()));
    let del_path = res_b64["path"].as_str().expect("path");
    assert!(
        !Path::new(del_path).exists(),
        "temp screenshot must be cleaned up when include_base64=true"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn test_vault_containment_nested_secrets_symlinks_and_empty_fat() {
    use crate::vault::inspect_vault_dir;
    use crate::vault::macho::FAT_MAGIC;

    let tmp = make_unique_temp_dir("onix-test-vault-sec-").unwrap();
    let vault = tmp.join("vault");
    init_vault(&vault).expect("init_vault");
    let valid_sha = sha256_bytes_hex(b"dummy");

    // 1. Absolute asset path rejected when vault_root is set (even in metadata_only).
    let m_abs = vault.join("manifests/abs.json");
    fs::write(
        &m_abs,
        serde_json::to_string(&json!({
            "schema": MANIFEST_SCHEMA,
            "vault_root": vault.to_string_lossy(),
            "assets": [{"path": "/etc/passwd", "sha256": valid_sha}],
            "non_claims": ["test"],
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(!verify_manifest(&m_abs, true).ok);

    // 2. Relative traversal escaping vault_root rejected even in metadata_only.
    let m_esc = vault.join("manifests/esc.json");
    fs::write(
        &m_esc,
        serde_json::to_string(&json!({
            "schema": MANIFEST_SCHEMA,
            "vault_root": vault.to_string_lossy(),
            "assets": [{"path": "../../outside.bin", "sha256": valid_sha}],
            "non_claims": ["test"],
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(!verify_manifest(&m_esc, true).ok);

    // 3. Nested JSON secret marker detected recursively.
    let m_sec = vault.join("manifests/nested-secret.json");
    fs::write(
        &m_sec,
        serde_json::to_string(&json!({
            "schema": MANIFEST_SCHEMA,
            "vault_root": vault.to_string_lossy(),
            "metadata": {"nested": [{"note": "Authorization: Bearer abc123"}]},
            "assets": [{"path": "ipsw/sample.bin", "sha256": valid_sha}],
            "non_claims": ["test"],
        }))
        .unwrap(),
    )
    .unwrap();
    let vr_sec = verify_manifest(&m_sec, true);
    assert!(!vr_sec.ok);
    assert!(
        vr_sec
            .errors
            .iter()
            .any(|e| e.contains("authorization: bearer")),
        "errors: {:?}",
        vr_sec.errors
    );

    // 4. Symlink to /nix/store rejected by init_vault and inspect_vault_dir.
    if Path::new("/nix/store").exists() {
        let link = tmp.join("store-link");
        let _ = std::os::unix::fs::symlink("/nix/store", &link);
        assert!(init_vault(&link).is_err());
        let insp = inspect_vault_dir(Some(&link.to_string_lossy()), None);
        assert_eq!(insp["ok"], json!(false));
    }

    // 5. FAT header with nfat_arch == 0 rejected.
    let mut empty_fat = Vec::new();
    empty_fat.extend_from_slice(&FAT_MAGIC.to_be_bytes());
    empty_fat.extend_from_slice(&0u32.to_be_bytes());
    assert!(parse_macho(&empty_fat).is_err());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn test_remote_mac_host_validation_and_stream_truncation() {
    use crate::ctl::remote_mac::{RemoteMacBackend, parse_onix_stream};

    // Host starting with '-' must be rejected to prevent ssh option injection.
    let bad = RemoteMacBackend::from_options(&BackendOptions {
        host: Some("-oProxyCommand=evil".to_string()),
        ..Default::default()
    });
    assert!(bad.check_tcc().is_err());

    // Trailing truncated header (< 20 bytes) must be reported as an error.
    let mut stream = Vec::new();
    let meta = b"{}";
    stream.extend_from_slice(b"ONIX");
    stream.extend_from_slice(&1u16.to_le_bytes());
    stream.extend_from_slice(&3u16.to_le_bytes());
    stream.extend_from_slice(&0u32.to_le_bytes());
    stream.extend_from_slice(&0u32.to_le_bytes());
    stream.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    stream.extend_from_slice(meta);
    stream.extend_from_slice(b"ONIX123"); // 7 trailing truncated bytes
    assert!(parse_onix_stream(&stream).is_err());
}

#[test]
fn test_vphone_http_chunked_status_and_truncated_cl() {
    use crate::ctl::vphone::vphoned_rpc;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    let tmp = make_unique_temp_dir("onix-test-vphone-http-").unwrap();

    fn drain_http_req(c: &mut std::os::unix::net::UnixStream) {
        let mut buf = Vec::new();
        let mut tmp_b = [0u8; 4096];
        while let Ok(n) = c.read(&mut tmp_b) {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp_b[..n]);
            if let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                let cl: usize = hdr_str
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                if buf.len() >= hdr_end + 4 + cl {
                    break;
                }
            }
        }
    }

    // 1. Chunked 200 OK response succeeds.
    let sock1 = tmp.join("chunked.sock");
    let l1 = UnixListener::bind(&sock1).unwrap();
    let t1 = std::thread::spawn(move || {
        let (mut c, _) = l1.accept().unwrap();
        drain_http_req(&mut c);
        let p1 = b"{\"id\":1,";
        let p2 = b"\"result\":{\"ok\":true}}";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            p1.len(),
            std::str::from_utf8(p1).unwrap(),
            p2.len(),
            std::str::from_utf8(p2).unwrap(),
        );
        let _ = c.write_all(resp.as_bytes());
        let _ = c.shutdown(std::net::Shutdown::Write);
    });
    let r1 = vphoned_rpc(
        "ping",
        &json!({}),
        None,
        Some(&sock1.to_string_lossy()),
        false,
        std::time::Duration::from_secs(2),
    )
    .expect("chunked 200 ok");
    assert_eq!(r1["result"]["ok"], json!(true));
    t1.join().unwrap();

    // 2. Non-200 status with " 200" in reason phrase must be rejected.
    let sock2 = tmp.join("status500.sock");
    let l2 = UnixListener::bind(&sock2).unwrap();
    let t2 = std::thread::spawn(move || {
        let (mut c, _) = l2.accept().unwrap();
        drain_http_req(&mut c);
        let body = b"{\"result\":{}}";
        let resp = format!(
            "HTTP/1.1 500 Error 200\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            std::str::from_utf8(body).unwrap()
        );
        let _ = c.write_all(resp.as_bytes());
        let _ = c.shutdown(std::net::Shutdown::Write);
    });
    assert!(
        vphoned_rpc(
            "ping",
            &json!({}),
            None,
            Some(&sock2.to_string_lossy()),
            false,
            std::time::Duration::from_secs(2),
        )
        .is_err()
    );
    t2.join().unwrap();

    // 3. Truncated Content-Length must be rejected.
    let sock3 = tmp.join("trunc.sock");
    let l3 = UnixListener::bind(&sock3).unwrap();
    let t3 = std::thread::spawn(move || {
        let (mut c, _) = l3.accept().unwrap();
        drain_http_req(&mut c);
        let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{\"id\":1}");
        let _ = c.shutdown(std::net::Shutdown::Write);
    });
    assert!(
        vphoned_rpc(
            "ping",
            &json!({}),
            None,
            Some(&sock3.to_string_lossy()),
            false,
            std::time::Duration::from_secs(2),
        )
        .is_err()
    );
    t3.join().unwrap();

    let _ = fs::remove_dir_all(&tmp);
}
