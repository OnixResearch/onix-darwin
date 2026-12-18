// SPDX-License-Identifier: Apache-2.0

//! Comprehensive unit tests for CLI parsing, validation, backend auto-resolution,
//! `--dry-run` JSON parity, `install-desktop` generation, and argument forwarding.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::cli::{
    Command, USAGE_TEXT, bash_printf_q, normalize_json_number, parse_command, sanitize_id,
    validate_curtain_bg, validate_decoration, validate_display_id, validate_input_mode,
    validate_opacity, validate_resize_debounce_ms,
};
use crate::desktop::{render_desktop_entry, run_install_desktop};
use crate::exec::{
    base64_encode, build_dmabuf_bridge_args, build_dry_run_plan, build_remote_cmd, build_win_args,
    execute_launch,
};
use crate::resolve::{Env, ProbePaths, SystemEnv, find_in_path, resolve_launch, resolve_window_bin};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct MockEnv(HashMap<String, String>);

impl MockEnv {
    fn new(pairs: &[(&str, &str)]) -> Self {
        let mut map = HashMap::new();
        for (k, v) in pairs {
            map.insert((*k).to_string(), (*v).to_string());
        }
        Self(map)
    }

    fn empty() -> Self {
        Self(HashMap::new())
    }
}

impl Env for MockEnv {
    fn get(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }
}

struct TestTempDir(PathBuf);

impl TestTempDir {
    fn new(label: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("onix-ios-launch-test-{label}-{pid}-{seq}"));
        fs::create_dir_all(&dir).expect("create test temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn s(slice: &[&str]) -> Vec<String> {
    slice.iter().map(|item| (*item).to_string()).collect()
}

fn missing_probes(tmp: &Path) -> ProbePaths {
    ProbePaths {
        x86sim_shm: tmp.join("nonexistent-x86sim-fb"),
        xnulinux_fb: tmp.join("nonexistent-xnu-fb"),
    }
}

fn write_exec_script(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod script");
}

#[test]
fn test_usage_and_help() {
    assert!(USAGE_TEXT.contains("onix-ios-launch --backend auto [OPTIONS]"));
    assert!(USAGE_TEXT.contains("onix-ios-launch install-desktop"));
    assert!(USAGE_TEXT.contains("--wayland-native"));
    assert!(USAGE_TEXT.contains("--seamless"));
    assert!(USAGE_TEXT.contains("--dmabuf"));
    assert!(USAGE_TEXT.contains("--display-ctl-sock"));
    assert!(USAGE_TEXT.contains("--opacity"));
    assert!(USAGE_TEXT.contains("--curtain-bg"));

    let err = parse_command(&[]).expect_err("empty args should fail");
    assert_eq!(err.exit_code, 2);
    assert!(err.show_usage);

    assert_eq!(parse_command(&s(&["--help"])).unwrap(), Command::Help);
    assert_eq!(parse_command(&s(&["-h"])).unwrap(), Command::Help);
    assert_eq!(
        parse_command(&s(&["install-desktop", "--help"])).unwrap(),
        Command::Help
    );
}

#[test]
fn test_validators() {
    for good in ["0.1", "0.92", ".5", "1", "1.0", "1.000", "001.0", "0.0001"] {
        assert!(validate_opacity(good), "expected valid opacity: {good}");
    }
    for bad in [
        "",
        "0",
        "0.0",
        "0.000",
        "-0.1",
        "1.5",
        "1.01",
        "2",
        "1.",
        ".",
        "notanumber",
        "99999999999999999999999999",
    ] {
        assert!(!validate_opacity(bad), "expected invalid opacity: {bad}");
    }

    assert_eq!(normalize_json_number(".5"), "0.5");
    assert_eq!(normalize_json_number("0.92"), "0.92");

    for good in ["ssd", "csd", "auto"] {
        assert!(validate_decoration(good));
    }
    for bad in ["", "bogus", "SSD"] {
        assert!(!validate_decoration(bad));
    }

    assert_eq!(validate_curtain_bg("1e1e2e"), Some("1e1e2e".to_string()));
    assert_eq!(validate_curtain_bg("#1e1e2e"), Some("1e1e2e".to_string()));
    assert_eq!(validate_curtain_bg("#AABBCC"), Some("AABBCC".to_string()));
    for bad in ["", "nothex", "12345", "1234567", "##1e1e2e", "zzzzzz"] {
        assert_eq!(validate_curtain_bg(bad), None);
    }

    for good in ["0", "1", "7"] {
        assert!(validate_display_id(good));
    }
    for bad in ["", "8", "-1", "00", "a"] {
        assert!(!validate_display_id(bad));
    }

    for good in ["0", "25", "1000"] {
        assert!(validate_resize_debounce_ms(good));
    }
    for bad in ["", "-1", "25ms", "1.5"] {
        assert!(!validate_resize_debounce_ms(bad));
    }

    for good in ["auto", "pointer", "touch"] {
        assert!(validate_input_mode(good));
    }
    assert!(!validate_input_mode("bogus"));

    assert_eq!(sanitize_id("com.apple.clock"), "com.apple.clock");
    assert_eq!(sanitize_id("com.example/app name!"), "com.example_app_name_");
}

#[test]
fn test_bash_printf_q_and_base64() {
    assert_eq!(bash_printf_q(""), "''");
    assert_eq!(bash_printf_q("Opening Safari..."), "Opening\\ Safari...");
    assert_eq!(bash_printf_q("rofi -dmenu"), "rofi\\ -dmenu");
    assert_eq!(bash_printf_q("Clock (iOS)"), "Clock\\ \\(iOS\\)");
    assert_eq!(bash_printf_q("/dev/shm/x86sim-fb"), "/dev/shm/x86sim-fb");
    assert_eq!(bash_printf_q("a+b=c:d,e@f%g"), "a+b=c:d\\,e@f%g");
    assert_eq!(bash_printf_q("~foo"), "\\~foo");
    assert_eq!(bash_printf_q("a~foo"), "a~foo");
    assert_eq!(bash_printf_q("#1e1e2e"), "\\#1e1e2e");
    assert_eq!(bash_printf_q("a#b"), "a#b");
    assert_eq!(bash_printf_q("a\nb"), "$'a\\nb'");

    assert_eq!(base64_encode(b""), "");
    assert_eq!(base64_encode(b"f"), "Zg==");
    assert_eq!(base64_encode(b"fo"), "Zm8=");
    assert_eq!(base64_encode(b"foo"), "Zm9v");
    assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
    assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
    assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
}

#[test]
fn test_cli_validation_rejections() {
    let cases: &[(&[&str], &str)] = &[
        (&["--unknown-flag"], "unknown option: --unknown-flag"),
        (
            &["--backend", "x86sim", "--opacity", "0.0", "--dry-run"],
            "invalid --opacity '0.0'",
        ),
        (
            &["--backend", "x86sim", "--opacity", "1.5", "--dry-run"],
            "invalid --opacity '1.5'",
        ),
        (
            &["--wayland-native", "--decoration", "bogus", "--dry-run"],
            "invalid --decoration 'bogus'",
        ),
        (
            &["--wayland-native", "--curtain-bg", "nothex", "--dry-run"],
            "invalid --curtain-bg 'nothex'",
        ),
        (
            &["--backend", "x86sim", "--display-id", "8"],
            "invalid --display-id '8'",
        ),
        (
            &["--backend", "x86sim", "--resize-debounce-ms", "-5"],
            "invalid --resize-debounce-ms '-5'",
        ),
        (
            &["--backend", "x86sim", "--input-mode", "bogus"],
            "invalid --input-mode 'bogus'",
        ),
        (
            &["install-desktop", "--bundle-id", "com.example.a"],
            "--bundle-id and --name are required",
        ),
        (
            &[
                "install-desktop",
                "--bundle-id",
                "com.example.a",
                "--name",
                "A",
                "--opacity",
                "0",
            ],
            "invalid --opacity '0'",
        ),
        (
            &[
                "install-desktop",
                "--bundle-id",
                "com.example.a",
                "--name",
                "A",
                "--decoration",
                "nope",
            ],
            "invalid --decoration 'nope'",
        ),
        (
            &[
                "install-desktop",
                "--bundle-id",
                "com.example.a",
                "--name",
                "A",
                "--curtain-bg",
                "xyz",
            ],
            "invalid --curtain-bg 'xyz'",
        ),
        (
            &[
                "install-desktop",
                "--bundle-id",
                "com.example.a",
                "--name",
                "A",
                "--input-mode",
                "bogus",
            ],
            "invalid --input-mode 'bogus'",
        ),
        (
            &["install-desktop", "--bogus"],
            "unknown option: --bogus",
        ),
    ];

    for (argv, expected_substr) in cases {
        let err = parse_command(&s(argv)).expect_err(&format!("expected error for {argv:?}"));
        assert_eq!(err.exit_code, 2, "wrong exit code for {argv:?}");
        let msg = err.message.unwrap_or_default();
        assert!(
            msg.contains(expected_substr),
            "expected '{expected_substr}' in '{msg}' for {argv:?}"
        );
    }
}

#[test]
fn test_backend_auto_resolution_and_fallbacks() {
    let tmp = TestTempDir::new("auto-resolve");
    let probes = missing_probes(tmp.path());
    let dirs = vec![tmp.path().to_path_buf()];

    // 1. Direct --sfbr-ring short-circuits to x86sim via sfbr-ring
    let Command::Launch(cfg) = parse_command(&s(&[
        "--backend",
        "auto",
        "--sfbr-ring",
        "/dev/shm/x86sim-fb",
        "--dry-run",
    ]))
    .unwrap() else {
        panic!("expected Launch");
    };
    let res = resolve_launch(*cfg, &dirs, &MockEnv::empty(), &probes).unwrap();
    assert_eq!(res.requested_backend, "auto");
    assert_eq!(res.args.backend, "x86sim");
    assert_eq!(res.backend_resolver, "sfbr-ring");

    // 2. Mock executable onix-darwin-ctl selects vphone
    let mock_ctl = tmp.path().join("mock-ctl");
    write_exec_script(
        &mock_ctl,
        "#!/bin/sh\nprintf '{\"ok\":true,\"selected\":\"vphone\"}\\n'\n",
    );
    let env_ctl = MockEnv::new(&[("ONIX_DARWIN_CTL_BIN", mock_ctl.to_str().unwrap())]);
    let Command::Launch(cfg) = parse_command(&s(&["--backend", "auto", "--dry-run"])).unwrap()
    else {
        panic!("expected Launch");
    };
    let res = resolve_launch(*cfg, &dirs, &env_ctl, &probes).unwrap();
    assert_eq!(res.args.backend, "vphone");
    assert_eq!(res.backend_resolver, "onix-darwin-ctl");

    // 3. Fallback when ONIX_DARWIN_CTL_BIN is unavailable: --host -> remote-mac
    let env_fb = MockEnv::new(&[("ONIX_DARWIN_CTL_BIN", "/nonexistent-ctl")]);
    let Command::Launch(cfg) = parse_command(&s(&[
        "--backend",
        "auto",
        "--host",
        "mock-mac",
        "--dry-run",
    ]))
    .unwrap() else {
        panic!("expected Launch");
    };
    let res = resolve_launch(*cfg, &dirs, &env_fb, &probes).unwrap();
    assert_eq!(res.args.backend, "remote-mac");
    assert_eq!(res.backend_resolver, "fallback");

    // 4. Fallback: --socket heuristics (xnulinux, x86sim, vphone)
    for (sock, exp) in [
        ("/tmp/xnu.sock", "xnulinux"),
        ("/tmp/x86sim-surf.sock", "x86sim"),
        ("/tmp/vphone.sock", "vphone"),
    ] {
        let Command::Launch(cfg) =
            parse_command(&s(&["--backend", "auto", "--socket", sock, "--dry-run"])).unwrap()
        else {
            panic!("expected Launch");
        };
        let res = resolve_launch(*cfg, &dirs, &env_fb, &probes).unwrap();
        assert_eq!(res.args.backend, exp);
        assert_eq!(res.backend_resolver, "fallback");
    }

    // 5. Fallback: readable ONIX_X86SIM_RING file -> x86sim
    let ring_file = tmp.path().join("simfb.ring");
    fs::write(&ring_file, b"SFBR").unwrap();
    let env_ring = MockEnv::new(&[
        ("ONIX_DARWIN_CTL_BIN", "/nonexistent-ctl"),
        ("ONIX_X86SIM_RING", ring_file.to_str().unwrap()),
    ]);
    let Command::Launch(cfg) = parse_command(&s(&["--backend", "auto", "--dry-run"])).unwrap()
    else {
        panic!("expected Launch");
    };
    let res = resolve_launch(*cfg, &dirs, &env_ring, &probes).unwrap();
    assert_eq!(res.args.backend, "x86sim");
    assert_eq!(res.backend_resolver, "fallback");

    // 6. Fallback: live ONIX_VPHONE_QMP socket -> vphone
    let qmp_sock = tmp.path().join("qmp.sock");
    let _listener = UnixListener::bind(&qmp_sock).expect("bind mock qmp socket");
    let env_qmp = MockEnv::new(&[
        ("ONIX_DARWIN_CTL_BIN", "/nonexistent-ctl"),
        ("ONIX_VPHONE_QMP", qmp_sock.to_str().unwrap()),
    ]);
    let Command::Launch(cfg) = parse_command(&s(&["--backend", "auto", "--dry-run"])).unwrap()
    else {
        panic!("expected Launch");
    };
    let res = resolve_launch(*cfg, &dirs, &env_qmp, &probes).unwrap();
    assert_eq!(res.args.backend, "vphone");
    assert_eq!(res.backend_resolver, "fallback");

    // 7. Fallback: ONIX_REMOTE_MAC_HOST -> remote-mac + populates host
    let env_rm = MockEnv::new(&[
        ("ONIX_DARWIN_CTL_BIN", "/nonexistent-ctl"),
        ("ONIX_REMOTE_MAC_HOST", "cproof-brittonr"),
    ]);
    let Command::Launch(cfg) = parse_command(&s(&["--backend", "auto", "--dry-run"])).unwrap()
    else {
        panic!("expected Launch");
    };
    let res = resolve_launch(*cfg, &dirs, &env_rm, &probes).unwrap();
    assert_eq!(res.args.backend, "remote-mac");
    assert_eq!(res.args.host, "cproof-brittonr");
    assert_eq!(res.backend_resolver, "fallback");

    // 8. Fallback: nothing available -> exit 2
    let Command::Launch(cfg) = parse_command(&s(&["--backend", "auto", "--dry-run"])).unwrap()
    else {
        panic!("expected Launch");
    };
    let err = resolve_launch(*cfg, &dirs, &env_fb, &probes).expect_err("should fail");
    assert_eq!(err.exit_code, 2);
    assert!(
        err.message
            .unwrap_or_default()
            .contains("could not detect any available backend")
    );
}

#[test]
fn test_dry_run_seamless_and_negative_toggles() {
    let tmp = TestTempDir::new("dry-run-seamless");
    let probes = missing_probes(tmp.path());
    let dirs = vec![tmp.path().to_path_buf()];

    // Seamless positive defaults + XDG_ACTIVATION_TOKEN pickup
    let env = MockEnv::new(&[("XDG_ACTIVATION_TOKEN", "env-act-42")]);
    let Command::Launch(cfg) = parse_command(&s(&[
        "--wayland-native",
        "--seamless",
        "--app-bundle-id",
        "com.apple.Preferences",
        "--frontmost-file",
        "/tmp/fm",
        "--icon-file",
        "/tmp/ic.ppm",
        "--decoration",
        "ssd",
        "--drop-dir",
        "/tmp/drop",
        "--dry-run",
    ]))
    .unwrap() else {
        panic!("expected Launch");
    };
    let resolved = resolve_launch(*cfg, &dirs, &env, &probes).unwrap();
    assert_eq!(resolved.args.format, "bgra");
    let plan = build_dry_run_plan(&resolved).unwrap();
    let val = serde_json::to_value(&plan).unwrap();

    assert_eq!(val["ok"], true);
    assert_eq!(val["wayland_native"], true);
    assert_eq!(val["seamless"], true);
    assert_eq!(val["window_client"], "onix-ios-window-wl");
    assert_eq!(val["app_bundle_id"], "com.apple.Preferences");
    assert_eq!(val["app_id"], "dev.onixos.ios.com.apple.Preferences");
    assert_eq!(val["frontmost_file"], "/tmp/fm");
    assert_eq!(val["icon_file"], "/tmp/ic.ppm");
    assert_eq!(val["decoration"], "ssd");
    assert_eq!(val["drop_dir"], "/tmp/drop");
    assert_eq!(val["trim_chrome"], true);
    assert_eq!(val["auto_close_on_exit"], true);
    assert_eq!(val["native_cursor_shape"], true);
    assert_eq!(val["primary_selection"], true);
    assert_eq!(val["activation_token"], "env-act-42");
    assert_eq!(val["hwkb"], serde_json::Value::Null);
    assert_eq!(val["hide_host_cursor"], serde_json::Value::Null);
    assert_eq!(val["gamepad"], serde_json::Value::Null);
    assert_eq!(val["opacity"], 1.0);
    assert_eq!(val["display_id"], 0);

    let argv: Vec<&str> = val["window_argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(argv[0], "onix-ios-window-wl");
    assert!(argv.windows(2).any(|w| w == ["--app-id", "dev.onixos.ios.com.apple.Preferences"]));
    assert!(argv.contains(&"--seamless"));
    assert!(argv.contains(&"--trim-chrome"));
    assert!(argv.windows(2).any(|w| w == ["--app-bundle-id", "com.apple.Preferences"]));
    assert!(argv.windows(2).any(|w| w == ["--frontmost-file", "/tmp/fm"]));
    assert!(argv.windows(2).any(|w| w == ["--icon-file", "/tmp/ic.ppm"]));
    assert!(argv.windows(2).any(|w| w == ["--decoration", "ssd"]));
    assert!(argv.windows(2).any(|w| w == ["--drop-dir", "/tmp/drop"]));
    assert!(argv.contains(&"--auto-close-on-exit"));
    assert!(argv.contains(&"--native-cursor-shape"));
    assert!(argv.contains(&"--primary-selection"));

    // Negative toggles + #RRGGBB stripping + explicit activation token
    let Command::Launch(cfg2) = parse_command(&s(&[
        "--backend",
        "x86sim",
        "--sfbr-ring",
        "/tmp/simfb.ring",
        "--seamless",
        "--app-bundle-id",
        "com.apple.mobilesafari",
        "--no-auto-close-on-exit",
        "--decoration",
        "csd",
        "--curtain-bg",
        "#1e1e2e",
        "--activation-token",
        "xdg-tok-999",
        "--no-native-cursor-shape",
        "--no-primary-selection",
        "--dry-run",
    ]))
    .unwrap() else {
        panic!("expected Launch");
    };
    let resolved2 = resolve_launch(*cfg2, &dirs, &MockEnv::empty(), &probes).unwrap();
    let val2 = serde_json::to_value(build_dry_run_plan(&resolved2).unwrap()).unwrap();
    assert_eq!(val2["app_id"], "dev.onixos.ios.com.apple.mobilesafari");
    assert_eq!(val2["auto_close_on_exit"], false);
    assert_eq!(val2["decoration"], "csd");
    assert_eq!(val2["curtain_bg"], "1e1e2e");
    assert_eq!(val2["activation_token"], "xdg-tok-999");
    assert_eq!(val2["native_cursor_shape"], false);
    assert_eq!(val2["primary_selection"], false);
    let argv2: Vec<&str> = val2["window_argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(argv2.windows(2).any(|w| w == ["--sfbr-ring", "/tmp/simfb.ring"]));
    assert!(argv2.contains(&"--no-auto-close-on-exit"));
    assert!(argv2.windows(2).any(|w| w == ["--curtain-bg", "1e1e2e"]));
    assert!(argv2.windows(2).any(|w| w == ["--activation-token", "xdg-tok-999"]));
    assert!(argv2.contains(&"--no-native-cursor-shape"));
    assert!(argv2.contains(&"--no-primary-selection"));
}

#[test]
fn test_dry_run_power_native_duo_and_bad_backend() {
    let tmp = TestTempDir::new("dry-run-power");
    let probes = missing_probes(tmp.path());
    let dirs = vec![tmp.path().to_path_buf()];

    let Command::Launch(cfg) = parse_command(&s(&[
        "--backend",
        "x86sim",
        "--wayland-native",
        "--sfbr-ring",
        "/dev/shm/simfb.ring",
        "--sfbr-ring-inner",
        "/dev/shm/simfb-2.ring",
        "--duo-auto-fold",
        "--display-ctl-sock",
        "/run/user/1000/display-ctl.sock",
        "--display-id",
        "2",
        "--min-display-scale",
        "2",
        "--resize-debounce-ms",
        "25",
        "--dmabuf",
        "--borderless",
        "--always-on-top",
        "--fullscreen",
        "--opacity",
        "0.88",
        "--hide-host-cursor",
        "--gamepad",
        "--splash-icon",
        "/tmp/icon.ppm",
        "--splash-text",
        "Opening Safari...",
        "--on-screenshot-cmd",
        "wl-copy",
        "--on-palette-cmd",
        "rofi -dmenu",
        "--save-screenshot",
        "/tmp/shot.png",
        "--dry-run",
    ]))
    .unwrap() else {
        panic!("expected Launch");
    };
    let resolved = resolve_launch(*cfg, &dirs, &MockEnv::empty(), &probes).unwrap();
    let val = serde_json::to_value(build_dry_run_plan(&resolved).unwrap()).unwrap();
    assert_eq!(val["ok"], true);
    assert_eq!(val["display_id"], 2);
    assert_eq!(val["dmabuf"], true);
    assert_eq!(val["duo_auto_fold"], true);
    assert_eq!(val["sfbr_ring_inner"], "/dev/shm/simfb-2.ring");
    assert_eq!(val["borderless"], true);
    assert_eq!(val["always_on_top"], true);
    assert_eq!(val["fullscreen"], true);
    assert!((val["opacity"].as_f64().unwrap() - 0.88).abs() < 1e-6);
    assert_eq!(val["hide_host_cursor"], true);
    assert_eq!(val["gamepad"], true);
    assert_eq!(val["splash_icon"], "/tmp/icon.ppm");
    assert_eq!(val["splash_text"], "Opening Safari...");
    assert_eq!(val["on_screenshot_cmd"], "wl-copy");
    assert_eq!(val["on_palette_cmd"], "rofi -dmenu");
    assert_eq!(val["save_screenshot"], "/tmp/shot.png");

    // In --dmabuf mode, --sfbr-ring is consumed by bridge, NOT placed directly in window_argv
    let argv: Vec<&str> = val["window_argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(!argv.contains(&"--sfbr-ring"));
    assert!(argv.windows(2).any(|w| w == ["--min-display-scale", "2"]));
    assert!(argv.windows(2).any(|w| w == ["--resize-debounce-ms", "25"]));

    // Invalid backend rejected in --dry-run
    let Command::Launch(bad_cfg) =
        parse_command(&s(&["--backend", "bogus", "--dry-run"])).unwrap()
    else {
        panic!("expected Launch");
    };
    let bad_res = resolve_launch(*bad_cfg, &dirs, &MockEnv::empty(), &probes).unwrap();
    let err = build_dry_run_plan(&bad_res).expect_err("bogus backend must fail");
    assert_eq!(err.exit_code, 2);
}

#[test]
fn test_install_desktop_variants_and_permissions() {
    let tmp = TestTempDir::new("install-desktop");
    let desk_dir = tmp.path().join("apps");

    // 1. Default remote-mac entry
    let Command::InstallDesktop(cfg) = parse_command(&s(&[
        "install-desktop",
        "--bundle-id",
        "com.apple.clock",
        "--name",
        "Clock (iOS)",
        "--host",
        "cproof-brittonr",
        "--output-dir",
        desk_dir.to_str().unwrap(),
    ]))
    .unwrap() else {
        panic!("expected InstallDesktop");
    };
    let path = run_install_desktop(&cfg, "/nix/store/demo/bin/onix-ios-launch", &MockEnv::empty())
        .expect("install-desktop");
    assert_eq!(path, desk_dir.join("onix-ios-com.apple.clock.desktop"));
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o644);
    let txt = fs::read_to_string(&path).unwrap();
    assert!(txt.contains("Name=Clock (iOS)\n"));
    assert!(txt.contains("StartupWMClass=com.apple.clock\n"));
    assert!(!txt.contains("X-GNOME-UsesNotifications=true"));
    assert!(txt.contains(
        "Exec=/nix/store/demo/bin/onix-ios-launch --backend remote-mac --host cproof-brittonr --bundle-id com.apple.clock --format jpeg --fps 30 --title Clock\\ \\(iOS\\)\n"
    ));

    // 2. Seamless x86sim + power/native UX quoting parity
    let Command::InstallDesktop(cfg2) = parse_command(&s(&[
        "install-desktop",
        "--backend",
        "x86sim",
        "--sfbr-ring",
        "/dev/shm/x86sim-fb",
        "--bundle-id",
        "com.apple.Preferences",
        "--name",
        "Settings",
        "--seamless",
        "--wayland-native",
        "--borderless",
        "--always-on-top",
        "--fullscreen",
        "--opacity",
        "0.92",
        "--splash-text",
        "Opening Safari...",
        "--on-palette-cmd",
        "rofi -dmenu",
        "--output-dir",
        desk_dir.to_str().unwrap(),
    ]))
    .unwrap() else {
        panic!("expected InstallDesktop");
    };
    let (path2, txt2) =
        render_desktop_entry(&cfg2, "/usr/bin/onix-ios-launch", &MockEnv::empty()).unwrap();
    assert_eq!(
        path2,
        desk_dir.join("onix-ios-com.apple.Preferences.desktop")
    );
    assert!(txt2.contains("StartupWMClass=dev.onixos.ios.com.apple.Preferences\n"));
    assert!(txt2.contains("X-GNOME-UsesNotifications=true\n"));
    for tok in [
        "--backend x86sim --sfbr-ring /dev/shm/x86sim-fb",
        "--borderless",
        "--always-on-top",
        "--fullscreen",
        "--opacity 0.92",
        "--wayland-native",
        "--seamless",
        "--splash-text Opening\\ Safari...",
        "--on-palette-cmd rofi\\ -dmenu",
    ] {
        assert!(txt2.contains(tok), "missing {tok:?} in:\n{txt2}");
    }

    // 3. Default output dir from XDG_DATA_HOME vs HOME
    let Command::InstallDesktop(cfg3) = parse_command(&s(&[
        "install-desktop",
        "--backend",
        "vphone",
        "--socket",
        "/tmp/vphone.sock",
        "--bundle-id",
        "com.example.vp",
        "--name",
        "VP",
    ]))
    .unwrap() else {
        panic!("expected InstallDesktop");
    };
    let env_xdg = MockEnv::new(&[("XDG_DATA_HOME", "/custom/xdg")]);
    let (p_xdg, _) = render_desktop_entry(&cfg3, "/bin/onix-ios-launch", &env_xdg).unwrap();
    assert_eq!(
        p_xdg,
        PathBuf::from("/custom/xdg/applications/onix-ios-com.example.vp.desktop")
    );

    let env_home = MockEnv::new(&[("HOME", "/home/alice"), ("XDG_DATA_HOME", "")]);
    let (p_home, _) = render_desktop_entry(&cfg3, "/bin/onix-ios-launch", &env_home).unwrap();
    assert_eq!(
        p_home,
        PathBuf::from("/home/alice/.local/share/applications/onix-ios-com.example.vp.desktop")
    );

    // 4. Missing required backend args in install-desktop
    let Command::InstallDesktop(bad_x86) = parse_command(&s(&[
        "install-desktop",
        "--backend",
        "x86sim",
        "--bundle-id",
        "com.example.x",
        "--name",
        "X",
    ]))
    .unwrap() else {
        panic!("expected InstallDesktop");
    };
    let err = render_desktop_entry(&bad_x86, "/bin/onix-ios-launch", &MockEnv::empty())
        .expect_err("x86sim without ring/socket must fail");
    assert_eq!(err.exit_code, 2);

    let Command::InstallDesktop(bad_be) = parse_command(&s(&[
        "install-desktop",
        "--backend",
        "weird",
        "--bundle-id",
        "com.example.x",
        "--name",
        "X",
    ]))
    .unwrap() else {
        panic!("expected InstallDesktop");
    };
    let err = render_desktop_entry(&bad_be, "/bin/onix-ios-launch", &MockEnv::empty())
        .expect_err("unsupported backend must fail");
    assert_eq!(err.exit_code, 2);
}

#[test]
fn test_window_bin_selection_and_forwarding_builders() {
    let tmp = TestTempDir::new("win-bin");
    let sib_win = tmp.path().join("onix-ios-window");
    let sib_wl = tmp.path().join("onix-ios-window-wl");
    write_exec_script(&sib_win, "#!/bin/sh\nexit 0\n");
    write_exec_script(&sib_wl, "#!/bin/sh\nexit 0\n");
    let dirs = vec![tmp.path().to_path_buf()];

    assert_eq!(resolve_window_bin(false, &dirs, &MockEnv::empty()), sib_win);
    assert_eq!(resolve_window_bin(true, &dirs, &MockEnv::empty()), sib_wl);

    let env_ov = MockEnv::new(&[
        ("ONIX_IOS_WINDOW_BIN", "/override/win"),
        ("ONIX_IOS_WINDOW_WL_BIN", "/override/wl"),
    ]);
    assert_eq!(
        resolve_window_bin(false, &dirs, &env_ov),
        PathBuf::from("/override/win")
    );
    assert_eq!(
        resolve_window_bin(true, &dirs, &env_ov),
        PathBuf::from("/override/wl")
    );

    // Non-wayland SDL2 client omits Wayland-only flags; wl client includes them
    let Command::Launch(cfg_sdl) = parse_command(&s(&[
        "--backend",
        "x86sim",
        "--sfbr-ring",
        "/tmp/fb.ring",
        "--display-ctl-sock",
        "/tmp/ctl.sock",
        "--app",
        "/Applications/My App.app",
    ]))
    .unwrap() else {
        panic!("expected Launch");
    };
    let res_sdl = resolve_launch(*cfg_sdl, &dirs, &MockEnv::empty(), &missing_probes(tmp.path()))
        .unwrap();
    assert_eq!(res_sdl.args.title, "My App");
    let win_args_sdl = build_win_args(&res_sdl);
    assert!(!win_args_sdl.contains(&"--display-ctl-sock".to_string()));

    // Bridge args include --simfb-ctrl-sock when !wayland_native, omit --input-mode auto
    let br_args = build_dmabuf_bridge_args(&res_sdl.args, Path::new("/tmp/b.sock"));
    assert!(br_args.windows(2).any(|w| w == ["--simfb-ctrl-sock", "/tmp/ctl.sock"]));
    assert!(!br_args.contains(&"--input-mode".to_string()));

    // Remote command quoting with spaces in --app
    let remote_cmd = build_remote_cmd(&res_sdl.args);
    assert!(remote_cmd.contains("onix-ios-window-host"));
    assert!(remote_cmd.contains("--app /Applications/My\\ App.app"));

    // Custom --host-bin bypasses PATH search
    let mut cfg_custom_host = res_sdl.args.clone();
    cfg_custom_host.host_bin = "/opt/bin/custom host".to_string();
    let remote_custom = build_remote_cmd(&cfg_custom_host);
    assert!(remote_custom.starts_with("exec /opt/bin/custom\\ host stream"));

    // Mutual exclusion error for --sfbr-ring + --socket at execution time
    let Command::Launch(cfg_both) = parse_command(&s(&[
        "--backend",
        "x86sim",
        "--sfbr-ring",
        "/tmp/fb.ring",
        "--socket",
        "/tmp/s.sock",
    ]))
    .unwrap() else {
        panic!("expected Launch");
    };
    let res_both =
        resolve_launch(*cfg_both, &dirs, &MockEnv::empty(), &missing_probes(tmp.path())).unwrap();
    let err = execute_launch(&res_both, &dirs, &MockEnv::empty())
        .expect_err("mutually exclusive flags must fail");
    assert_eq!(err.exit_code, 2);
    assert!(
        err.message
            .unwrap_or_default()
            .contains("mutually exclusive")
    );
}

#[test]
fn test_remote_mac_full_duplex_pipe() {
    let tmp = TestTempDir::new("remote-mac");
    let host_got = tmp.path().join("host_got.txt");
    let win_got = tmp.path().join("win_got.txt");
    let ssh_args = tmp.path().join("ssh_args.txt");

    let mock_ssh = tmp.path().join("ssh");
    write_exec_script(
        &mock_ssh,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nprintf 'HELLO_FROM_HOST\\n'\nIFS= read -r line\nprintf '%s\\n' \"$line\" > \"{}\"\nexit 0\n",
            ssh_args.display(),
            host_got.display(),
        ),
    );

    let mock_win = tmp.path().join("onix-ios-window");
    write_exec_script(
        &mock_win,
        &format!(
            "#!/bin/sh\nIFS= read -r line\nprintf '%s\\n' \"$line\" > \"{}\"\nprintf '{{\"type\":\"quit\"}}\\n'\nexit 0\n",
            win_got.display(),
        ),
    );

    let dirs = vec![tmp.path().to_path_buf()];
    let env = MockEnv::new(&[("PATH", tmp.path().to_str().unwrap())]);
    let Command::Launch(cfg) = parse_command(&s(&[
        "--backend",
        "remote-mac",
        "--host",
        "mock-mac",
        "--bundle-id",
        "com.apple.clock",
    ]))
    .unwrap() else {
        panic!("expected Launch");
    };
    let resolved = resolve_launch(*cfg, &dirs, &env, &missing_probes(tmp.path())).unwrap();
    let rc = execute_launch(&resolved, &dirs, &env).expect("remote-mac exec");
    assert_eq!(rc, 0);
    assert_eq!(fs::read_to_string(&win_got).unwrap().trim(), "HELLO_FROM_HOST");
    assert_eq!(
        fs::read_to_string(&host_got).unwrap().trim(),
        "{\"type\":\"quit\"}"
    );
    let recorded = fs::read_to_string(&ssh_args).unwrap();
    assert!(recorded.contains("-T\n"));
    assert!(recorded.contains("BatchMode=yes\n"));
    assert!(recorded.contains("ServerAliveInterval=15\n"));
    assert!(recorded.contains("mock-mac\n"));
    assert!(recorded.contains("/usr/bin/base64 -d"));
}

#[test]
fn test_dmabuf_bridge_orchestration_and_cleanup() {
    let tmp = TestTempDir::new("dma");
    let dmabuf_tmp_root = tmp.path().join("t");
    fs::create_dir_all(&dmabuf_tmp_root).unwrap();

    let mock_wl = tmp.path().join("onix-ios-window-wl");
    let wl_args_log = tmp.path().join("wl_args.txt");
    write_exec_script(
        &mock_wl,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nexit 7\n",
            wl_args_log.display(),
        ),
    );

    let dirs = vec![tmp.path().to_path_buf()];

    // 1. Missing bridge binary -> exit 1
    let env_missing = MockEnv::new(&[
        ("TMPDIR", dmabuf_tmp_root.to_str().unwrap()),
        ("ONIX_X86SIM_BRIDGE_BIN", "/nonexistent-bridge"),
    ]);
    let Command::Launch(cfg1) = parse_command(&s(&[
        "--backend",
        "x86sim",
        "--wayland-native",
        "--dmabuf",
        "--sfbr-ring",
        "/tmp/fake.ring",
    ]))
    .unwrap() else {
        panic!("expected Launch");
    };
    let res1 = resolve_launch(*cfg1, &dirs, &env_missing, &missing_probes(tmp.path())).unwrap();
    let err1 = execute_launch(&res1, &dirs, &env_missing).expect_err("missing bridge must fail");
    assert_eq!(err1.exit_code, 1);

    // 2. Bridge exits immediately without binding socket -> exit 1 + temp dir cleaned up
    let bad_bridge_path = find_in_path("false", &SystemEnv).unwrap_or_else(|| {
        let p = tmp.path().join("bad-bridge");
        write_exec_script(&p, "#!/bin/sh\nexit 1\n");
        p
    });
    let env_bad = MockEnv::new(&[
        ("TMPDIR", dmabuf_tmp_root.to_str().unwrap()),
        ("ONIX_X86SIM_BRIDGE_BIN", bad_bridge_path.to_str().unwrap()),
    ]);
    let err2 = execute_launch(&res1, &dirs, &env_bad).expect_err("failed bind must fail");
    assert_eq!(err2.exit_code, 1);
    let err2_msg = err2.message.unwrap_or_default();
    assert!(
        err2_msg.contains("failed to bind"),
        "expected 'failed to bind', got: {err2_msg}"
    );
    assert_eq!(fs::read_dir(&dmabuf_tmp_root).unwrap().count(), 0);

    // 3. Real socket bind + exit code propagation + temp dir cleanup (when python3 is on PATH)
    if let Some(py_bin) = find_in_path("python3", &SystemEnv) {
        let good_bridge = tmp.path().join("good-bridge");
        write_exec_script(
            &good_bridge,
            &format!(
                "#!{}\nimport socket, sys, time\nsock_path = sys.argv[sys.argv.index('--socket') + 1]\ns = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\ns.bind(sock_path)\ns.listen(1)\ns.settimeout(2.0)\ntime.sleep(0.15)\ns.close()\n",
                py_bin.display(),
            ),
        );
        let env_good = MockEnv::new(&[
            ("TMPDIR", dmabuf_tmp_root.to_str().unwrap()),
            ("ONIX_X86SIM_BRIDGE_BIN", good_bridge.to_str().unwrap()),
        ]);
        let rc = execute_launch(&res1, &dirs, &env_good).expect("dmabuf run");
        assert_eq!(rc, 7);
        let logged = fs::read_to_string(&wl_args_log).unwrap();
        assert!(logged.contains("--socket\n"));
        assert!(logged.contains("bridge.sock\n"));
        assert_eq!(fs::read_dir(&dmabuf_tmp_root).unwrap().count(), 0);
    }
}

#[test]
fn test_install_desktop_remote_mac_wayland_defaults_to_bgra() {
    // 1. --wayland-native without explicit --format emits --format bgra
    let Command::InstallDesktop(cfg_wl) = parse_command(&s(&[
        "install-desktop",
        "--backend",
        "remote-mac",
        "--host",
        "mac-host",
        "--bundle-id",
        "com.apple.Safari",
        "--name",
        "Safari",
        "--wayland-native",
    ]))
    .unwrap() else {
        panic!("expected InstallDesktop");
    };
    let (_, txt_wl) =
        render_desktop_entry(&cfg_wl, "/usr/bin/onix-ios-launch", &MockEnv::empty()).unwrap();
    assert!(txt_wl.contains("--format bgra"), "expected --format bgra in:\n{txt_wl}");
    assert!(!txt_wl.contains("--format jpeg"), "unexpected --format jpeg in:\n{txt_wl}");

    // 2. --seamless without explicit --format emits --format bgra
    let Command::InstallDesktop(cfg_sm) = parse_command(&s(&[
        "install-desktop",
        "--backend",
        "remote-mac",
        "--host",
        "mac-host",
        "--bundle-id",
        "com.apple.Notes",
        "--name",
        "Notes",
        "--seamless",
    ]))
    .unwrap() else {
        panic!("expected InstallDesktop");
    };
    let (_, txt_sm) =
        render_desktop_entry(&cfg_sm, "/usr/bin/onix-ios-launch", &MockEnv::empty()).unwrap();
    assert!(txt_sm.contains("--format bgra"), "expected --format bgra in:\n{txt_sm}");

    // 3. Explicit --format jpeg overrides default even with --wayland-native
    let Command::InstallDesktop(cfg_exp) = parse_command(&s(&[
        "install-desktop",
        "--backend",
        "remote-mac",
        "--host",
        "mac-host",
        "--bundle-id",
        "com.apple.Notes",
        "--name",
        "Notes",
        "--wayland-native",
        "--format",
        "jpeg",
    ]))
    .unwrap() else {
        panic!("expected InstallDesktop");
    };
    let (_, txt_exp) =
        render_desktop_entry(&cfg_exp, "/usr/bin/onix-ios-launch", &MockEnv::empty()).unwrap();
    assert!(txt_exp.contains("--format jpeg"), "expected explicit --format jpeg in:\n{txt_exp}");
}

#[test]
fn test_dmabuf_bridge_does_not_duplicate_window_hooks() {
    let tmp = TestTempDir::new("dmabuf-no-dup-hooks");
    let dirs = vec![tmp.path().to_path_buf()];
    let Command::Launch(cfg) = parse_command(&s(&[
        "--backend",
        "x86sim",
        "--wayland-native",
        "--dmabuf",
        "--sfbr-ring",
        "/tmp/fb.ring",
        "--on-screenshot-cmd",
        "wl-copy",
        "--on-palette-cmd",
        "rofi -dmenu",
        "--on-drop-cmd",
        "echo drop",
    ]))
    .unwrap() else {
        panic!("expected Launch");
    };
    let resolved = resolve_launch(*cfg, &dirs, &MockEnv::empty(), &missing_probes(tmp.path()))
        .unwrap();
    let win_args = build_win_args(&resolved);
    let br_args = build_dmabuf_bridge_args(&resolved.args, Path::new("/tmp/bridge.sock"));

    assert!(win_args.contains(&"--on-screenshot-cmd".to_string()));
    assert!(win_args.contains(&"--on-palette-cmd".to_string()));
    assert!(win_args.contains(&"--on-drop-cmd".to_string()));

    assert!(!br_args.contains(&"--on-screenshot-cmd".to_string()));
    assert!(!br_args.contains(&"--on-palette-cmd".to_string()));
    assert!(!br_args.contains(&"--on-drop-cmd".to_string()));
}

#[test]
fn test_remote_mac_escalates_sigkill_on_stubborn_ssh() {
    let tmp = TestTempDir::new("remote-mac-sigkill");

    // Mock ssh traps SIGTERM and sleeps long enough that only SIGKILL terminates it.
    let mock_ssh = tmp.path().join("ssh");
    write_exec_script(
        &mock_ssh,
        "#!/bin/sh\ntrap '' TERM\nwhile true; do sleep 1; done\n",
    );

    let mock_win = tmp.path().join("onix-ios-window");
    write_exec_script(&mock_win, "#!/bin/sh\nexit 0\n");

    let dirs = vec![tmp.path().to_path_buf()];
    let env = MockEnv::new(&[("PATH", tmp.path().to_str().unwrap())]);
    let Command::Launch(cfg) = parse_command(&s(&[
        "--backend",
        "remote-mac",
        "--host",
        "stubborn-mac",
        "--bundle-id",
        "com.apple.clock",
    ]))
    .unwrap() else {
        panic!("expected Launch");
    };
    let resolved = resolve_launch(*cfg, &dirs, &env, &missing_probes(tmp.path())).unwrap();
    let t0 = std::time::Instant::now();
    let rc = execute_launch(&resolved, &dirs, &env).expect("remote-mac must finish");
    let elapsed = t0.elapsed();
    assert_eq!(rc, 0);
    assert!(
        elapsed < std::time::Duration::from_secs(6),
        "stubborn ssh was not killed within bounded escalation window ({elapsed:?})"
    );
}

