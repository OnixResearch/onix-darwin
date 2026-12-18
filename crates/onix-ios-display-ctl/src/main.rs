// SPDX-License-Identifier: Apache-2.0

//! `onix-ios-display-ctl` -- Host-side Dynamic Display, Responsive Reflow &
//! Multi-Display Control Plane (`onix-simfb-ctrl-v1`) for OnixOS iPadOS/iOS
//! Simulator Windows.

mod cli;
mod ipc;
mod server;
mod sfbr;
mod simfb_builder;
mod types;

use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let code = match cli::parse_args(&args) {
        Ok(cmd) => cli::run_command(cmd),
        Err(msg) => {
            eprintln!("{msg}");
            2
        }
    };
    ExitCode::from((code & 0xFF) as u8)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use serde_json::{Value, json};

    use crate::cli::{CliCommand, ClientAction, parse_args};
    use crate::ipc::send_unix_ndjson;
    use crate::server::{DaemonConfig, DisplayControlDaemon};
    use crate::sfbr::AtomicSyntheticSfbrRing;
    use crate::simfb_builder::{
        CPU_TYPE_ARM64, MH_DYLIB, MH_MAGIC_64, SIMFB_INSTALL_NAME, SIMFB_TARGET_TRIPLE,
        build_simfb_compile_argv, build_simfb_link_argv, discover_x86sim_simfb_paths,
        parse_version_sort_key, sha256_file, validate_macho_arm64_dylib,
    };
    use crate::types::{
        MAX_DISPLAYS, PROTOCOL_VERSION, REFLOW_MAX_DIM, REFLOW_MIN_DIM, align_even_clamped,
        compute_reflow_geometry, derive_ring_path, orientation_for_dims, parse_logical_size,
        preset_entries_json, uikit_backing_scale, validate_dim_f64, validate_display_id_i64,
        validate_scale_f64,
    };

    fn unique_test_dir(tag: &str) -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "onix-display-ctl-test-{}-{}-{id}",
            tag,
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    #[test]
    fn orientation_and_ring_path_derivation() {
        assert_eq!(orientation_for_dims(1200, 800), Some("landscapeLeft"));
        assert_eq!(orientation_for_dims(800, 1200), Some("portrait"));
        assert_eq!(orientation_for_dims(1000, 1000), None);

        assert_eq!(derive_ring_path("/dev/shm/simfb.ring", 0), "/dev/shm/simfb.ring");
        assert_eq!(derive_ring_path("/dev/shm/simfb.ring", 1), "/dev/shm/simfb-1.ring");
        assert_eq!(derive_ring_path("/dev/shm/simfb", 2), "/dev/shm/simfb-2");
        assert_eq!(derive_ring_path(".ring", 3), ".ring-3");
    }

    #[test]
    fn validation_bounds_and_logical_size_parsing() {
        assert_eq!(validate_dim_f64(16.0, "width").unwrap(), 16);
        assert_eq!(validate_dim_f64(16384.0, "width").unwrap(), 16384);
        assert!(validate_dim_f64(15.0, "width").is_err());
        assert!(validate_dim_f64(16385.0, "width").is_err());
        assert!(validate_dim_f64(f64::NAN, "width").is_err());

        assert_eq!(validate_scale_f64(0.5).unwrap(), 0.5);
        assert_eq!(validate_scale_f64(4.0).unwrap(), 4.0);
        assert!(validate_scale_f64(0.4).is_err());
        assert!(validate_scale_f64(4.1).is_err());

        assert_eq!(validate_display_id_i64(0, true).unwrap(), 0);
        assert!(validate_display_id_i64(0, false).is_err());
        assert_eq!(validate_display_id_i64(7, false).unwrap(), 7);
        assert!(validate_display_id_i64(8, true).is_err());
        assert!(validate_display_id_i64(-1, true).is_err());

        assert_eq!(parse_logical_size("960x1040").unwrap(), (960.0, 1040.0));
        assert_eq!(parse_logical_size(" 430.5 X 932.25 ").unwrap(), (430.5, 932.25));
        assert!(parse_logical_size("0x100").is_err());
        assert!(parse_logical_size("bad").is_err());
    }

    #[test]
    fn reflow_geometry_matches_python_bankers_rounding_and_breakpoints() {
        // 431x933@1.25 -> 538.75 -> 539 -> 540, 1166.25 -> 1166
        let g1 = compute_reflow_geometry(431.0, 933.0, 1.25).unwrap();
        assert_eq!(g1.physical_width, 540);
        assert_eq!(g1.physical_height, 1166);
        assert_eq!(g1.uikit_scale, 1);
        assert_eq!(g1.horizontal_size_class, "compact");
        assert_eq!(g1.vertical_size_class, "regular");
        assert_eq!(g1.uikit_idiom, "compact-phone");
        assert!(!g1.clamped);

        // 674x900@1.5 -> 1011 -> 1012, 1350 -> 1350 (compact)
        let g2a = compute_reflow_geometry(674.0, 900.0, 1.5).unwrap();
        assert_eq!(g2a.physical_width, 1012);
        assert_eq!(g2a.physical_height, 1350);
        assert_eq!(g2a.uikit_scale, 2);
        assert_eq!(g2a.horizontal_size_class, "compact");

        // 675x901@1.5 -> 1012.5 rounds ties-to-even -> 1012, 1351.5 -> 1352 (regular!)
        let g2b = compute_reflow_geometry(675.0, 901.0, 1.5).unwrap();
        assert_eq!(g2b.physical_width, 1012);
        assert_eq!(g2b.physical_height, 1352);
        assert_eq!(g2b.uikit_scale, 2);
        assert_eq!(g2b.horizontal_size_class, "regular");
        assert_eq!(g2b.uikit_idiom, "ipad-regular");

        // Clamping at lower and upper bounds
        let g_lo = compute_reflow_geometry(100.0, 120.0, 1.0).unwrap();
        assert_eq!(g_lo.physical_width, REFLOW_MIN_DIM);
        assert_eq!(g_lo.physical_height, REFLOW_MIN_DIM);
        assert!(g_lo.clamped);

        let g_hi = compute_reflow_geometry(5000.0, 5000.0, 2.0).unwrap();
        assert_eq!(g_hi.physical_width, REFLOW_MAX_DIM);
        assert_eq!(g_hi.physical_height, REFLOW_MAX_DIM);
        assert!(g_hi.clamped);

        assert_eq!(uikit_backing_scale(1.25).unwrap(), 1);
        assert_eq!(uikit_backing_scale(1.5).unwrap(), 2);
        assert_eq!(uikit_backing_scale(2.5).unwrap(), 3);
        assert_eq!(align_even_clamped(7679.0, 320, 7680).unwrap(), 7680);

        // Verify all 5 presets
        let presets = preset_entries_json();
        assert_eq!(presets.len(), 5);
        assert_eq!(presets[0]["name"], "compact-tile");
        assert_eq!(presets[0]["physical_width"], 1290);
        assert_eq!(presets[0]["physical_height"], 2796);
        assert_eq!(presets[1]["name"], "half-split");
        assert_eq!(presets[1]["physical_width"], 1920);
        assert_eq!(presets[1]["physical_height"], 2080);
        assert_eq!(presets[3]["name"], "ultrawide-stage");
        assert_eq!(presets[3]["uikit_idiom"], "stage-manager");
        assert_eq!(presets[4]["name"], "4k-external");
        assert_eq!(presets[4]["physical_width"], 7680);
        assert_eq!(presets[4]["physical_height"], 4320);
    }

    #[test]
    fn daemon_display_state_transitions_and_errors() {
        let dir = unique_test_dir("state");
        let daemon = DisplayControlDaemon::new(DaemonConfig {
            ctrl_sock: dir.join("ctrl.sock").to_string_lossy().into_owned(),
            width: 400,
            height: 600,
            scale: 2.0,
            simfb_backend_sock: None,
            hid_sock: None,
            auto_orientation: None,
            scene_ctrl_sock: None,
            scene_id: None,
            ring_path: None,
            synthetic_sfbr: None,
            fps: 30.0,
            ready_file: None,
        })
        .expect("daemon init");

        // Invalid request / missing cmd / unsupported cmd
        let (r_bad, stop) = daemon.handle_request(&json!("not-an-object"));
        assert_eq!(r_bad["ok"], false);
        assert!(!stop);
        let (r_unk, _) = daemon.handle_request(&json!({"cmd": "bogus"}));
        assert_eq!(r_unk["ok"], false);
        assert_eq!(r_unk["protocol"], PROTOCOL_VERSION);

        // Resize primary display 0
        let (r_res, _) = daemon.handle_request(&json!({
            "cmd": "display-resize",
            "display_id": 0,
            "width": 800,
            "height": 500,
            "scale": 2.0
        }));
        assert_eq!(r_res["ok"], true);
        assert_eq!(r_res["display"]["width"], 800);
        assert_eq!(r_res["display"]["height"], 500);
        assert_eq!(r_res["display"]["generation"], 2);
        assert_eq!(r_res["display"]["orientation"], "landscapeLeft");

        // Add external displays up to MAX_DISPLAYS
        for expected_id in 1..MAX_DISPLAYS {
            let (r_add, _) = daemon.handle_request(&json!({
                "cmd": "display-add",
                "width": 640,
                "height": 480
            }));
            assert_eq!(r_add["ok"], true);
            assert_eq!(r_add["display"]["display_id"], expected_id);
            assert_eq!(r_add["display"]["type"], 1);
        }
        // 9th display must fail
        let (r_over, _) = daemon.handle_request(&json!({
            "cmd": "display-add",
            "width": 640,
            "height": 480
        }));
        assert_eq!(r_over["ok"], false);

        // Removing primary display 0 must fail
        let (r_rem0, _) = daemon.handle_request(&json!({
            "cmd": "display-remove",
            "display_id": 0
        }));
        assert_eq!(r_rem0["ok"], false);

        // Remove display 1 succeeds
        let (r_rem1, _) = daemon.handle_request(&json!({
            "cmd": "display-remove",
            "display_id": 1
        }));
        assert_eq!(r_rem1["ok"], true);
        assert_eq!(r_rem1["display_id"], 1);

        // Preset on display 2
        let (r_pre, _) = daemon.handle_request(&json!({
            "cmd": "display-preset",
            "preset": "half-split",
            "display_id": 2
        }));
        assert_eq!(r_pre["ok"], true);
        assert_eq!(r_pre["preset"], "half-split");
        assert_eq!(r_pre["display"]["width"], 1920);
        assert_eq!(r_pre["display"]["height"], 2080);

        // Shutdown signals stop=true
        let (r_shut, stop) = daemon.handle_request(&json!({"cmd": "shutdown"}));
        assert_eq!(r_shut["ok"], true);
        assert!(stop);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn synthetic_sfbr_atomic_resize_and_core_reader_interop() {
        let dir = unique_test_dir("sfbr");
        let ring_path = dir.join("simfb.ring");
        let ring = AtomicSyntheticSfbrRing::new(&ring_path, 320, 480, 0).expect("create ring");
        let meta0 = fs::metadata(&ring_path).expect("stat 0");
        let s0 = ring.stat_info();
        assert_eq!(s0["width"], 320);
        assert_eq!(s0["height"], 480);
        assert_eq!(s0["seq"], 1);

        // Read with onix-darwin-core SfbrReader
        let mut reader = onix_darwin_core::sfbr::SfbrReader::new(&ring_path);
        let opts = onix_darwin_core::sfbr::SfbrCropOpts::default();
        let mut bgra = Vec::new();
        let (seq, geom) = reader
            .read_latest(&opts, 0, true, &mut bgra)
            .expect("read initial frame");
        assert_eq!((geom.src_w, geom.src_h), (320, 480));
        assert_eq!(seq, 1);

        // Atomic resize to 640x400 -> new inode and strictly monotonic seq
        let (ino1, _sz1) = ring.resize(640, 400).expect("resize ring");
        assert_ne!(ino1, meta0.ino());
        let (seq2, geom2) = reader
            .read_latest(&opts, seq, true, &mut bgra)
            .expect("read resized frame");
        assert_eq!((geom2.src_w, geom2.src_h), (640, 400));
        assert_eq!(seq2, 2);

        ring.close(true);
        assert!(!ring_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_serve_ipc_hid_and_proxy_roundtrip() {
        let dir = unique_test_dir("live");
        let ctrl_sock = dir.join("ctrl.sock");
        let ring_path = dir.join("live.ring");
        let hid_sock = dir.join("hid.sock");
        let ready_file = dir.join("ready.json");

        // Start mock simhid listener
        let hid_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let hid_listener = UnixListener::bind(&hid_sock).expect("bind hid");
        let hid_lines_clone = Arc::clone(&hid_lines);
        let hid_thread = thread::spawn(move || {
            if let Ok((stream, _)) = hid_listener.accept() {
                let reader = BufReader::new(stream);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim().to_string();
                    if !trimmed.is_empty() {
                        hid_lines_clone.lock().unwrap().push(trimmed);
                    }
                }
            }
        });

        let daemon = Arc::new(
            DisplayControlDaemon::new(DaemonConfig {
                ctrl_sock: ctrl_sock.to_string_lossy().into_owned(),
                width: 400,
                height: 600,
                scale: 2.0,
                simfb_backend_sock: None,
                hid_sock: Some(hid_sock.to_string_lossy().into_owned()),
                auto_orientation: None,
                scene_ctrl_sock: None,
                scene_id: None,
                ring_path: None,
                synthetic_sfbr: Some(ring_path.to_string_lossy().into_owned()),
                fps: 30.0,
                ready_file: Some(ready_file.to_string_lossy().into_owned()),
            })
            .expect("daemon"),
        );

        let d_run = Arc::clone(&daemon);
        let srv_thread = thread::spawn(move || d_run.serve_forever().expect("serve"));

        for _ in 0..100 {
            if ready_file.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(ready_file.exists());

        let ctrl_str = ctrl_sock.to_string_lossy().into_owned();
        let r1 = send_unix_ndjson(
            &ctrl_str,
            &json!({"cmd": "display-resize", "display_id": 0, "width": 800, "height": 500}),
            2.0,
            true,
        )
        .expect("resize")
        .unwrap();
        assert_eq!(r1["ok"], true);
        assert_eq!(r1["fallback"]["hid_orientation"], "landscapeLeft");
        assert_eq!(r1["fallback"]["synthetic_sfbr_resized"], true);

        let shut = send_unix_ndjson(&ctrl_str, &json!({"cmd": "shutdown"}), 2.0, true)
            .expect("shutdown")
            .unwrap();
        assert_eq!(shut["ok"], true);

        assert_eq!(srv_thread.join().unwrap(), 0);
        let _ = hid_thread.join();
        assert_eq!(hid_lines.lock().unwrap().as_slice(), ["orientation landscapeLeft"]);

        // Test proxy mode against mock backend socket
        let ctrl_p = dir.join("ctrl-proxy.sock");
        let backend_p = dir.join("backend.sock");
        let ready_p = dir.join("ready-proxy.json");
        let backend_listener = UnixListener::bind(&backend_p).expect("bind backend");
        let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let received_clone = Arc::clone(&received);
        let backend_thread = thread::spawn(move || {
            if let Ok((mut stream, _)) = backend_listener.accept() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                if reader.read_line(&mut line).is_ok()
                    && let Ok(v) = serde_json::from_str::<Value>(&line)
                {
                    received_clone.lock().unwrap().push(v);
                    let reply = json!({
                        "ok": true,
                        "protocol": PROTOCOL_VERSION,
                        "cmd": "display-resize",
                        "display": { "ring_path": "/dev/shm/proxied.ring" }
                    });
                    let _ = writeln!(stream, "{reply}");
                }
            }
        });

        let daemon_p = Arc::new(
            DisplayControlDaemon::new(DaemonConfig {
                ctrl_sock: ctrl_p.to_string_lossy().into_owned(),
                width: 400,
                height: 600,
                scale: 2.0,
                simfb_backend_sock: Some(backend_p.to_string_lossy().into_owned()),
                hid_sock: None,
                auto_orientation: None,
                scene_ctrl_sock: None,
                scene_id: None,
                ring_path: None,
                synthetic_sfbr: None,
                fps: 30.0,
                ready_file: Some(ready_p.to_string_lossy().into_owned()),
            })
            .expect("proxy daemon"),
        );
        let dp_run = Arc::clone(&daemon_p);
        let srv_p = thread::spawn(move || dp_run.serve_forever().expect("serve proxy"));
        for _ in 0..100 {
            if ready_p.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        let rp = send_unix_ndjson(
            &ctrl_p.to_string_lossy(),
            &json!({"cmd": "display-resize", "width": 1280, "height": 800}),
            2.0,
            true,
        )
        .expect("proxy resize")
        .unwrap();
        assert_eq!(rp["ok"], true);
        assert_eq!(rp["mode"], "proxy");
        assert_eq!(rp["display"]["ring_path"], "/dev/shm/proxied.ring");
        let _ = send_unix_ndjson(&ctrl_p.to_string_lossy(), &json!({"cmd": "shutdown"}), 2.0, true);
        assert_eq!(srv_p.join().unwrap(), 0);
        let _ = backend_thread.join();
        assert_eq!(received.lock().unwrap().len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_simfb_helpers_and_discovery() {
        // Valid Mach-O 64-bit arm64 dylib header
        let mut hdr = Vec::new();
        hdr.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
        hdr.extend_from_slice(&CPU_TYPE_ARM64.to_le_bytes());
        hdr.extend_from_slice(&0_u32.to_le_bytes());
        hdr.extend_from_slice(&MH_DYLIB.to_le_bytes());
        hdr.extend_from_slice(&[0u8; 16]);
        assert_eq!(
            validate_macho_arm64_dylib(&hdr).unwrap(),
            "Mach-O 64-bit arm64 MH_DYLIB"
        );

        // ELF rejected, short header rejected
        assert!(validate_macho_arm64_dylib(&[0x7F, b'E', b'L', b'F', 0, 0, 0, 0]).is_err());
        let mut elf = vec![0u8; 32];
        elf[..4].copy_from_slice(b"\x7fELF");
        assert!(validate_macho_arm64_dylib(&elf).is_err());

        // Version sorting
        assert!(parse_version_sort_key("0.9.0") < parse_version_sort_key("0.10.0"));
        assert!(parse_version_sort_key("0.10.0") < parse_version_sort_key("1.0.0"));

        // Deterministic argv builders
        let c_argv = build_simfb_compile_argv("clang", "/inc", "simfb.c", "simfb.o", 1206, 2622);
        assert_eq!(c_argv[0], "clang");
        assert_eq!(c_argv[1], format!("--target={SIMFB_TARGET_TRIPLE}"));
        assert!(c_argv.contains(&"-DWIDTH0=1206".to_string()));
        assert!(c_argv.contains(&"-DHEIGHT0=2622".to_string()));

        let l_argv = build_simfb_link_argv("ld64.lld", "simfb.o", &["a.tbd".to_string()], "out");
        assert_eq!(l_argv[0], "ld64.lld");
        assert!(l_argv.contains(&SIMFB_INSTALL_NAME.to_string()));
        assert!(l_argv.contains(&"-adhoc_codesign".to_string()));

        // Discovery picks highest semver (0.10.0 over 0.9.0)
        let dir = unique_test_dir("discover");
        for ver in ["0.9.0", "0.10.0"] {
            let p = dir.join("app").join(ver).join("host").join("simfb");
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("simfb.c"), "/* simfb */").unwrap();
        }
        let (found_c, found_fb) = discover_x86sim_simfb_paths(Some(&dir.to_string_lossy()));
        let found_c = found_c.expect("discovered simfb.c");
        assert!(found_c.to_string_lossy().contains("0.10.0"));
        assert!(
            found_fb
                .expect("discovered target")
                .to_string_lossy()
                .ends_with("SimFramebuffer.framework/SimFramebuffer")
        );

        // SHA-256 of empty file is e3b0c442...
        let empty = dir.join("empty");
        fs::write(&empty, b"").unwrap();
        assert_eq!(
            sha256_file(&empty).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_parser_covers_all_subcommands() {
        let to_vec = |s: &[&str]| s.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();

        assert!(matches!(
            parse_args(&to_vec(&["--version"])).unwrap(),
            CliCommand::Version
        ));
        assert!(matches!(
            parse_args(&to_vec(&["--list-presets", "--json"])).unwrap(),
            CliCommand::ListPresets {
                as_json: true,
                pretty: false
            }
        ));
        assert!(matches!(
            parse_args(&to_vec(&["preset", "--list-presets", "--json"])).unwrap(),
            CliCommand::Preset(p) if p.list_presets && p.as_json
        ));
        assert!(matches!(
            parse_args(&to_vec(&[
                "preset",
                "half-split",
                "--sock",
                "/tmp/a.sock",
                "--display",
                "1"
            ]))
            .unwrap(),
            CliCommand::Preset(p) if p.preset_name.as_deref() == Some("half-split") && p.display == 1
        ));
        assert!(matches!(
            parse_args(&to_vec(&[
                "reflow",
                "--sock",
                "/tmp/a.sock",
                "--display",
                "0",
                "--logical-size",
                "431x933",
                "--scale",
                "1.25"
            ]))
            .unwrap(),
            CliCommand::Reflow(r) if r.logical_size.as_deref() == Some("431x933")
        ));
        assert!(matches!(
            parse_args(&to_vec(&[
                "client",
                "--ctrl-sock",
                "/tmp/a.sock",
                "resize",
                "--width",
                "800",
                "--height",
                "500",
                "--replug"
            ]))
            .unwrap(),
            CliCommand::Client(c) if matches!(
                c.action,
                ClientAction::Resize {
                    width: 800,
                    height: 500,
                    replug: Some(true),
                    ..
                }
            )
        ));
        assert!(matches!(
            parse_args(&to_vec(&[
                "build-simfb",
                "--dry-run",
                "-o",
                "/tmp/SimFramebuffer"
            ]))
            .unwrap(),
            CliCommand::BuildSimfb(b) if b.dry_run && b.output.as_deref() == Some("/tmp/SimFramebuffer")
        ));
    }
}
