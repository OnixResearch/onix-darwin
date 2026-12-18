// SPDX-License-Identifier: Apache-2.0

//! Unit and integration tests for `onix-ios`.

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use flate2::write::{DeflateEncoder, ZlibEncoder};
use flate2::Compression;
use plist::{Dictionary, Value as PlistValue};
use serde_json::Value;

use crate::common::{
    classify_open_arg, derive_isolated_device, derive_profile_device, desktop_quote,
    sanitize_desktop_id, sanitize_desktop_value, usage_text, validate_crop, validate_curtain_bg,
    validate_opacity, validate_rotate, with_captured_stdout,
};
use crate::config::{terminate_and_wait_bounded, EnvConfig};
use crate::desktop::extract_plist_icon_prefixes;
use crate::dispatch;
use crate::launch::base_child_env;
use crate::launch_args::{detect_display_reflow_active, parse_launch_args, ParseOutcome};
use crate::launch_resolve::resolve_simfb_ctrl_sock_with_fallback;
use crate::launch_watchers::KioskDebounceState;
use crate::png_icon::{
    capture_sfbr_screenshot, convert_png_to_ppm, decode_or_convert_png, png_push_chunk, PNG_SIG,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
static ENV_LOCK: Mutex<()> = Mutex::new(());

const MANAGED_ENV_KEYS: &[&str] = &[
    "HOME",
    "XDG_RUNTIME_DIR",
    "X86SIM_DATA",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_PICTURES_DIR",
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "ONIX_IOS_SEAMLESS",
    "ONIX_IOS_AUDIO",
    "ONIX_IOS_AUDIO_TAP_SOCK",
    "ONIX_IOS_REMOTE_HOST",
    "ONIX_REMOTE_MAC_HOST",
    "ONIX_IOS_VPHONE_SOCKET",
    "ONIX_IOS_QMP_SOCK",
    "ONIX_VPHONE_QMP",
    "ONIX_IOS_ARCH",
    "ONIX_IOS_BUILD_ARCH",
    "ONIX_IOS_HOST_SYSTEM",
    "ONIX_IOS_DISPLAY_CTL_SOCK",
    "ONIX_IOS_DISPLAY_REFLOW_SHIM",
    "ONIX_IOS_LIVE_REFLOW",
    "ONIX_IOS_X86SIM_BIN",
    "ONIX_IOS_LAUNCH_BIN",
    "ONIX_IOS_WINDOW_WL_BIN",
    "ONIX_IOS_HW_BRIDGE_BIN",
    "ONIX_IOS_CATALOG_BIN",
    "ONIX_IOS_DISPLAY_CTL_BIN",
    "ONIX_IOS_SNAPSHOT_BIN",
    "ONIX_IOS_SCENE_MUX_BIN",
    "ONIX_IOS_DARWIN_CTL_BIN",
    "ONIX_IOS_MCP_BIN",
    "ONIX_IOSD_SOCK",
    "XDG_ACTIVATION_TOKEN",
    "PULSE_PROP",
    "PIPEWIRE_PROPS",
];

struct EnvGuard {
    saved: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    fn apply(overrides: &[(&str, &str)]) -> Self {
        let mut saved = Vec::new();
        for &key in MANAGED_ENV_KEYS {
            saved.push((key.to_string(), env::var(key).ok()));
            unsafe {
                env::remove_var(key);
            }
        }
        for &(k, v) in overrides {
            if !MANAGED_ENV_KEYS.contains(&k) {
                saved.push((k.to_string(), env::var(k).ok()));
            }
            unsafe {
                env::set_var(k, v);
            }
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in &self.saved {
            match v {
                Some(val) => unsafe { env::set_var(k, val) },
                None => unsafe { env::remove_var(k) },
            }
        }
    }
}

struct CliOutput {
    code: i32,
    stdout: String,
    err: String,
}

fn run_cli(args: &[&str], envs: &[(&str, &str)]) -> CliOutput {
    let _lock = ENV_LOCK.lock().expect("env lock");
    let _guard = EnvGuard::apply(envs);
    let cfg = EnvConfig::from_env("/usr/local/bin/onix-ios".to_string());
    let arg_vec: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let (res, stdout) = with_captured_stdout(|| dispatch(&cfg, &arg_vec));
    match res {
        Ok(()) => CliOutput {
            code: 0,
            stdout,
            err: String::new(),
        },
        Err(e) => CliOutput {
            code: e.code,
            stdout,
            err: e.message,
        },
    }
}

fn make_temp_dir(label: &str) -> PathBuf {
    let n = TEST_SEQ.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("onix-ios-test-{label}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).expect("mkdir temp dir");
    p
}

fn make_standard_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    let mut row = Vec::with_capacity(1 + (w as usize) * 4);
    row.push(0);
    for _ in 0..w {
        row.extend_from_slice(&rgba);
    }
    let mut raw = Vec::with_capacity((h as usize) * row.len());
    for _ in 0..h {
        raw.extend_from_slice(&row);
    }
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::new(6));
    enc.write_all(&raw).expect("zlib");
    let idat = enc.finish().expect("finish");
    let mut out = Vec::new();
    out.extend_from_slice(&PNG_SIG);
    png_push_chunk(&mut out, b"IHDR", &ihdr);
    png_push_chunk(&mut out, b"IDAT", &idat);
    png_push_chunk(&mut out, b"IEND", &[]);
    out
}

fn make_cgbi_png(w: u32, h: u32, bgra_premul: [u8; 4]) -> Vec<u8> {
    let cgbi = [0x50u8, 0x00, 0x20, 0x06];
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    let mut raw_row = Vec::with_capacity((w as usize) * 4);
    for _ in 0..w {
        raw_row.extend_from_slice(&bgra_premul);
    }
    let mut filt_row = Vec::with_capacity(1 + raw_row.len());
    filt_row.push(1);
    for i in 0..raw_row.len() {
        let left = if i >= 4 { raw_row[i - 4] } else { 0 };
        filt_row.push(raw_row[i].wrapping_sub(left));
    }
    let mut all = Vec::with_capacity(filt_row.len() * (h as usize));
    for _ in 0..h {
        all.extend_from_slice(&filt_row);
    }
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::new(6));
    enc.write_all(&all).expect("deflate");
    let idat = enc.finish().expect("finish");
    let mut out = Vec::new();
    out.extend_from_slice(&PNG_SIG);
    png_push_chunk(&mut out, b"CgBI", &cgbi);
    png_push_chunk(&mut out, b"IHDR", &ihdr);
    png_push_chunk(&mut out, b"IDAT", &idat);
    png_push_chunk(&mut out, b"IEND", &[]);
    out
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[test]
fn help_banner_and_flags_preserved() {
    let help = usage_text();
    assert!(help.contains("Unified cross-architecture iOS launcher"));
    assert!(help.contains("--seamless"));
    assert!(help.contains("--no-seamless"));
    assert!(help.contains("--audio"));
    assert!(help.contains("--no-audio"));
    assert!(help.contains("--live-reflow"));
    assert!(help.contains("--no-live-reflow"));
    assert!(help.contains("onix-ios open <APP_NAME_OR_BUNDLE_ID>"));
    assert!(help.contains("onix-ios sync-desktop [OPTIONS]"));
    assert!(help.contains("onix-ios display-out <enable|disable|open|status>"));

    let out = run_cli(&["--help"], &[]);
    assert_eq!(out.code, 0);
    assert!(out.stdout.contains("Unified cross-architecture iOS launcher"));
}

#[test]
fn validators_and_helpers() {
    assert!(validate_crop("0,140,1206,2390").is_ok());
    assert_eq!(validate_crop("0,0,0,100").unwrap_err().code, 2);
    assert_eq!(validate_crop("bad").unwrap_err().code, 2);

    assert_eq!(validate_rotate("90").unwrap(), 90);
    assert_eq!(validate_rotate("45").unwrap_err().code, 2);

    assert_eq!(validate_curtain_bg("#1e1e2e").unwrap(), "1e1e2e");
    assert_eq!(validate_curtain_bg("nothex").unwrap_err().code, 2);

    assert!((validate_opacity("0.92").unwrap().0 - 0.92).abs() < 1e-9);
    assert_eq!(validate_opacity("0").unwrap_err().code, 2);
    assert_eq!(validate_opacity("1.5").unwrap_err().code, 2);
    assert_eq!(validate_opacity("-0.2").unwrap_err().code, 2);

    assert_eq!(
        derive_isolated_device("com.apple.Preferences"),
        "app-com-apple-preferences"
    );
    assert_eq!(derive_profile_device("Work Dev!"), "profile-work-dev");
    assert_eq!(sanitize_desktop_id("com.apple/Foo Bar"), "com.apple_Foo_Bar");
    assert_eq!(desktop_quote("simple-arg"), "simple-arg");
    assert_eq!(desktop_quote("two words"), "\"two words\"");

    assert_eq!(
        classify_open_arg("maps://?q=Seattle"),
        ("url".to_string(), "maps://?q=Seattle".to_string())
    );
    assert_eq!(
        classify_open_arg("file:///tmp/test%20doc.pdf"),
        ("file".to_string(), "/tmp/test doc.pdf".to_string())
    );
    assert_eq!(
        classify_open_arg("/tmp/local.pdf"),
        ("file".to_string(), "/tmp/local.pdf".to_string())
    );
}

#[test]
fn png_cgbi_conversion_and_ppm_codec() {
    let dir = make_temp_dir("png");
    let std_bytes = make_standard_png(4, 4, [10, 120, 250, 255]);
    let decoded = decode_or_convert_png(&std_bytes).expect("std png");
    assert_eq!(
        (decoded.width, decoded.height, decoded.converted_cgbi),
        (4, 4, false)
    );

    let cgbi_bytes = make_cgbi_png(8, 8, [16, 64, 128, 128]);
    let conv = decode_or_convert_png(&cgbi_bytes).expect("cgbi png");
    assert_eq!((conv.width, conv.height, conv.converted_cgbi), (8, 8, true));
    assert_eq!(&conv.std_bytes[12..16], b"IHDR");

    let src_png = dir.join("icon.png");
    let dst_ppm = dir.join("icon.ppm");
    fs::write(&src_png, &std_bytes).expect("write png");
    convert_png_to_ppm(&src_png, &dst_ppm).expect("convert ppm");
    let ppm = fs::read(&dst_ppm).expect("read ppm");
    assert!(ppm.starts_with(b"P6\n4 4\n255\n"));
    let pixels = &ppm[b"P6\n4 4\n255\n".len()..];
    assert_eq!(pixels.len(), 4 * 4 * 3);
    assert_eq!(&pixels[0..3], &[10, 120, 250]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn seamless_defaults_and_cross_arch_dry_run() {
    let dir = make_temp_dir("dryrun");
    let rt = dir.join("run");
    let data = dir.join("data");
    let xdg = dir.join("xdg");
    let cache = dir.join("cache");
    let home = dir.join("home");
    for d in [&rt, &data, &xdg, &cache, &home] {
        fs::create_dir_all(d).expect("mkdir");
    }
    let mock_x86sim = dir.join("mock-x86sim");
    write_executable(&mock_x86sim, "#!/bin/sh\nexit 0\n");

    let base_env = [
        ("HOME", home.to_str().unwrap()),
        ("XDG_RUNTIME_DIR", rt.to_str().unwrap()),
        ("X86SIM_DATA", data.to_str().unwrap()),
        ("XDG_DATA_HOME", xdg.to_str().unwrap()),
        ("XDG_CACHE_HOME", cache.to_str().unwrap()),
        ("WAYLAND_DISPLAY", "wayland-1"),
        ("DISPLAY", ""),
    ];

    // 1. Default app launch (`open Settings --dry-run`) is seamless ON, auto_orientation OFF, audio ON
    let mut env_x86 = base_env.to_vec();
    env_x86.push(("ONIX_IOS_ARCH", "x86_64"));
    env_x86.push(("ONIX_IOS_X86SIM_BIN", mock_x86sim.to_str().unwrap()));
    let out = run_cli(&["open", "Settings", "--dry-run"], &env_x86);
    assert_eq!(out.code, 0, "err: {}", out.err);
    let v: Value = serde_json::from_str(&out.stdout).expect("json");
    assert_eq!(v["ok"], true);
    assert_eq!(v["action"], "dry-run");
    assert_eq!(v["backend"], "x86sim");
    assert_eq!(v["seamless"], true);
    assert_eq!(v["wayland_native"], true);
    assert_eq!(v["auto_orientation"], false);
    assert_eq!(v["audio_bridge_enabled"], true);
    assert_eq!(v["app"], "com.apple.Preferences");
    assert_eq!(v["app_id"], "dev.onixos.ios.com.apple.Preferences");
    assert_eq!(v["decoration"], "ssd");
    assert_eq!(v["auto_close_on_exit"], true);

    // 2. --no-seamless disables seamless & audio default
    let out2 = run_cli(&["open", "Settings", "--no-seamless", "--dry-run"], &env_x86);
    assert_eq!(out2.code, 0);
    let v2: Value = serde_json::from_str(&out2.stdout).expect("json");
    assert_eq!(v2["seamless"], false);
    assert_eq!(v2["wayland_native"], false);
    assert_eq!(v2["audio_bridge_enabled"], false);
    assert_eq!(v2["app_id"], "com.apple.Preferences");

    // 3. ONIX_IOS_SEAMLESS=0 disables seamless
    let mut env_noseam = env_x86.clone();
    env_noseam.push(("ONIX_IOS_SEAMLESS", "0"));
    let out3 = run_cli(&["open", "Settings", "--dry-run"], &env_noseam);
    let v3: Value = serde_json::from_str(&out3.stdout).expect("json");
    assert_eq!(v3["seamless"], false);

    // 4. Cross-arch ONIX_IOS_ARCH=aarch64 defaults to vphone
    let mut env_arm = base_env.to_vec();
    env_arm.push(("ONIX_IOS_ARCH", "aarch64"));
    let out4 = run_cli(&["--backend", "auto", "--dry-run"], &env_arm);
    assert_eq!(out4.code, 0);
    let v4: Value = serde_json::from_str(&out4.stdout).expect("json");
    assert_eq!(v4["backend"], "vphone");
    assert_eq!(v4["arch"], "aarch64");
    assert_eq!(v4["seamless"], false);

    // 5. remote-mac via --remote-host
    let out5 = run_cli(
        &["open", "Safari", "--remote-host", "cproof-brittonr", "--dry-run"],
        &env_arm,
    );
    assert_eq!(out5.code, 0);
    let v5: Value = serde_json::from_str(&out5.stdout).expect("json");
    assert_eq!(v5["backend"], "remote-mac");
    assert_eq!(v5["remote_host"], "cproof-brittonr");
    assert_eq!(v5["app"], "com.apple.mobilesafari");
    assert_eq!(v5["app_id"], "dev.onixos.ios.com.apple.mobilesafari");
    assert_eq!(v5["title"], "Safari");

    // 6. --landscape --iphone swaps 430x932 -> 932x430
    let out6 = run_cli(&["--landscape", "--iphone", "--dry-run"], &env_x86);
    let v6: Value = serde_json::from_str(&out6.stdout).expect("json");
    assert_eq!(v6["width"], 932);
    assert_eq!(v6["height"], 430);
    assert_eq!(v6["rotate"], 90);

    // 7. --kiosk without --app exits with code 2
    let out7 = run_cli(&["--kiosk", "--dry-run"], &env_x86);
    assert_eq!(out7.code, 2);

    // 8. --serve-kiosk dry-run disables seamless auto-default
    let out8 = run_cli(
        &[
            "--bundle-id",
            "com.apple.Preferences",
            "--kiosk=refocus",
            "--serve-kiosk",
            "--dry-run",
        ],
        &env_x86,
    );
    assert_eq!(out8.code, 0);
    let v8: Value = serde_json::from_str(&out8.stdout).expect("json");
    assert_eq!(v8["mode"], "serve-kiosk");
    assert_eq!(v8["seamless"], false);
    assert_eq!(v8["app_id"], "com.apple.Preferences");
    assert_eq!(v8["kiosk"], "refocus");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stale_reflow_shim_gate_and_auto_attach() {
    let dir = make_temp_dir("reflow");
    let rt = dir.join("run");
    let data = dir.join("data");
    fs::create_dir_all(&rt).expect("mkdir");
    fs::create_dir_all(&data).expect("mkdir");

    let shim_file = dir.join("libonix_display_reflow.dylib");
    fs::write(&shim_file, b"fake-dylib").expect("write shim");
    let sock_path = rt.join("x86sim-a64-onix-ipad-simfb-ctrl.sock");
    let _listener = UnixListener::bind(&sock_path).expect("bind simfb-ctrl.sock");
    let marker_path = rt.join("onix-ios-onix-ipad.reflow-shim");

    let envs = [
        ("XDG_RUNTIME_DIR", rt.to_str().unwrap()),
        ("X86SIM_DATA", data.to_str().unwrap()),
        ("WAYLAND_DISPLAY", "wayland-1"),
        ("ONIX_IOS_DISPLAY_REFLOW_SHIM", shim_file.to_str().unwrap()),
    ];

    // Without marker -> must NOT auto-attach
    let out1 = run_cli(&["open", "com.apple.Preferences", "--seamless", "--dry-run"], &envs);
    let v1: Value = serde_json::from_str(&out1.stdout).expect("json");
    assert_eq!(v1["live_reflow"], true);
    assert!(v1["display_ctl_sock"].is_null());

    // Stale marker -> must NOT auto-attach
    fs::write(&marker_path, "/old/path/libonix_display_reflow.dylib\n").expect("write stale");
    let out_stale = run_cli(&["open", "com.apple.Preferences", "--seamless", "--dry-run"], &envs);
    let v_stale: Value = serde_json::from_str(&out_stale.stdout).expect("json");
    assert_eq!(v_stale["live_reflow"], true);
    assert!(v_stale["display_ctl_sock"].is_null());
    assert!(!detect_display_reflow_active(
        data.join("var/device-a64-onix-ipad").to_str().unwrap(),
        rt.to_str().unwrap(),
        "onix-ipad",
        shim_file.to_str().unwrap(),
    ));

    // Matching marker -> auto-attaches Display 0 + min_display_scale = "2"
    fs::write(&marker_path, format!("{}\n", shim_file.display())).expect("write current");
    let out2 = run_cli(&["open", "com.apple.Preferences", "--seamless", "--dry-run"], &envs);
    let v2: Value = serde_json::from_str(&out2.stdout).expect("json");
    assert_eq!(v2["live_reflow"], true);
    assert_eq!(v2["display_ctl_sock"], sock_path.to_str().unwrap());
    assert_eq!(v2["min_display_scale"], "2");

    // --no-live-reflow disables auto-attach even with matching marker
    let out3 = run_cli(
        &[
            "open",
            "com.apple.Preferences",
            "--seamless",
            "--no-live-reflow",
            "--dry-run",
        ],
        &envs,
    );
    let v3: Value = serde_json::from_str(&out3.stdout).expect("json");
    assert_eq!(v3["live_reflow"], false);
    assert!(v3["display_ctl_sock"].is_null());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sync_desktop_and_run_ipa_and_mime_handlers() {
    let dir = make_temp_dir("desktop");
    let xdg = dir.join("xdg");
    fs::create_dir_all(&xdg).expect("mkdir");

    let app_dir = dir.join("bundles/DemoReader.app");
    fs::create_dir_all(&app_dir).expect("mkdir app");
    fs::write(
        app_dir.join("AppIcon64x64.png"),
        make_cgbi_png(64, 64, [16, 64, 128, 128]),
    )
    .expect("write cgbi");

    let mut url_entry = Dictionary::new();
    url_entry.insert(
        "CFBundleURLSchemes".to_string(),
        PlistValue::Array(vec![
            PlistValue::String("myapp".to_string()),
            PlistValue::String("maps".to_string()),
        ]),
    );
    let mut doc_entry = Dictionary::new();
    doc_entry.insert(
        "LSItemContentTypes".to_string(),
        PlistValue::Array(vec![PlistValue::String("public.pdf".to_string())]),
    );
    let mut root = Dictionary::new();
    root.insert(
        "CFBundleIdentifier".to_string(),
        PlistValue::String("com.example.DemoReader".to_string()),
    );
    root.insert(
        "CFBundleDisplayName".to_string(),
        PlistValue::String("Demo Reader".to_string()),
    );
    root.insert(
        "CFBundleURLTypes".to_string(),
        PlistValue::Array(vec![PlistValue::Dictionary(url_entry)]),
    );
    root.insert(
        "CFBundleDocumentTypes".to_string(),
        PlistValue::Array(vec![PlistValue::Dictionary(doc_entry)]),
    );
    PlistValue::Dictionary(root)
        .to_file_binary(app_dir.join("Info.plist"))
        .expect("write bplist");

    let listapps_path = dir.join("listapps.json");
    let listapps = serde_json::json!({
        "com.example.DemoReader": {
            "ApplicationType": "User",
            "CFBundleDisplayName": "Demo Reader",
            "Path": format!("/Volumes/SystemRoot{}", app_dir.display()),
        }
    });
    fs::write(
        &listapps_path,
        serde_json::to_string_pretty(&listapps).unwrap(),
    )
    .expect("write listapps");

    let out_dir = dir.join("apps");
    let envs = [
        ("XDG_DATA_HOME", xdg.to_str().unwrap()),
        ("WAYLAND_DISPLAY", "wayland-1"),
    ];
    let out = run_cli(
        &[
            "sync-desktop",
            "--seamless",
            "--listapps-json",
            listapps_path.to_str().unwrap(),
            "--output-dir",
            out_dir.to_str().unwrap(),
            "--exec-bin",
            "/usr/local/bin/onix-ios",
        ],
        &envs,
    );
    assert_eq!(out.code, 0, "err: {}", out.err);
    let v: Value = serde_json::from_str(&out.stdout).expect("json");
    assert_eq!(v["ok"], true);
    assert_eq!(v["seamless"], true);
    assert_eq!(v["count"], 1);
    assert_eq!(v["apps"][0]["icon_extracted"], true);
    assert_eq!(v["apps"][0]["icon_converted_cgbi"], true);
    assert_eq!(v["apps"][0]["icon_width"], 64);
    assert_eq!(
        v["apps"][0]["startup_wm_class"],
        "dev.onixos.ios.com.example.DemoReader"
    );
    assert_eq!(
        v["apps"][0]["mime_types"],
        serde_json::json!([
            "x-scheme-handler/myapp",
            "x-scheme-handler/maps",
            "application/pdf"
        ])
    );

    let df_content = fs::read_to_string(out_dir.join("onix-ios-com.example.DemoReader.desktop"))
        .expect("read desktop");
    assert!(df_content.contains("StartupWMClass=dev.onixos.ios.com.example.DemoReader"));
    assert!(df_content.contains("X-GNOME-UsesNotifications=true"));
    assert!(df_content.contains("Exec=/usr/local/bin/onix-ios open com.example.DemoReader --seamless %u"));

    // Create synthetic .ipa and test run-ipa --dry-run
    let ipa_path = dir.join("TestApp.ipa");
    {
        let f = fs::File::create(&ipa_path).expect("create ipa");
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("Payload/TestApp.app/Info.plist", opts).unwrap();
        let mut ipa_pl = Dictionary::new();
        ipa_pl.insert(
            "CFBundleIdentifier".to_string(),
            PlistValue::String("com.example.TestApp".to_string()),
        );
        ipa_pl.insert(
            "CFBundleDisplayName".to_string(),
            PlistValue::String("Test App".to_string()),
        );
        let mut buf = Vec::new();
        PlistValue::Dictionary(ipa_pl)
            .to_writer_binary(&mut buf)
            .unwrap();
        zw.write_all(&buf).unwrap();

        zw.start_file("Payload/TestApp.app/AppIcon60x60@2x.png", opts)
            .unwrap();
        zw.write_all(&make_standard_png(8, 8, [20, 140, 240, 255]))
            .unwrap();
        zw.finish().unwrap();
    }
    let ipa_out = run_cli(&["run-ipa", ipa_path.to_str().unwrap(), "--dry-run"], &envs);
    assert_eq!(ipa_out.code, 0);
    let iv: Value = serde_json::from_str(&ipa_out.stdout).expect("ipa json");
    assert_eq!(iv["ok"], true);
    assert_eq!(iv["bundle_id"], "com.example.TestApp");
    assert_eq!(iv["name"], "Test App");
    assert_eq!(iv["icon_entry"], "Payload/TestApp.app/AppIcon60x60@2x.png");

    // install-mime-handlers
    let mime_dir = dir.join("mime");
    let mime_apps = dir.join("mime-apps");
    let mh_out = run_cli(
        &[
            "install-mime-handlers",
            "--output-dir",
            mime_apps.to_str().unwrap(),
            "--mime-dir",
            mime_dir.to_str().unwrap(),
            "--exec-bin",
            "/usr/local/bin/onix-ios",
        ],
        &envs,
    );
    assert_eq!(mh_out.code, 0);
    let mhv: Value = serde_json::from_str(&mh_out.stdout).expect("mh json");
    assert_eq!(mhv["mime_type"], "application/x-ios-app");
    assert!(mhv["exec"].as_str().unwrap().contains("run-ipa %f"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn screenshot_sfbr_and_device_commands_and_daemon_rpc() {
    let dir = make_temp_dir("device");
    let rt = dir.join("run");
    let data = dir.join("data");
    fs::create_dir_all(&rt).expect("mkdir");
    fs::create_dir_all(&data).expect("mkdir");

    // 1. Synthetic SFBR v3 ring -> capture_sfbr_screenshot with crop & rotate 90
    let ring = dir.join("synth.ring");
    let w: u32 = 100;
    let h: u32 = 200;
    let stride: u32 = (w * 4).div_ceil(64) * 64 + 64;
    let slot_bytes: u32 = stride * h;
    let total = 4096 + 3 * (slot_bytes as usize);
    let mut buf = vec![0u8; total];
    buf[0..4].copy_from_slice(b"SFBR");
    buf[4..8].copy_from_slice(&3u32.to_le_bytes());
    buf[8..12].copy_from_slice(&3u32.to_le_bytes());
    buf[12..16].copy_from_slice(&slot_bytes.to_le_bytes());
    buf[32..40].copy_from_slice(&7u64.to_le_bytes());
    buf[40..44].copy_from_slice(&0u32.to_le_bytes());
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    buf[64..72].copy_from_slice(&7u64.to_le_bytes());
    buf[72..80].copy_from_slice(&now_ns.to_le_bytes());
    buf[80..84].copy_from_slice(&w.to_le_bytes());
    buf[84..88].copy_from_slice(&h.to_le_bytes());
    buf[88..92].copy_from_slice(&stride.to_le_bytes());
    for y in 0..(h as usize) {
        let base = 4096 + y * (stride as usize);
        for x in 0..(w as usize) {
            buf[base + x * 4..base + x * 4 + 4].copy_from_slice(&[0x10, 0x80, 0xF0, 0xFF]);
        }
    }
    fs::write(&ring, &buf).expect("write ring");

    let out_png = dir.join("captured.png");
    let cap = capture_sfbr_screenshot(&ring, &out_png, false, Some("10,20,40,80"), 90)
        .expect("capture");
    assert_eq!((cap.width, cap.height, cap.seq), (80, 40, 7));
    let decoded = decode_or_convert_png(&fs::read(&out_png).unwrap()).expect("valid png");
    assert_eq!((decoded.width, decoded.height), (80, 40));

    // 2. location, theme, push, palette, display-out dry-runs
    let envs = [
        ("XDG_RUNTIME_DIR", rt.to_str().unwrap()),
        ("X86SIM_DATA", data.to_str().unwrap()),
    ];
    let loc_out = run_cli(&["location", "37.7749", "-122.4194", "--dry-run"], &envs);
    assert_eq!(loc_out.code, 0);
    let lv: Value = serde_json::from_str(&loc_out.stdout).unwrap();
    assert_eq!(lv["lat"], 37.7749);
    assert_eq!(lv["lon"], -122.4194);

    let push_out = run_cli(
        &[
            "push",
            "com.example.App",
            "--title",
            "Hi",
            "--body",
            "Test",
            "--badge",
            "5",
            "--dry-run",
        ],
        &envs,
    );
    assert_eq!(push_out.code, 0);
    let pv: Value = serde_json::from_str(&push_out.stdout).unwrap();
    assert_eq!(pv["payload"]["Simulator Target Bundle"], "com.example.App");
    assert_eq!(pv["payload"]["aps"]["badge"], 5);

    let pal_out = run_cli(&["palette", "--list-actions"], &envs);
    assert_eq!(pal_out.code, 0);
    let palv: Value = serde_json::from_str(&pal_out.stdout).unwrap();
    assert_eq!(palv.as_array().unwrap().len(), 11);

    let cap_plist = dir.join("capabilities.plist");
    let dout = run_cli(
        &[
            "display-out",
            "enable",
            "--size",
            "2560x1440",
            "--scale",
            "2",
            "--capabilities",
            cap_plist.to_str().unwrap(),
        ],
        &envs,
    );
    assert_eq!(dout.code, 0);
    assert!(cap_plist.is_file());
    let dst = run_cli(
        &[
            "display-out",
            "status",
            "--capabilities",
            cap_plist.to_str().unwrap(),
        ],
        &envs,
    );
    let dsv: Value = serde_json::from_str(&dst.stdout).unwrap();
    assert_eq!(dsv["enabled"], true);

    // 3. Live mock onix-iosd set-frontmost RPC + audio sidecar clean SIGTERM stop
    let daemon_sock = rt.join("onix-iosd.sock");
    let listener = UnixListener::bind(&daemon_sock).expect("bind daemon");
    let daemon_handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut s = String::new();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut b = [0u8; 4096];
        if let Ok(n) = stream.read(&mut b) {
            s = String::from_utf8_lossy(&b[..n]).trim().to_string();
        }
        let _ = stream.write_all(b"{\"ok\":true}\n");
        s
    });

    let tap_dir = data.join("var/run-a64-onix-ipad");
    fs::create_dir_all(&tap_dir).unwrap();
    let tap_sock = tap_dir.join("simaudio-tap.sock");
    let _tap_listener = UnixListener::bind(&tap_sock).expect("bind tap");

    let mock_hw = dir.join("mock-hw-bridge");
    let audio_stopped = dir.join("audio.stopped");
    let audio_argv = dir.join("audio.argv");
    write_executable(
        &mock_hw,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" > \"{}\"\ntrap 'echo STOPPED > \"{}\"; exit 0' TERM INT\nwhile true; do sleep 0.05; done\n",
            audio_argv.display(),
            audio_stopped.display()
        ),
    );
    let mock_launch = dir.join("mock-launch");
    let forwarded = dir.join("forwarded.txt");
    write_executable(
        &mock_launch,
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then echo '--wayland-native --seamless --app-bundle-id --frontmost-file --decoration --auto-close-on-exit --native-cursor-shape --primary-selection --drop-dir --activation-token'; exit 0; fi\nsleep 0.15\nprintf '%s\\n' \"$@\" > \"{}\"\nexit 0\n",
            forwarded.display()
        ),
    );

    let live_out = run_cli(
        &["open", "Settings", "--remote-host", "mock-mac", "--seamless"],
        &[
            ("XDG_RUNTIME_DIR", rt.to_str().unwrap()),
            ("X86SIM_DATA", data.to_str().unwrap()),
            ("ONIX_IOS_LAUNCH_BIN", mock_launch.to_str().unwrap()),
            ("ONIX_IOS_HW_BRIDGE_BIN", mock_hw.to_str().unwrap()),
            ("XDG_ACTIVATION_TOKEN", "live-tok-7"),
        ],
    );
    assert_eq!(live_out.code, 0, "err: {}", live_out.err);
    let rpc_msg = daemon_handle.join().expect("daemon join");
    let rpc_v: Value = serde_json::from_str(&rpc_msg).expect("rpc json");
    assert_eq!(rpc_v["cmd"], "set-frontmost");
    assert_eq!(rpc_v["device"], "onix-ipad");
    assert_eq!(rpc_v["bundle_id"], "com.apple.Preferences");

    assert_eq!(
        fs::read_to_string(&audio_stopped).unwrap().trim(),
        "STOPPED"
    );
    assert_eq!(
        fs::read_to_string(&audio_argv).unwrap().trim(),
        format!(
            "audio-bridge --tap-sock {} --app Settings",
            tap_sock.display()
        )
    );
    let fwd = fs::read_to_string(&forwarded).unwrap();
    assert!(fwd.contains("--seamless"));
    assert!(fwd.contains("dev.onixos.ios.com.apple.Preferences"));
    assert!(fwd.contains("live-tok-7"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn parse_launch_args_in_process_sanity() {
    let _lock = ENV_LOCK.lock().expect("env lock");
    let _guard = EnvGuard::apply(&[("WAYLAND_DISPLAY", "wayland-1")]);
    let cfg = EnvConfig::from_env("/usr/local/bin/onix-ios".to_string());
    let args: Vec<String> = vec![
        "--app".into(),
        "com.apple.Preferences".into(),
        "--profile".into(),
        "work".into(),
        "--borderless".into(),
        "--opacity".into(),
        "0.92".into(),
        "--dry-run".into(),
    ];
    let ParseOutcome::Ready(state) = parse_launch_args(&cfg, &args).expect("parse") else {
        panic!("expected Ready");
    };
    assert_eq!(state.dev_slug, "profile-work");
    assert_eq!(state.title, "com.apple.Preferences [work]");
    assert!(state.borderless);
    assert!(state.seamless);
    assert_eq!(state.app_id, "dev.onixos.ios.com.apple.Preferences");
}

fn write_mock_script(path: &Path, body: &str) {
    fs::write(path, body).expect("write mock script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod mock script");
}

#[test]
fn handle_drop_and_install_desktop_and_build_app() {
    let dir = make_temp_dir("drop-desktop-build");
    let data = dir.join("data");
    let mock_container = dir.join("container");
    let mock_log = dir.join("x86sim.log");
    fs::create_dir_all(&data).expect("mkdir");
    fs::create_dir_all(&mock_container).expect("mkdir");

    let mock_x86sim = dir.join("mock-x86sim.sh");
    write_mock_script(
        &mock_x86sim,
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nif [ \"$4\" = \"get_app_container\" ]; then\n  echo '{}'\nfi\nexit 0\n",
            mock_log.display(),
            mock_container.display()
        ),
    );

    let photo = dir.join("sample photo.png");
    let pdf = dir.join("Quarterly Report.pdf");
    fs::write(&photo, make_standard_png(4, 4, [10, 20, 30, 255])).expect("write photo");
    fs::write(&pdf, b"%PDF-1.4\n").expect("write pdf");

    let x86_s = mock_x86sim.to_string_lossy().into_owned();
    let data_s = data.to_string_lossy().into_owned();
    let base_env = [
        ("X86SIM_DATA", data_s.as_str()),
        ("ONIX_IOS_X86SIM_BIN", x86_s.as_str()),
    ];

    // 1a. handle-drop dry-run media
    let d1 = run_cli(
        &[
            "handle-drop",
            "--device",
            "onix-ipad",
            "--dry-run",
            &photo.to_string_lossy(),
        ],
        &base_env,
    );
    assert_eq!(d1.code, 0, "err: {}", d1.err);
    let d1v: Value = serde_json::from_str(&d1.stdout).expect("d1 json");
    assert_eq!(d1v["route"], "media");
    assert_eq!(d1v["dry_run"], true);

    // 1b. handle-drop live media -> addmedia
    let d2 = run_cli(
        &[
            "handle-drop",
            "--device",
            "onix-ipad",
            &photo.to_string_lossy(),
        ],
        &base_env,
    );
    assert_eq!(d2.code, 0, "err: {}", d2.err);
    let log_text = fs::read_to_string(&mock_log).expect("read log");
    assert!(log_text.contains("x86sim --phone onix-ipad addmedia"));

    // 1c. handle-drop live .pdf with --app -> app-documents
    let d3 = run_cli(
        &[
            "handle-drop",
            "--device",
            "onix-ipad",
            "--app",
            "com.example.Notes",
            &pdf.to_string_lossy(),
        ],
        &base_env,
    );
    assert_eq!(d3.code, 0, "err: {}", d3.err);
    let d3v: Value = serde_json::from_str(&d3.stdout).expect("d3 json");
    assert_eq!(d3v["route"], "app-documents");
    assert!(mock_container.join("Documents/Quarterly Report.pdf").is_file());

    // 1d. handle-drop live .pdf without --app -> downloads-fallback
    let d4 = run_cli(
        &[
            "handle-drop",
            "--device",
            "onix-ipad",
            &pdf.to_string_lossy(),
        ],
        &base_env,
    );
    assert_eq!(d4.code, 0, "err: {}", d4.err);
    let d4v: Value = serde_json::from_str(&d4.stdout).expect("d4 json");
    assert_eq!(d4v["route"], "downloads-fallback");
    assert!(
        data.join("var/device-a64-onix-ipad/data/Media/Downloads/Quarterly Report.pdf")
            .is_file()
    );

    // 2. install-desktop (seamless + profile + WM flags + mime-types + validation)
    let apps_dir = dir.join("desktop-out");
    let id1 = run_cli(
        &[
            "install-desktop",
            "--app",
            "com.example.Notes",
            "--name",
            "Notes",
            "--seamless",
            "--profile",
            "work",
            "--borderless",
            "--always-on-top",
            "--opacity",
            "0.95",
            "--mime-types",
            "application/pdf;text/plain;",
            "--output-dir",
            &apps_dir.to_string_lossy(),
            "--exec-bin",
            "/usr/local/bin/onix-ios",
        ],
        &base_env,
    );
    assert_eq!(id1.code, 0, "err: {}", id1.err);
    let id1v: Value = serde_json::from_str(&id1.stdout).expect("id1 json");
    let desktop_path = PathBuf::from(id1v["desktop_file"].as_str().expect("desktop_file"));
    assert!(desktop_path.is_file());
    let desktop_txt = fs::read_to_string(&desktop_path).expect("read desktop");
    assert!(desktop_txt.contains("StartupWMClass=dev.onixos.ios.com.example.Notes"));
    assert!(desktop_txt.contains("--profile work"));
    assert!(desktop_txt.contains("--borderless"));
    assert!(desktop_txt.contains("--always-on-top"));
    assert!(desktop_txt.contains("--opacity 0.95"));
    assert!(desktop_txt.contains("MimeType=application/pdf;text/plain;"));

    let id_bad = run_cli(&["install-desktop", "--name", "NoBundleId"], &base_env);
    assert_eq!(id_bad.code, 2);

    // 3. build-app --dry-run (git URL + release + run + landscape)
    let b1 = run_cli(
        &[
            "build-app",
            "https://example.com/demo-ios-app.git",
            "--scheme",
            "DemoApp",
            "--configuration",
            "release",
            "--run",
            "--landscape",
            "--dry-run",
        ],
        &base_env,
    );
    assert_eq!(b1.code, 0, "err: {}", b1.err);
    let b1v: Value = serde_json::from_str(&b1.stdout).expect("b1 json");
    assert_eq!(b1v["ok"], true);
    assert_eq!(b1v["action"], "build-app");
    assert_eq!(b1v["source_type"], "git");
    assert_eq!(b1v["configuration"], "release");
    assert_eq!(b1v["run"], true);
    assert_eq!(b1v["landscape"], true);
    let build_cmd = b1v["build_command"].as_array().expect("build_command array");
    assert!(build_cmd.iter().any(|v| v == "--release"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn faceid_hinge_theme_mcp_and_resolve_app() {
    let dir = make_temp_dir("cmds-extra");
    let data = dir.join("data");
    let dev_data = data.join("var/device-a64-onix-ipad/data");
    fs::create_dir_all(&dev_data).expect("mkdir");
    let data_s = data.to_string_lossy().into_owned();

    // 1. Live mock simhid.sock for faceid match
    let hid_sock = dev_data.join("simhid.sock");
    let listener = UnixListener::bind(&hid_sock).expect("bind simhid");
    let hid_thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut s = String::new();
        let _ = stream.read_to_string(&mut s);
        s
    });

    let f_live = run_cli(&["faceid", "match"], &[("X86SIM_DATA", data_s.as_str())]);
    assert_eq!(f_live.code, 0, "err: {}", f_live.err);
    let fv: Value = serde_json::from_str(&f_live.stdout).expect("faceid json");
    assert_eq!(fv["dry_run"], false);
    assert_eq!(fv["command"], "biometric match face");
    assert_eq!(hid_thread.join().expect("hid join").trim(), "biometric match face");

    let f_bad = run_cli(&["faceid", "bogus"], &[("X86SIM_DATA", data_s.as_str())]);
    assert_eq!(f_bad.code, 2);

    // 2. fold / unfold / hinge --dry-run + validation
    let h1 = run_cli(&["fold", "--dry-run"], &[]);
    assert_eq!(h1.code, 0, "err: {}", h1.err);
    let h1v: Value = serde_json::from_str(&h1.stdout).expect("fold json");
    assert_eq!(h1v["degrees"], 0);

    let h2 = run_cli(&["unfold", "--dry-run"], &[]);
    assert_eq!(h2.code, 0, "err: {}", h2.err);
    let h2v: Value = serde_json::from_str(&h2.stdout).expect("unfold json");
    assert_eq!(h2v["degrees"], 180);

    let h3 = run_cli(&["hinge", "120", "--dry-run"], &[]);
    assert_eq!(h3.code, 0, "err: {}", h3.err);
    let h3v: Value = serde_json::from_str(&h3.stdout).expect("hinge json");
    assert_eq!(h3v["degrees"], 120);

    let h_bad = run_cli(&["hinge", "240", "--dry-run"], &[]);
    assert_eq!(h_bad.code, 2);

    // 3. theme dark/light/invalid
    let t1 = run_cli(&["theme", "dark", "--dry-run"], &[]);
    assert_eq!(t1.code, 0, "err: {}", t1.err);
    let t1v: Value = serde_json::from_str(&t1.stdout).expect("theme json");
    assert_eq!(t1v["theme"], "dark");
    assert_eq!(run_cli(&["theme", "sepia", "--dry-run"], &[]).code, 2);

    // 4. mcp --backend semantic / darwin-ctl / x86sim --dry-run
    let m1 = run_cli(&["mcp", "--backend", "semantic", "--dry-run"], &[]);
    assert_eq!(m1.code, 0, "err: {}", m1.err);
    let m1v: Value = serde_json::from_str(&m1.stdout).expect("mcp semantic json");
    assert_eq!(m1v["resolved_backend"], "semantic");

    let m2 = run_cli(&["mcp", "--backend", "darwin-ctl", "--dry-run"], &[]);
    assert_eq!(m2.code, 0, "err: {}", m2.err);
    let m2v: Value = serde_json::from_str(&m2.stdout).expect("mcp darwin-ctl json");
    assert_eq!(m2v["resolved_backend"], "darwin-ctl");

    // 5. resolve-app builtin + listapps-json + unknown exit 1
    let r1 = run_cli(&["resolve-app", "Safari"], &[]);
    assert_eq!(r1.code, 0, "err: {}", r1.err);
    let r1v: Value = serde_json::from_str(&r1.stdout).expect("resolve-app json");
    assert_eq!(r1v["bundle_id"], "com.apple.mobilesafari");

    let listapps = dir.join("listapps.json");
    fs::write(
        &listapps,
        r#"{"com.example.Widget":{"CFBundleDisplayName":"Super Widget","ApplicationType":"User"}}"#,
    )
    .expect("write listapps");
    let r2 = run_cli(
        &[
            "resolve-app",
            "Super Widget",
            "--listapps-json",
            &listapps.to_string_lossy(),
        ],
        &[],
    );
    assert_eq!(r2.code, 0, "err: {}", r2.err);
    let r2v: Value = serde_json::from_str(&r2.stdout).expect("r2 json");
    assert_eq!(r2v["bundle_id"], "com.example.Widget");

    let r_miss = run_cli(
        &[
            "resolve-app",
            "TotallyNonexistentAppXYZ",
            "--listapps-json",
            &listapps.to_string_lossy(),
        ],
        &[],
    );
    assert_eq!(r_miss.code, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn live_x86sim_stale_reflow_shim_restart_and_splash_ppm_and_daemon_lifecycle() {
    let dir = make_temp_dir("live-x86sim");
    let rt = dir.join("run");
    let data = dir.join("data");
    let xdg_data = dir.join("xdg-data");
    let dev_dir = data.join("var/device-a64-onix-ipad");
    fs::create_dir_all(&rt).expect("mkdir rt");
    fs::create_dir_all(data.join("runtimes/ios-26/RuntimeRoot")).expect("mkdir rtroot");
    fs::create_dir_all(dev_dir.join("data/tmp")).expect("mkdir dev");
    fs::create_dir_all(&xdg_data).expect("mkdir xdg");

    // Pre-create ring file so wait_for_ring succeeds immediately
    let ring_path = rt.join("x86sim-a64-onix-ipad-simfb.ring");
    fs::write(&ring_path, b"SFBR-MOCK-RING").expect("write ring");

    // Current reflow shim + stale marker on disk -> must trigger stop + restart with X86SIM_INSERT
    let cur_shim = dir.join("libonix_display_reflow.dylib");
    fs::write(&cur_shim, b"mock-dylib").expect("write shim");
    let marker = rt.join("onix-ios-onix-ipad.reflow-shim");
    fs::write(&marker, "/old/stale/libonix_display_reflow.dylib\n").expect("write stale marker");

    // Splash PNG icon in hicolor directory -> must be auto-converted to PPM and passed to launch
    let icon_dir = xdg_data.join("icons/hicolor/256x256/apps");
    fs::create_dir_all(&icon_dir).expect("mkdir icon_dir");
    fs::write(
        icon_dir.join("onix-ios-com.apple.Preferences.png"),
        make_standard_png(8, 8, [64, 128, 255, 255]),
    )
    .expect("write png icon");

    // Mock x86sim script logging calls and X86SIM_INSERT env
    let x86_log = dir.join("x86sim.log");
    let mock_x86sim = dir.join("mock-x86sim.sh");
    write_mock_script(
        &mock_x86sim,
        &format!(
            "#!/bin/sh\necho \"INSERT=${{X86SIM_INSERT:-}} ARGS=$*\" >> '{}'\nexit 0\n",
            x86_log.display()
        ),
    );

    // Mock onix-ios-launch capturing argv + PULSE_PROP env (also answers --help for flag probing)
    let launch_log = dir.join("launch.log");
    let mock_launch = dir.join("mock-launch.sh");
    write_mock_script(
        &mock_launch,
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then\n  echo '--sfbr-ring --seamless --wayland-native --splash-icon --splash-text --icon-file --trim-chrome --app-bundle-id --frontmost-file --decoration --drop-dir --auto-close-on-exit --native-cursor-shape --primary-selection'\n  exit 0\nfi\necho \"PULSE=${{PULSE_PROP:-}}\" > '{}'\necho \"ARGS=$*\" >> '{}'\nexit 0\n",
            launch_log.display(),
            launch_log.display()
        ),
    );

    // Live mock onix-iosd accepting acquire, set-frontmost, release
    let daemon_sock = rt.join("onix-iosd.sock");
    let daemon_listener = UnixListener::bind(&daemon_sock).expect("bind daemon");
    let daemon_thread = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        let mut cmds = Vec::new();
        for _ in 0..3 {
            let Ok((s, _)) = daemon_listener.accept() else {
                break;
            };
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let mut line = String::new();
            let mut reader = BufReader::new(&s);
            let _ = reader.read_line(&mut line);
            let mut writer = &s;
            let _ = writer.write_all(b"{\"ok\":true,\"device\":\"onix-ipad\"}\n");
            let _ = writer.flush();
            if let Ok(v) = serde_json::from_str::<Value>(line.trim())
                && let Some(c) = v.get("cmd").and_then(Value::as_str)
            {
                cmds.push(c.to_string());
            }
        }
        cmds
    });

    let rt_s = rt.to_string_lossy().into_owned();
    let data_s = data.to_string_lossy().into_owned();
    let xdg_s = xdg_data.to_string_lossy().into_owned();
    let shim_s = cur_shim.to_string_lossy().into_owned();
    let x86_s = mock_x86sim.to_string_lossy().into_owned();
    let launch_s = mock_launch.to_string_lossy().into_owned();
    let dsock_s = daemon_sock.to_string_lossy().into_owned();

    let out = run_cli(
        &[
            "--isolated",
            "--app",
            "com.apple.Preferences",
            "--title",
            "Settings",
            "--seamless",
            "--no-audio",
            "--no-clipboard-sync",
            "--app-wait",
            "0",
            "--wait",
            "1",
        ],
        &[
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("XDG_RUNTIME_DIR", &rt_s),
            ("X86SIM_DATA", &data_s),
            ("XDG_DATA_HOME", &xdg_s),
            ("ONIX_IOS_ARCH", "x86_64"),
            ("ONIX_IOS_DISPLAY_REFLOW_SHIM", &shim_s),
            ("ONIX_IOS_X86SIM_BIN", &x86_s),
            ("ONIX_IOS_LAUNCH_BIN", &launch_s),
            ("ONIX_IOSD_SOCK", &dsock_s),
        ],
    );
    assert_eq!(out.code, 0, "err: {}", out.err);

    // Verify stale reflow shim triggered stop + start with X86SIM_INSERT and updated marker
    let xlog = fs::read_to_string(&x86_log).expect("read x86 log");
    assert!(xlog.contains("ARGS=x86sim stop onix-ipad"), "xlog:\n{xlog}");
    assert!(
        xlog.contains(&format!("INSERT={shim_s} ARGS=x86sim start onix-ipad")),
        "xlog:\n{xlog}"
    );
    assert_eq!(fs::read_to_string(&marker).unwrap().trim(), shim_s);

    // Verify launch received PULSE_PROP, --seamless, --splash-icon *.ppm, and --icon-file *.ppm
    let llog = fs::read_to_string(&launch_log).expect("read launch log");
    assert!(
        llog.contains("PULSE=application.name=\"Settings (iPad)\""),
        "llog:\n{llog}"
    );
    assert!(llog.contains("--seamless"), "llog:\n{llog}");
    assert!(llog.contains("--splash-icon "), "llog:\n{llog}");
    assert!(llog.contains(".ppm"), "llog:\n{llog}");

    // Verify daemon lifecycle RPCs (acquire -> set-frontmost -> release)
    let cmds = daemon_thread.join().expect("daemon thread");
    assert!(cmds.contains(&"acquire".to_string()), "cmds: {cmds:?}");
    assert!(cmds.contains(&"set-frontmost".to_string()), "cmds: {cmds:?}");
    assert!(cmds.contains(&"release".to_string()), "cmds: {cmds:?}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn regression_simfb_ctrl_fallback_reflow_plist_headless_serve_and_runtime_env() {
    let dir = make_temp_dir("reg-simfb-headless");
    let (custom_rt, fallback_rt, dev_dir) = (dir.join("rt"), dir.join("fb"), dir.join("dev"));
    for d in [&custom_rt, &fallback_rt, &dev_dir.join("data/var/run")] {
        fs::create_dir_all(d).unwrap();
    }
    let (crt, fbrt) = (custom_rt.to_str().unwrap(), fallback_rt.to_str().unwrap());

    // Bug #1: simfb-ctrl.sock fallback when custom runtime_dir lacks socket & data_root is non-temp
    let fb_sock = fallback_rt.join("x86sim-a64-onix-ipad-simfb-ctrl.sock");
    let _fb_l = UnixListener::bind(&fb_sock).unwrap();
    assert_eq!(
        resolve_simfb_ctrl_sock_with_fallback(crt, "onix-ipad", "/home/t/.local/share/x86sim", fbrt),
        fb_sock.to_str().unwrap()
    );
    assert!(resolve_simfb_ctrl_sock_with_fallback(crt, "onix-ipad", "/tmp/fake", fbrt).starts_with(crt));
    let pri_sock = custom_rt.join("x86sim-a64-onix-ipad-simfb-ctrl.sock");
    let _pri_l = UnixListener::bind(&pri_sock).unwrap();
    assert_eq!(
        resolve_simfb_ctrl_sock_with_fallback(crt, "onix-ipad", "/home/t/.local/share/x86sim", fbrt),
        pri_sock.to_str().unwrap()
    );

    // Bug #5: launchd_bootstrap.plist without shim overrides stale matching .reflow-shim marker
    let shim = "/nix/store/cur/libonix_display_reflow.dylib";
    fs::write(custom_rt.join("onix-ios-onix-ipad.reflow-shim"), format!("{shim}\n")).unwrap();
    let boot_plist = dev_dir.join("data/var/run/launchd_bootstrap.plist");
    fs::write(&boot_plist, "<plist><dict></dict></plist>").unwrap();
    assert!(!detect_display_reflow_active(dev_dir.to_str().unwrap(), crt, "onix-ipad", shim));
    fs::write(&boot_plist, format!("<plist><string>{shim}</string></plist>")).unwrap();
    assert!(detect_display_reflow_active(dev_dir.to_str().unwrap(), crt, "onix-ipad", shim));

    // Bug #6: Headless auto mode -> serve must NOT auto-enable seamless / wayland_native
    let headless = run_cli(&["open", "Settings", "--dry-run"], &[("XDG_RUNTIME_DIR", crt)]);
    assert_eq!(headless.code, 0, "err: {}", headless.err);
    let hv: Value = serde_json::from_str(&headless.stdout).unwrap();
    assert_eq!((&hv["mode"], &hv["seamless"], &hv["wayland_native"]), (&Value::from("serve"), &Value::from(false), &Value::from(false)));

    // Bug #7: base_child_env exports XDG_RUNTIME_DIR even when env var was unset (fallback dir)
    let _lock = ENV_LOCK.lock().unwrap();
    let _guard = EnvGuard::apply(&[("WAYLAND_DISPLAY", "wayland-1")]);
    let cfg = EnvConfig::from_env("/usr/local/bin/onix-ios".to_string());
    let ParseOutcome::Ready(mut st) = parse_launch_args(&cfg, &["--dry-run".into()]).unwrap() else {
        panic!("expected Ready");
    };
    st.runtime_dir = "/tmp/onix-ios-99999".to_string();
    assert_eq!(base_child_env(&st).get("XDG_RUNTIME_DIR").map(String::as_str), Some("/tmp/onix-ios-99999"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn regression_cleanup_guard_dynamic_resize_serve_audio_and_sigkill() {
    let dir = make_temp_dir("rc");
    let (rt, data) = (dir.join("r"), dir.join("d"));
    for d in [
        data.join("runtimes/ios-26/RuntimeRoot"),
        data.join("var/device-a64-onix-ipad/data/tmp"),
        data.join("var/run-a64-onix-ipad"),
        rt.clone(),
    ] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(rt.join("x86sim-a64-onix-ipad-simfb.ring"), b"SFBR-MOCK").unwrap();
    let ctrl_sock = rt.join("x86sim-a64-onix-ipad-simfb-ctrl.sock");
    let _ctrl_l = UnixListener::bind(&ctrl_sock).unwrap();
    let tap_sock = data.join("var/run-a64-onix-ipad/simaudio-tap.sock");
    let _tap_l = UnixListener::bind(&tap_sock).unwrap();

    let mock_x86 = dir.join("mock-x86sim.sh");
    write_mock_script(&mock_x86, "#!/bin/sh\nsleep 0.05\nexit 0\n");

    let (bridge_args_log, bridge_pid_file) = (dir.join("bridge-args.txt"), dir.join("bridge.pid"));
    let mock_bridge = dir.join("mock-bridge.sh");
    write_mock_script(
        &mock_bridge,
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then echo '--dynamic-resize --simfb-ctrl-sock'; exit 0; fi\necho \"$$\" > '{}'\nprintf '%s\\n' \"$@\" > '{}'\ntrap 'exit 0' TERM INT\nwhile true; do sleep 0.05; done\n",
            bridge_pid_file.display(),
            bridge_args_log.display(),
        ),
    );
    // Rust helper binds win_sock once mock_bridge writes its PID (no external python3 dependency)
    let win_sock = rt.join("onix-ios-onix-ipad.sock");
    let pid_watch = bridge_pid_file.clone();
    let sock_thread = thread::spawn(move || {
        for _ in 0..100 {
            if pid_watch.is_file() {
                return UnixListener::bind(&win_sock).ok();
            }
            thread::sleep(Duration::from_millis(20));
        }
        None
    });

    let daemon_sock = rt.join("onix-iosd.sock");
    let d_listener = UnixListener::bind(&daemon_sock).unwrap();
    let d_thread = thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        let mut cmds = Vec::new();
        for _ in 0..2 {
            let Ok((s, _)) = d_listener.accept() else { break };
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let mut line = String::new();
            let _ = BufReader::new(&s).read_line(&mut line);
            let _ = (&s).write_all(b"{\"ok\":true,\"device\":\"onix-ipad\"}\n");
            if let Ok(v) = serde_json::from_str::<Value>(line.trim())
                && let Some(c) = v.get("cmd").and_then(Value::as_str)
            {
                cmds.push(c.to_string());
            }
        }
        cmds
    });

    // Bugs #2 & #3: bridge gets --simfb-ctrl-sock; bad launch_bin failure cleans up bridge + daemon!
    let bad_launch = dir.join("nonexistent-launch");
    let r = run_cli(
        &[
            "--isolated", "--app", "com.apple.Preferences", "--no-seamless",
            "--via-bridge", "--dynamic-resize", "--no-audio", "--no-wait", "--no-clipboard-sync",
        ],
        &[
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("XDG_RUNTIME_DIR", rt.to_str().unwrap()),
            ("X86SIM_DATA", data.to_str().unwrap()),
            ("ONIX_IOS_ARCH", "x86_64"),
            ("ONIX_IOS_X86SIM_BIN", mock_x86.to_str().unwrap()),
            ("ONIX_IOS_BRIDGE_BIN", mock_bridge.to_str().unwrap()),
            ("ONIX_IOS_LAUNCH_BIN", bad_launch.to_str().unwrap()),
            ("ONIX_IOSD_SOCK", daemon_sock.to_str().unwrap()),
        ],
    );
    assert_ne!(r.code, 0);
    let _sock_guard = sock_thread.join().unwrap();
    let bargs = fs::read_to_string(&bridge_args_log).unwrap();
    assert!(bargs.contains("--simfb-ctrl-sock") && bargs.contains(ctrl_sock.to_str().unwrap()), "bargs:\n{bargs}");
    let bpid: i32 = fs::read_to_string(&bridge_pid_file).unwrap().trim().parse().unwrap();
    assert_ne!(unsafe { libc::kill(bpid, 0) }, 0, "surface_bridge leaked!");
    assert_eq!(d_thread.join().unwrap(), vec!["acquire", "release"]);

    // Bug #6: --serve --audio starts AudioSidecar with PULSE_PROP env and stops it cleanly
    let (hw_env_log, mock_hw) = (dir.join("hw-env.txt"), dir.join("mock-hw.sh"));
    write_mock_script(
        &mock_hw,
        &format!(
            "#!/bin/sh\necho \"PULSE=${{PULSE_PROP:-}}\" > '{}'\ntrap 'exit 0' TERM INT\nwhile true; do sleep 0.05; done\n",
            hw_env_log.display(),
        ),
    );
    let sr = run_cli(
        &["--serve", "18080", "--audio", "--no-wait"],
        &[
            ("XDG_RUNTIME_DIR", rt.to_str().unwrap()),
            ("X86SIM_DATA", data.to_str().unwrap()),
            ("ONIX_IOS_ARCH", "x86_64"),
            ("ONIX_IOS_X86SIM_BIN", mock_x86.to_str().unwrap()),
            ("ONIX_IOS_HW_BRIDGE_BIN", mock_hw.to_str().unwrap()),
        ],
    );
    assert_eq!(sr.code, 0, "err: {}", sr.err);
    assert!(fs::read_to_string(&hw_env_log).unwrap().contains("PULSE=application.name="));

    // Bug #7: terminate_and_wait_bounded escalates to SIGKILL when child ignores SIGTERM
    let mut stubborn = std::process::Command::new("/bin/sh")
        .args(["-c", "trap '' TERM; sleep 30"])
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(50));
    let t0 = std::time::Instant::now();
    assert!(terminate_and_wait_bounded(&mut stubborn, Duration::from_millis(150)).is_some());
    assert!(t0.elapsed() < Duration::from_secs(2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn regression_kiosk_debounce_cmd_palette_open_and_run_ipa() {
    let dir = make_temp_dir("reg-cli-bugs");

    // Bug #8: KioskDebounceState thresholds (3 after seen_app, 20 when unseen)
    let mut kd = KioskDebounceState::default();
    for _ in 0..19 {
        assert!(!kd.step(false, true));
    }
    assert!(kd.step(false, true));
    let mut kd2 = KioskDebounceState::default();
    assert!(!kd2.step(true, false));
    assert!(!kd2.step(false, true) && !kd2.step(false, true) && !kd2.step(false, false));
    assert!(!kd2.step(false, true) && !kd2.step(false, true) && kd2.step(false, true));

    // Bug #4 & #9: palette fallback binary non-empty, error propagation, clean JSON stdout
    let pal_dry = run_cli(&["palette", "--choose", "home", "--dry-run"], &[]);
    let pdv: Value = serde_json::from_str(&pal_dry.stdout).unwrap();
    assert!(!pdv["command"][0].as_str().unwrap().is_empty());

    let (noisy_ok, fail_bin) = (dir.join("noisy-ok.sh"), dir.join("fail.sh"));
    write_mock_script(&noisy_ok, "#!/bin/sh\necho 'NOISY STDOUT'\nexit 0\n");
    write_mock_script(&fail_bin, "#!/bin/sh\necho 'boom'\nexit 7\n");
    let env_ok = [("X86SIM_DATA", dir.to_str().unwrap()), ("ONIX_IOS_X86SIM_BIN", noisy_ok.to_str().unwrap())];
    for args in [
        &["location", "37.7", "-122.4"][..],
        &["theme", "dark"][..],
        &["push", "com.example.App", "--title", "Hi"][..],
        &["palette", "--choose", "home"][..],
    ] {
        let out = run_cli(args, &env_ok);
        assert_eq!(out.code, 0, "args={args:?} err={}", out.err);
        let parsed: Value = serde_json::from_str(&out.stdout).expect("unpolluted JSON stdout");
        assert_eq!(parsed["ok"], true);
    }
    assert_eq!(
        run_cli(&["palette", "--choose", "home"], &[("X86SIM_DATA", dir.to_str().unwrap()), ("ONIX_IOS_X86SIM_BIN", fail_bin.to_str().unwrap())]).code,
        7
    );

    // Bug #10: cmd_open --duo keeps touch input_mode & onix-duo; run-ipa parses --open-arg & --iphone
    let duo = run_cli(&["open", "Safari", "--duo", "--dry-run"], &[("WAYLAND_DISPLAY", "wayland-1")]);
    let dv: Value = serde_json::from_str(&duo.stdout).unwrap();
    assert_eq!((&dv["device"], &dv["input_mode"]), (&Value::from("onix-duo"), &Value::from("touch")));

    let ipa = dir.join("Mini.ipa");
    {
        let mut zw = zip::ZipWriter::new(fs::File::create(&ipa).unwrap());
        zw.start_file("Payload/Mini.app/Info.plist", zip::write::SimpleFileOptions::default()).unwrap();
        let mut pl = Dictionary::new();
        pl.insert("CFBundleIdentifier".into(), PlistValue::String("com.example.Mini".into()));
        let mut b = Vec::new();
        PlistValue::Dictionary(pl).to_writer_binary(&mut b).unwrap();
        zw.write_all(&b).unwrap();
        zw.finish().unwrap();
    }
    let ripa = run_cli(&["run-ipa", ipa.to_str().unwrap(), "--iphone", "--open-arg", "https://example.com", "--dry-run"], &[]);
    let rv: Value = serde_json::from_str(&ripa.stdout).unwrap();
    assert_eq!((ripa.code, &rv["device"], &rv["bundle_id"]), (0, &Value::from("onix-iphone"), &Value::from("com.example.Mini")));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn regression_png_cgbi_sfbr_xr24_and_desktop_injection() {
    let dir = make_temp_dir("reg-png-desktop");

    // Bug #11a & #11b: missing IEND rejected; CgBI color_type == 4 un-premultiplied & no PPM double-premultiply
    let mut std_png = make_standard_png(2, 2, [10, 20, 30, 255]);
    std_png.truncate(std_png.len() - 12);
    assert!(decode_or_convert_png(&std_png).is_none());

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&2u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&2u32.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 4;
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::new(6));
    enc.write_all(&[0u8, 64, 128, 64, 128, 0, 64, 128, 64, 128]).unwrap();
    let mut cgbi_ga = PNG_SIG.to_vec();
    png_push_chunk(&mut cgbi_ga, b"CgBI", &[0x50, 0, 0x20, 6]);
    png_push_chunk(&mut cgbi_ga, b"IHDR", &ihdr);
    png_push_chunk(&mut cgbi_ga, b"IDAT", &enc.finish().unwrap());
    png_push_chunk(&mut cgbi_ga, b"IEND", &[]);
    let conv = decode_or_convert_png(&cgbi_ga).expect("decode cgbi gray+alpha");
    assert!(conv.converted_cgbi);
    let (raw_p, conv_p, ppm1, ppm2) = (dir.join("r.png"), dir.join("c.png"), dir.join("1.ppm"), dir.join("2.ppm"));
    fs::write(&raw_p, &cgbi_ga).unwrap();
    fs::write(&conv_p, &conv.std_bytes).unwrap();
    convert_png_to_ppm(&raw_p, &ppm1).unwrap();
    convert_png_to_ppm(&conv_p, &ppm2).unwrap();
    let (b1, b2) = (fs::read(&ppm1).unwrap(), fs::read(&ppm2).unwrap());
    assert_eq!(b1.len(), b2.len());
    assert!(b1.iter().zip(&b2).all(|(&x, &y)| x.abs_diff(y) <= 1));
    assert!(b1[b"P6\n2 2\n255\n".len()] >= 74); // double-premultiply would yield ~43

    // Bug #11c: SFBR forces alpha=0xFF on XR24 pixels and rejects slot_need > slot_bytes
    let ring = dir.join("xr24.ring");
    let mut buf = vec![0u8; 4096 + 64];
    buf[0..4].copy_from_slice(b"SFBR");
    buf[4..8].copy_from_slice(&3u32.to_le_bytes());
    buf[8..12].copy_from_slice(&1u32.to_le_bytes());
    buf[12..16].copy_from_slice(&64u32.to_le_bytes());
    buf[32..40].copy_from_slice(&1u64.to_le_bytes());
    buf[64..72].copy_from_slice(&1u64.to_le_bytes());
    buf[80..84].copy_from_slice(&2u32.to_le_bytes());
    buf[84..88].copy_from_slice(&2u32.to_le_bytes());
    buf[88..92].copy_from_slice(&8u32.to_le_bytes());
    for i in 0..4 {
        buf[4096 + i * 4..4096 + i * 4 + 4].copy_from_slice(&[0x10, 0x80, 0xF0, 0x00]);
    }
    fs::write(&ring, &buf).unwrap();
    let out_png = dir.join("xr24.png");
    capture_sfbr_screenshot(&ring, &out_png, false, None, 0).expect("xr24 capture");
    let png_bytes = fs::read(&out_png).unwrap();
    let mut scan = Vec::new();
    flate2::read::ZlibDecoder::new(&png_bytes[8 + 25 + 8..png_bytes.len() - 16]).read_to_end(&mut scan).unwrap();
    assert_eq!(&scan[1..5], &[0xF0, 0x80, 0x10, 0xFF]);
    buf[84..88].copy_from_slice(&20u32.to_le_bytes());
    fs::write(&ring, &buf).unwrap();
    assert!(capture_sfbr_screenshot(&ring, &out_png, false, None, 0).is_err());

    // Bug #12: .desktop newline injection stripped + legacy CFBundleIconFile/Files extracted
    assert_eq!(sanitize_desktop_value("Good\nExec=evil\r\n"), "GoodExec=evil");
    let desk_dir = dir.join("desk");
    let id = run_cli(
        &[
            "install-desktop", "--app", "com.example.App", "--name", "MyApp\nExec=evil",
            "--icon", "ic\nHidden=true", "--output-dir", desk_dir.to_str().unwrap(),
            "--exec-bin", "/usr/local/bin/onix-ios",
        ],
        &[],
    );
    assert_eq!(id.code, 0, "err: {}", id.err);
    let txt = fs::read_to_string(desk_dir.join("onix-ios-com.example.App.desktop")).unwrap();
    assert!(!txt.lines().any(|l| l == "Exec=evil" || l == "Hidden=true"), "txt:\n{txt}");

    let mut legacy_pl = Dictionary::new();
    legacy_pl.insert("CFBundleIconFile".into(), PlistValue::String("Icon.png".into()));
    legacy_pl.insert("CFBundleIconFiles".into(), PlistValue::Array(vec![PlistValue::String("LegacyIcon60.png".into())]));
    let prefixes = extract_plist_icon_prefixes(&legacy_pl);
    assert!(prefixes.contains(&"Icon".to_string()) && prefixes.contains(&"LegacyIcon60".to_string()));
    let _ = fs::remove_dir_all(&dir);
}
