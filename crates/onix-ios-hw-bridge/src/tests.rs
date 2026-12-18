// SPDX-License-Identifier: Apache-2.0

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Map, json};

use crate::audio::{
    AudioBridgeArgs, AudioControlArgs, TAP_OP_DATA, build_audio_pipewire_props,
    build_pipewire_audio_commands, cmd_audio_bridge, cmd_audio_control, compute_pcm_rms_f32le,
    compute_pcm_rms_s16le, downmix_f32le_to_mono, generate_test_pcm_f32le, generate_test_pcm_s16le,
    parse_wpctl_volume_output, run_audio_loopback_sockets, run_tap_loopback_roundtrip,
    tap_recv_packet_interruptible,
};
use crate::cam_ring_core::{
    CamRingConfig, FourccKind, PatternKind, convert_yuyv_to_bgra, parse_cam_ring_header,
    read_cam_ring_active_payload, render_pattern_frame, run_pattern_mode,
};
use crate::gamepad::{
    ABS_HAT0X, ABS_HAT0Y, ABS_RX, ABS_RY, ABS_RZ, ABS_X, ABS_Y, ABS_Z, EV_ABS, EV_KEY, EV_SYN,
    GamepadTranslator, SYN_REPORT, load_synthetic_events,
};
use crate::mpris::{MprisBridgeServer, normalize_mpris_action};
use crate::probe::{
    build_pipewire_env, discover_cameras, discover_input_devices, has_capability_bit, probe_audio,
};
use crate::util::{
    bind_unix_socket, connect_unix_socket, is_unix_socket, make_temp_dir, recv_exact_interruptible,
    sanitize_id, sanitize_prop_value, shell_quote,
};
use crate::{PIPEWIRE_ENV_SCHEMA, crc32_ieee, fnv1a_64};

#[test]
fn test_hashes_known_vectors() {
    assert_eq!(fnv1a_64(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a_64(b"foobar"), 0x8594_4171_f739_67e8);
    assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
}

#[test]
fn test_util_sanitizers_and_shell_quote() {
    assert_eq!(sanitize_id(" com.apple.Safari! "), "com.apple.Safari_");
    assert_eq!(sanitize_id("   "), "app");
    assert_eq!(
        sanitize_prop_value("Foo\n\"Bar\"\\Baz"),
        "Foo \\\"Bar\\\"\\\\Baz"
    );
    assert_eq!(shell_quote(""), "''");
    assert_eq!(shell_quote("simple_1.2/3"), "simple_1.2/3");
    assert_eq!(shell_quote("a b'c"), "'a b'\"'\"'c'");
}

#[test]
fn test_unix_socket_long_path_and_non_socket_protection() {
    let dir = make_temp_dir("onix-hw-sock-test-").expect("temp dir");
    let deep = dir
        .join("a_very_long_directory_segment_for_unix_path_max_testing_1")
        .join("another_very_long_directory_segment_for_unix_path_max_2");
    fs::create_dir_all(&deep).expect("mkdir");
    let sock_path = deep.join("long.sock");
    assert!(sock_path.to_string_lossy().len() >= 100);

    let listener = bind_unix_socket(&sock_path).expect("bind long sock");
    let t = thread::spawn(move || {
        let (mut conn, _) = listener.accept().expect("accept");
        conn.write_all(b"pong\n").expect("write");
    });

    let cli = connect_unix_socket(&sock_path, Some(Duration::from_secs(2))).expect("connect");
    let mut reader = BufReader::new(cli);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read");
    assert_eq!(line, "pong\n");
    t.join().expect("join");

    // Non-socket regular file must NOT be unlinked
    let reg = dir.join("not-a-sock");
    fs::write(&reg, b"keep").expect("write reg");
    let err = bind_unix_socket(&reg).expect_err("must refuse regular file");
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(reg.exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_probe_devices_and_pipewire_env() {
    let dir = make_temp_dir("onix-hw-probe-test-").expect("temp dir");
    let dev = dir.join("dev");
    let sys = dir.join("sys");
    fs::create_dir_all(dev.join("input")).expect("mkdir");
    fs::write(dev.join("input").join("event0"), b"").expect("ev0");
    fs::write(dev.join("input").join("event2"), b"").expect("ev2");
    fs::write(dev.join("video0"), b"").expect("vid0");

    let ev0_sys = sys.join("class/input/event0/device");
    fs::create_dir_all(ev0_sys.join("capabilities")).expect("mkdir");
    fs::write(ev0_sys.join("name"), "AT Translated Set 2 keyboard\n").expect("write");
    fs::write(ev0_sys.join("capabilities/key"), "120013 0 0 0 0\n").expect("write");

    let ev2_sys = sys.join("class/input/event2/device");
    fs::create_dir_all(ev2_sys.join("capabilities")).expect("mkdir");
    fs::create_dir_all(ev2_sys.join("id")).expect("mkdir");
    fs::write(ev2_sys.join("name"), "Xbox Wireless Controller\n").expect("write");
    fs::write(ev2_sys.join("id/vendor"), "045e\n").expect("write");
    fs::write(ev2_sys.join("id/product"), "0b13\n").expect("write");

    let bits_per_word = std::mem::size_of::<libc::c_ulong>() * 8;
    let word_idx = 304 / bits_per_word;
    let bit_in_word = 304 % bits_per_word;
    let mut words = vec!["0".to_string(); word_idx + 1];
    words[0] = format!("{:x}", 1u128 << bit_in_word);
    let cap_str = words.join(" ");
    assert!(has_capability_bit(Some(&cap_str), 304));
    assert!(!has_capability_bit(Some("120013 0 0 0 0"), 304));
    fs::write(ev2_sys.join("capabilities/key"), format!("{cap_str}\n")).expect("write");

    let vid_sys = sys.join("class/video4linux/video0");
    fs::create_dir_all(&vid_sys).expect("mkdir");
    fs::write(vid_sys.join("name"), "Onix Virtual V4L2 Camera\n").expect("write");

    let devs = discover_input_devices(&dev, &sys);
    assert_eq!(devs.len(), 2);
    assert_eq!(devs[0]["is_gamepad"], json!(false));
    assert_eq!(devs[1]["is_gamepad"], json!(true));
    assert_eq!(devs[1]["vendor"], json!("045e"));

    let cams = discover_cameras(&dev, &sys);
    assert_eq!(cams.len(), 1);
    assert_eq!(cams[0]["name"], json!("Onix Virtual V4L2 Camera"));

    // Audio probe with live sockets
    let rt = dir.join("rt");
    fs::create_dir_all(rt.join("pulse")).expect("mkdir");
    let _pw = bind_unix_socket(&rt.join("pipewire-0")).expect("pw");
    let _pa = bind_unix_socket(&rt.join("pulse/native")).expect("pa");
    let ap = probe_audio(Some(&rt.to_string_lossy()));
    assert_eq!(ap["pipewire_available"], json!(true));
    assert_eq!(ap["pulse_available"], json!(true));
    assert_eq!(ap["backend"], json!("pipewire"));

    let pw_env = build_pipewire_env("com.apple.mobilesafari", "Safari", "production", "iPad");
    assert_eq!(pw_env["ok"], json!(true));
    assert_eq!(pw_env["schema"], json!(PIPEWIRE_ENV_SCHEMA));
    assert_eq!(pw_env["application_name"], json!("Safari (iPad)"));
    assert!(
        pw_env["wireplumber_rule"]
            .as_str()
            .unwrap()
            .contains("stream.rules")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_gamepad_translator_and_synthetic_loaders() {
    let mut tr = GamepadTranslator::new(0.15, 32767, 64).expect("translator");
    let mut emitted = Vec::new();
    let seq = [
        (EV_KEY, 304, 1),
        (EV_KEY, 304, 2), // repeat ignored
        (EV_KEY, 304, 0),
        (EV_ABS, ABS_X, 2000), // deadzone
        (EV_ABS, ABS_Y, -2000),
        (EV_SYN, SYN_REPORT, 0),
        (EV_ABS, ABS_X, 16384),
        (EV_ABS, ABS_Y, -32767),
        (EV_SYN, SYN_REPORT, 0),
        (EV_ABS, ABS_X, 0),
        (EV_ABS, ABS_Y, 0),
        (EV_SYN, SYN_REPORT, 0),
        (EV_ABS, ABS_RX, -16384),
        (EV_ABS, ABS_RY, 32767),
        (EV_SYN, SYN_REPORT, 0),
        (EV_ABS, ABS_HAT0X, -1),
        (EV_ABS, ABS_HAT0X, 1),
        (EV_ABS, ABS_HAT0X, 0),
        (EV_ABS, ABS_HAT0Y, -1),
        (EV_ABS, ABS_HAT0Y, 0),
        (EV_ABS, ABS_Z, 20),  // below threshold
        (EV_ABS, ABS_Z, 200), // l2 down
        (EV_ABS, ABS_Z, 255), // still down
        (EV_ABS, ABS_Z, 0),   // l2 up
        (EV_ABS, ABS_RZ, 255),
        (EV_ABS, ABS_RZ, 0),
    ];
    for (t, c, v) in seq {
        emitted.extend(tr.feed(t, c, v));
    }
    emitted.extend(tr.flush());

    assert_eq!(
        emitted,
        vec![
            "gamepad a down",
            "gamepad a up",
            "gamepad stick left 0.5000 -1.0000",
            "gamepad stick left 0.0000 0.0000",
            "gamepad stick right -0.5000 1.0000",
            "gamepad left down",
            "gamepad left up",
            "gamepad right down",
            "gamepad right up",
            "gamepad up down",
            "gamepad up up",
            "gamepad l2 down",
            "gamepad l2 up",
            "gamepad r2 down",
            "gamepad r2 up",
        ]
    );

    // Test JSONL symbolic + raw 16-byte binary loading
    let dir = make_temp_dir("onix-hw-gp-test-").expect("temp dir");
    let jsonl = dir.join("ev.jsonl");
    fs::write(
        &jsonl,
        "# comment\n{\"type\":\"EV_KEY\",\"code\":\"BTN_SOUTH\",\"value\":1}\n",
    )
    .expect("write");
    let evs = load_synthetic_events(&jsonl).expect("load jsonl");
    assert_eq!(evs.len(), 1);
    assert_eq!((evs[0].ev_type, evs[0].code, evs[0].value), (1, 304, 1));

    let bin = dir.join("ev.bin");
    let mut raw = Vec::new();
    raw.extend_from_slice(&100i32.to_le_bytes());
    raw.extend_from_slice(&200i32.to_le_bytes());
    raw.extend_from_slice(&1u16.to_le_bytes());
    raw.extend_from_slice(&304u16.to_le_bytes());
    raw.extend_from_slice(&1i32.to_le_bytes());
    fs::write(&bin, &raw).expect("write bin");
    let bevs = load_synthetic_events(&bin).expect("load bin");
    assert_eq!(bevs.len(), 1);
    assert_eq!((bevs[0].ev_type, bevs[0].code, bevs[0].value), (1, 304, 1));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_mpris_server_actions() {
    assert_eq!(normalize_mpris_action("play-pause"), Some("PlayPause"));
    assert_eq!(normalize_mpris_action("Volume_Up"), Some("VolumeUp"));
    assert_eq!(normalize_mpris_action("bogus"), None);

    let dir = make_temp_dir("onix-hw-mpris-test-").expect("temp dir");
    let hid_sock = dir.join("simhid.sock");
    let ctl_sock = dir.join("mpris.sock");

    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_bg = Arc::clone(&captured);
    let listener = bind_unix_socket(&hid_sock).expect("bind hid");
    let bg = thread::spawn(move || {
        if let Ok((conn, _)) = listener.accept() {
            let reader = BufReader::new(conn);
            for line in reader.lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    cap_bg.lock().unwrap().push(line);
                }
            }
        }
    });

    let srv = MprisBridgeServer::new(
        &hid_sock,
        &ctl_sock,
        "Safari".to_string(),
        "org.mpris.MediaPlayer2.test".to_string(),
        false,
    );

    let mut req = Map::new();
    req.insert("action".to_string(), json!("PlayPause"));
    let (resp, stop) = srv.handle_request(&req);
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["playback_status"], json!("Playing"));
    assert!(!stop);

    let mut req_v = Map::new();
    req_v.insert("action".to_string(), json!("VolumeUp"));
    let (resp_v, _) = srv.handle_request(&req_v);
    assert_eq!(resp_v["ok"], json!(true));

    let mut req_s = Map::new();
    req_s.insert("action".to_string(), json!("Shutdown"));
    let (resp_s, stop_s) = srv.handle_request(&req_s);
    assert_eq!(resp_s["shutting_down"], json!(true));
    assert!(stop_s);

    drop(srv);
    bg.join().expect("join");
    let got = captured.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![
            "key down 205 12",
            "key up 205 12",
            "button volup down",
            "button volup up",
        ]
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_cam_ring_pattern_and_yuyv_conversion() {
    let dir = make_temp_dir("onix-hw-cam-test-").expect("temp dir");
    let ring = dir.join("cb.ring");
    let cfg = CamRingConfig {
        device: None,
        pattern: Some(PatternKind::Colorbars),
        ring_path: ring.to_string_lossy().into_owned(),
        summary_path: None,
        width: 64,
        height: 48,
        fps: 0,
        slots: 3,
        max_frames: 4,
        fourcc: FourccKind::Bgra,
        emit_json: false,
    };
    let outcome = run_pattern_mode(&cfg).expect("pattern mode");
    assert_eq!(outcome.frames_written, 4);
    assert_eq!(outcome.last_seq, 4);
    assert_eq!(outcome.last_slot, 0);

    let hdr = parse_cam_ring_header(&ring);
    assert_eq!(hdr["valid"], json!(true));
    assert_eq!(hdr["magic"], json!("ONIXCAM1"));
    assert_eq!(hdr["seq"], json!(4));
    assert_eq!(hdr["producer_running"], json!(false));

    let payload = read_cam_ring_active_payload(&ring, &hdr).expect("payload");
    assert_eq!(payload.len(), 64 * 48 * 4);
    assert_eq!(fnv1a_64(&payload), outcome.last_checksum);

    // YUYV odd width must be rejected
    let odd_cfg = CamRingConfig {
        width: 63,
        fourcc: FourccKind::Yuyv,
        ring_path: dir.join("odd.ring").to_string_lossy().into_owned(),
        ..cfg
    };
    assert!(run_pattern_mode(&odd_cfg).is_err());

    // YUYV -> BGRA conversion sanity
    let yuyv = [235u8, 128, 16, 128];
    let mut bgra = [0u8; 8];
    convert_yuyv_to_bgra(&yuyv, 4, &mut bgra, 2, 1, 8);
    assert_eq!(bgra[3], 0xFF);
    assert_eq!(bgra[7], 0xFF);
    assert!(bgra[0] > 240 && bgra[1] > 240 && bgra[2] > 240);
    assert!(bgra[4] < 10 && bgra[5] < 10 && bgra[6] < 10);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_audio_loopback_tap_and_control() {
    let props = build_audio_pipewire_props("Swiftfin", None, "Multimedia");
    assert_eq!(props.application_name, "Onix iOS (Swiftfin)");
    let plan = build_pipewire_audio_commands(48_000, 2, "s16le", &props, Some("pw-cat"));
    assert_eq!(plan.tool, "pw-cat");
    assert!(plan.playback_cmd.iter().any(|a| a.contains("Onix iOS (Swiftfin)")));

    let s16 = generate_test_pcm_s16le(0, 480, 2, 48_000);
    let (rms, dbfs) = compute_pcm_rms_s16le(&s16);
    assert!(rms > 0.1 && dbfs > -20.0);

    let f32_pcm = generate_test_pcm_f32le(0, 480, 2, 48_000);
    let (frms, _) = compute_pcm_rms_f32le(&f32_pcm);
    assert!(frms > 0.1);
    let mono = downmix_f32le_to_mono(&f32_pcm, 2);
    assert_eq!(mono.len(), f32_pcm.len() / 2);

    let dir = make_temp_dir("onix-hw-audio-test-").expect("temp dir");
    let lb = run_audio_loopback_sockets(
        &dir.join("pb.sock"),
        &dir.join("cap.sock"),
        48_000,
        2,
        480,
        4,
    )
    .expect("audio loopback");
    assert_eq!(lb["byte_exact"], json!(true));
    assert_eq!(lb["crc32_match"], json!(true));

    let tap = run_tap_loopback_roundtrip(&dir.join("tap.sock"), 48_000, 2, 240, 4)
        .expect("tap loopback");
    assert_eq!(tap["round_trip_ok"], json!(true));
    assert_eq!(tap["mic_byte_exact"], json!(true));
    assert_eq!(tap["got_mic_off"], json!(true));

    let parsed = parse_wpctl_volume_output("Volume: 0.75 [MUTED]\n");
    assert_eq!(parsed["parsed"], json!(true));
    assert_eq!(parsed["volume_pct"], json!(75));
    assert_eq!(parsed["muted"], json!(true));

    assert_eq!(
        cmd_audio_control(&AudioControlArgs {
            target: "@DEFAULT_AUDIO_SINK@".to_string(),
            volume: Some(200),
            mute: false,
            unmute: false,
            toggle_mute: false,
            status: false,
            dry_run: true,
            emit_json: false,
        }),
        2
    );
    assert_eq!(
        cmd_audio_control(&AudioControlArgs {
            target: "@DEFAULT_AUDIO_SINK@".to_string(),
            volume: None,
            mute: true,
            unmute: true,
            toggle_mute: false,
            status: false,
            dry_run: true,
            emit_json: false,
        }),
        2
    );
    assert_eq!(
        cmd_audio_control(&AudioControlArgs {
            target: "@DEFAULT_AUDIO_SINK@".to_string(),
            volume: Some(85),
            mute: false,
            unmute: false,
            toggle_mute: false,
            status: false,
            dry_run: true,
            emit_json: false,
        }),
        0
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_cli_basic_dispatch() {
    let v_args = vec!["onix-ios-hw-bridge".to_string(), "--version".to_string()];
    assert_eq!(crate::cli::run(&v_args), 0);

    let bad_args = vec!["onix-ios-hw-bridge".to_string(), "no-such-cmd".to_string()];
    assert_eq!(crate::cli::run(&bad_args), 2);
}

#[test]
fn test_audio_auto_fallback_preserves_existing_tap_socket() {
    let dir = make_temp_dir("onix-hw-live-tap-").expect("temp dir");
    let empty_rt = dir.join("rt");
    fs::create_dir_all(&empty_rt).expect("mkdir rt");
    let tap_sock = dir.join("simaudio-tap.sock");
    let _listener = bind_unix_socket(&tap_sock).expect("bind live tap sock");
    assert!(is_unix_socket(&tap_sock));

    let args = AudioBridgeArgs {
        app: "Test".to_string(),
        bundle_id: None,
        media_role: "Multimedia".to_string(),
        rate: 48_000,
        channels: 2,
        format: "s16le".to_string(),
        frame_samples: 480,
        backend: "auto".to_string(),
        loopback_test: false,
        test_frames: 2,
        runtime_dir: Some(empty_rt.to_string_lossy().into_owned()),
        playback_sock: None,
        capture_sock: None,
        tap_sock: Some(tap_sock.to_string_lossy().into_owned()),
        serve_tap: false,
        once: false,
        mic_frames: 0,
        state_file: None,
        dry_run: false,
        emit_json: false,
    };
    let rc = cmd_audio_bridge(&args).expect("auto fallback should not fail");
    assert_eq!(rc, 0);
    // Live socket must still exist and accept connections!
    assert!(is_unix_socket(&tap_sock));
    let _ = fs::remove_dir_all(&dir);
}

struct ChunkedTimeoutReader {
    steps: std::collections::VecDeque<io::Result<Vec<u8>>>,
}

impl Read for ChunkedTimeoutReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(next) = self.steps.pop_front() else {
            return Ok(0);
        };
        let data = next?;
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        if n < data.len() {
            self.steps.push_front(Ok(data[n..].to_vec()));
        }
        Ok(n)
    }
}

#[test]
fn test_recv_exact_and_tap_interruptible_preserve_partial_bytes() {
    let stop = AtomicBool::new(false);

    // Timeout at byte 0 returns TimedOut without discarding anything.
    let mut r0 = ChunkedTimeoutReader {
        steps: std::collections::VecDeque::from([
            Err(io::Error::new(io::ErrorKind::WouldBlock, "idle")),
            Ok(b"abcd".to_vec()),
        ]),
    };
    let err = recv_exact_interruptible(&mut r0, 4, &stop).expect_err("byte-0 timeout");
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert_eq!(
        recv_exact_interruptible(&mut r0, 4, &stop).expect("ok"),
        Some(b"abcd".to_vec())
    );

    // Mid-header and mid-payload timeouts must preserve partial bytes cleanly.
    let mut pkt = Vec::new();
    pkt.push(TAP_OP_DATA);
    pkt.extend_from_slice(&7u32.to_le_bytes());
    pkt.extend_from_slice(&6u32.to_le_bytes());
    pkt.extend_from_slice(b"hello!");

    let mut r1 = ChunkedTimeoutReader {
        steps: std::collections::VecDeque::from([
            Ok(pkt[0..3].to_vec()),
            Err(io::Error::new(io::ErrorKind::TimedOut, "mid-hdr")),
            Ok(pkt[3..9].to_vec()),
            Err(io::Error::new(io::ErrorKind::WouldBlock, "payload-0")),
            Ok(pkt[9..12].to_vec()),
            Err(io::Error::new(io::ErrorKind::TimedOut, "mid-payload")),
            Ok(pkt[12..15].to_vec()),
        ]),
    };
    let (op, sid, payload) = tap_recv_packet_interruptible(&mut r1, &stop)
        .expect("no desync")
        .expect("some packet");
    assert_eq!(op, TAP_OP_DATA);
    assert_eq!(sid, 7);
    assert_eq!(payload, b"hello!");
}

#[test]
fn test_cam_ring_bounds_and_overflow_guards() {
    // convert_yuyv_to_bgra must not panic on short src or undersized bytesperline.
    let mut dst = [0u8; 16];
    convert_yuyv_to_bgra(&[1, 2], 2, &mut dst, 4, 1, 16);
    convert_yuyv_to_bgra(&[1, 2, 3, 4], 8, &mut dst, 4, 2, 16);

    // read_cam_ring_active_payload rejects > 64 MiB and arithmetic overflow.
    let dir = make_temp_dir("onix-hw-cam-cap-").expect("temp dir");
    let dummy = dir.join("dummy.ring");
    fs::write(&dummy, b"x").expect("write");

    let huge_hdr = json!({
        "header_size": 64u64,
        "active_slot": 0u64,
        "frame_bytes": 65u64 * 1024 * 1024,
    });
    assert!(read_cam_ring_active_payload(&dummy, &huge_hdr).is_err());

    let overflow_hdr = json!({
        "header_size": u64::MAX - 10,
        "active_slot": 1u64,
        "frame_bytes": 1024u64,
    });
    assert!(read_cam_ring_active_payload(&dummy, &overflow_hdr).is_err());

    // render_pattern_frame works cleanly on gradient + colorbars.
    let mut buf = vec![0u8; 8 * 4 * 4];
    render_pattern_frame(&mut buf, 8, 4, 32, FourccKind::Bgra, PatternKind::Gradient, 123);
    assert!(buf.iter().any(|&b| b != 0));
    let _ = fs::remove_dir_all(&dir);
}
