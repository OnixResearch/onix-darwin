// SPDX-License-Identifier: Apache-2.0

//! Unit and end-to-end protocol tests for `onix-ios-direct-exec` and
//! `onix-ios-direct-surface`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::thread;
use std::time::Duration;

use onix_darwin_core::proto::{MsgType, Transport, fnv1a_64, hash_dmabuf_fd_pixels, parse_dmabuf_meta};
use onix_darwin_core::sfbr::{SfbrCropOpts, SfbrReader};
use serde_json::{Value, json};

use crate::discovery::probe_runtime;
use crate::exec::{
    RunOptions, SmokeOptions, SurfaceRunOptions, run_direct_exec, run_with_surface,
    smoke_runtime_binary,
};
use crate::macho::{
    CPU_TYPE_ARM64, FAT_MAGIC, LC_BUILD_VERSION, LC_ENCRYPTION_INFO_64, LC_LOAD_DYLIB,
    LC_LOAD_WEAK_DYLIB, MH_DYLIB, MH_EXECUTE, MH_MAGIC_64, PLATFORM_IOSSIMULATOR,
    TIER_DIRECT_EXEC, TIER_INTERPOSE_READY, TIER_SCENE_SHIM_REQUIRED, TIER_UNSUPPORTED,
    inspect_shim_dylib, parse_macho_file, resolve_target_executable,
};
use crate::plan::{PlanOptions, build_exec_plan};
use crate::shim_build::{BuildDemoOptions, BuildShimOptions, build_demo, build_shim};
use crate::surface_client::{paint_animated_bgra, run_self_test_client};
use crate::surface_server::{FrameMode, SurfaceCliOpts, run_server};
use crate::{
    BUILD_DEMO_SCHEMA, BUILD_SHIM_SCHEMA, INSPECT_SHIM_SCHEMA, PLAN_SCHEMA, PROBE_SCHEMA,
    RUN_SCHEMA, SMOKE_SCHEMA, SURFACE_RUN_SCHEMA, TempDirGuard,
};

const CPU_TYPE_X86_64: u32 = 0x0100_0007;

fn pack_ver(maj: u32, minor: u32, patch: u32) -> u32 {
    ((maj & 0xFFFF) << 16) | ((minor & 0xFF) << 8) | (patch & 0xFF)
}

fn pad8(mut data: Vec<u8>) -> Vec<u8> {
    let rem = data.len() % 8;
    if rem != 0 {
        data.resize(data.len() + (8 - rem), 0);
    }
    data
}

fn mk_load_dylib(path: &str, cmd: u32) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&24u32.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&pack_ver(1, 0, 0).to_le_bytes());
    body.extend_from_slice(&pack_ver(1, 0, 0).to_le_bytes());
    body.extend_from_slice(path.as_bytes());
    body.push(0);
    let total_len = pad8(vec![0; 8 + body.len()]).len() as u32;
    let mut out = Vec::new();
    out.extend_from_slice(&cmd.to_le_bytes());
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&body);
    pad8(out)
}

fn build_macho(
    cputype: u32,
    filetype: u32,
    platform: u32,
    dylibs: &[&str],
    weak_dylibs: &[&str],
    cryptid: u32,
) -> Vec<u8> {
    let mut cmds: Vec<Vec<u8>> = Vec::new();
    let mut bv = Vec::new();
    for w in [
        LC_BUILD_VERSION,
        24,
        platform,
        pack_ver(18, 0, 0),
        pack_ver(18, 2, 0),
        0,
    ] {
        bv.extend_from_slice(&w.to_le_bytes());
    }
    cmds.push(bv);
    for d in dylibs {
        cmds.push(mk_load_dylib(d, LC_LOAD_DYLIB));
    }
    for wd in weak_dylibs {
        cmds.push(mk_load_dylib(wd, LC_LOAD_WEAK_DYLIB));
    }
    let mut enc = Vec::new();
    for w in [LC_ENCRYPTION_INFO_64, 24, 0x4000, 0x1000, cryptid, 0] {
        enc.extend_from_slice(&w.to_le_bytes());
    }
    cmds.push(enc);
    let blob: Vec<u8> = cmds.iter().flatten().copied().collect();
    let mut hdr = Vec::new();
    for w in [
        MH_MAGIC_64,
        cputype,
        0,
        filetype,
        cmds.len() as u32,
        blob.len() as u32,
        0x200085,
        0,
    ] {
        hdr.extend_from_slice(&w.to_le_bytes());
    }
    hdr.extend_from_slice(&blob);
    hdr
}

fn wrap_fat_single(slice_bytes: &[u8]) -> Vec<u8> {
    let slice_offset: u32 = 0x1000;
    let mut out = Vec::new();
    out.extend_from_slice(&FAT_MAGIC.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&CPU_TYPE_ARM64.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&slice_offset.to_be_bytes());
    out.extend_from_slice(&(slice_bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(&12u32.to_be_bytes());
    out.resize(slice_offset as usize, 0);
    out.extend_from_slice(slice_bytes);
    out
}

fn make_executable(path: &Path) {
    let mut perms = fs::metadata(path).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod");
}

fn setup_mock_runtime(tmp: &Path) -> (String, String, String) {
    let data_root = tmp.join("mock-data-root");
    let runtime_root = data_root
        .join("runtimes")
        .join("ios-27.2-24B8117-arm64")
        .join("RuntimeRoot");
    fs::create_dir_all(runtime_root.join("usr").join("lib")).expect("mkdir");
    fs::create_dir_all(runtime_root.join("usr").join("bin")).expect("mkdir");
    fs::create_dir_all(
        runtime_root
            .join("System")
            .join("Library")
            .join("Caches")
            .join("com.apple.dyld"),
    )
    .expect("mkdir");
    for fw in ["Foundation", "Metal", "UIKit", "QuartzCore"] {
        fs::create_dir_all(
            runtime_root
                .join("System")
                .join("Library")
                .join("Frameworks")
                .join(format!("{fw}.framework")),
        )
        .expect("mkdir");
    }
    fs::write(
        runtime_root.join("usr").join("lib").join("dyld_sim"),
        b"\xCF\xFA\xED\xFE0000",
    )
    .expect("write");
    fs::write(
        runtime_root
            .join("System")
            .join("Library")
            .join("Caches")
            .join("com.apple.dyld")
            .join("dyld_sim_shared_cache_arm64"),
        b"dyld_v1   arm64",
    )
    .expect("write");
    let mock_true = runtime_root.join("usr").join("bin").join("true");
    fs::write(
        &mock_true,
        build_macho(
            CPU_TYPE_ARM64,
            MH_EXECUTE,
            PLATFORM_IOSSIMULATOR,
            &["/usr/lib/libSystem.B.dylib"],
            &[],
            0,
        ),
    )
    .expect("write");
    make_executable(&mock_true);

    let darling_dir = data_root
        .join("app")
        .join("0.9.0")
        .join("darling-userns")
        .join("bin");
    fs::create_dir_all(&darling_dir).expect("mkdir");
    let mock_darling = darling_dir.join("darling");
    fs::write(
        &mock_darling,
        "#!/bin/sh\necho hello-from-direct-macho\n",
    )
    .expect("write");
    make_executable(&mock_darling);

    (
        data_root.to_string_lossy().into_owned(),
        runtime_root.to_string_lossy().into_owned(),
        mock_darling.to_string_lossy().into_owned(),
    )
}

#[test]
fn probe_plan_run_smoke_and_plist_bundle() {
    let tmp = TempDirGuard::new("onix-de-unit-").expect("tempdir");
    let (data_root, runtime_root, mock_darling) = setup_mock_runtime(tmp.path());

    let probe = probe_runtime(None, Some(&data_root), None);
    assert_eq!(probe["ok"], Value::Bool(true));
    assert_eq!(probe["schema"], json!(PROBE_SCHEMA));
    assert_eq!(probe["milestone1_ready"], Value::Bool(true));
    assert_eq!(probe["runtime_root"], json!(runtime_root));
    assert_eq!(probe["darling_bin"], json!(mock_darling));

    // FAT .app bundle with binary Info.plist
    let app_dir = tmp.path().join("HeadlessCompute.app");
    fs::create_dir_all(&app_dir).expect("mkdir");
    let mut dict = plist::Dictionary::new();
    dict.insert(
        "CFBundleIdentifier".to_owned(),
        plist::Value::String("com.example.HeadlessCompute".to_owned()),
    );
    dict.insert(
        "CFBundleDisplayName".to_owned(),
        plist::Value::String("HeadlessCompute".to_owned()),
    );
    dict.insert(
        "CFBundleExecutable".to_owned(),
        plist::Value::String("HeadlessCompute".to_owned()),
    );
    dict.insert(
        "CFBundleVersion".to_owned(),
        plist::Value::String("1".to_owned()),
    );
    plist::Value::Dictionary(dict)
        .to_file_binary(app_dir.join("Info.plist"))
        .expect("write binary plist");
    let exe_bytes = wrap_fat_single(&build_macho(
        CPU_TYPE_ARM64,
        MH_EXECUTE,
        PLATFORM_IOSSIMULATOR,
        &[
            "/usr/lib/libSystem.B.dylib",
            "/System/Library/Frameworks/Foundation.framework/Foundation",
            "/System/Library/Frameworks/Metal.framework/Metal",
        ],
        &[],
        0,
    ));
    fs::write(app_dir.join("HeadlessCompute"), exe_bytes).expect("write exe");

    let (_, resolved_exe, plist_sum) =
        resolve_target_executable(&app_dir.to_string_lossy()).expect("resolve");
    assert!(resolved_exe.ends_with("HeadlessCompute"));
    assert_eq!(
        plist_sum.expect("plist").bundle_id,
        "com.example.HeadlessCompute"
    );

    let macho = parse_macho_file(Path::new(&resolved_exe)).expect("parse");
    assert!(macho.is_fat);
    assert_eq!(macho.slice_count, 1);

    let plan = build_exec_plan(
        &app_dir.to_string_lossy(),
        &PlanOptions {
            data_root_arg: Some(&data_root),
            ..PlanOptions::default()
        },
    )
    .expect("plan");
    assert_eq!(plan["ok"], Value::Bool(true));
    assert_eq!(plan["schema"], json!(PLAN_SCHEMA));
    assert_eq!(plan["tier"], json!(TIER_DIRECT_EXEC));
    assert_eq!(plan["bundle_id"], json!("com.example.HeadlessCompute"));

    // Encrypted device-only rejection
    let enc_bin = tmp.path().join("encrypted");
    fs::write(
        &enc_bin,
        build_macho(
            CPU_TYPE_ARM64,
            MH_EXECUTE,
            2,
            &["/System/Library/Frameworks/Foundation.framework/Foundation"],
            &[],
            1,
        ),
    )
    .expect("write");
    let enc_plan = build_exec_plan(
        &enc_bin.to_string_lossy(),
        &PlanOptions {
            data_root_arg: Some(&data_root),
            ..PlanOptions::default()
        },
    )
    .expect("enc plan");
    assert_eq!(enc_plan["ok"], Value::Bool(false));
    assert_eq!(enc_plan["tier"], json!(TIER_UNSUPPORTED));

    // UIKit binary: gated without shim, upgraded with valid shim
    let uikit_bin = tmp.path().join("uikit-app");
    fs::write(
        &uikit_bin,
        build_macho(
            CPU_TYPE_ARM64,
            MH_EXECUTE,
            PLATFORM_IOSSIMULATOR,
            &[
                "/usr/lib/libSystem.B.dylib",
                "/System/Library/Frameworks/UIKit.framework/UIKit",
            ],
            &[],
            0,
        ),
    )
    .expect("write");
    let valid_shim = tmp.path().join("shim.dylib");
    fs::write(
        &valid_shim,
        build_macho(
            CPU_TYPE_ARM64,
            MH_DYLIB,
            PLATFORM_IOSSIMULATOR,
            &["/usr/lib/libSystem.B.dylib"],
            &[],
            0,
        ),
    )
    .expect("write");
    let x86_shim = tmp.path().join("x86.dylib");
    fs::write(
        &x86_shim,
        build_macho(
            CPU_TYPE_X86_64,
            MH_DYLIB,
            PLATFORM_IOSSIMULATOR,
            &["/usr/lib/libSystem.B.dylib"],
            &[],
            0,
        ),
    )
    .expect("write");
    let x86_insp = inspect_shim_dylib(&x86_shim.to_string_lossy());
    assert_eq!(x86_insp["schema"], json!(INSPECT_SHIM_SCHEMA));
    assert_eq!(x86_insp["milestone3_ready"], Value::Bool(false));

    let (rc_gate, res_gate) = run_direct_exec(
        &uikit_bin.to_string_lossy(),
        &RunOptions {
            runtime_arg: None,
            data_root_arg: Some(&data_root),
            darling_arg: None,
            prefix_arg: None,
            udid_arg: None,
            timeout: 15.0,
            dry_run: false,
            allow_uikit_experimental: false,
            shim_dylib_arg: None,
            passthrough: false,
            target_args: &[],
        },
    )
    .expect("gated run");
    assert_eq!(rc_gate, 3);
    assert_eq!(res_gate["schema"], json!(RUN_SCHEMA));
    assert_eq!(res_gate["tier"], json!(TIER_SCENE_SHIM_REQUIRED));

    let (rc_m3, res_m3) = run_direct_exec(
        &uikit_bin.to_string_lossy(),
        &RunOptions {
            runtime_arg: None,
            data_root_arg: Some(&data_root),
            darling_arg: None,
            prefix_arg: None,
            udid_arg: None,
            timeout: 15.0,
            dry_run: false,
            allow_uikit_experimental: false,
            shim_dylib_arg: Some(&valid_shim.to_string_lossy()),
            passthrough: false,
            target_args: &[],
        },
    )
    .expect("m3 run");
    assert_eq!(rc_m3, 0);
    assert_eq!(res_m3["ok"], Value::Bool(true));
    assert_eq!(res_m3["tier"], json!(TIER_INTERPOSE_READY));
    assert_eq!(res_m3["stdout"].as_str().unwrap().trim(), "hello-from-direct-macho");

    // run-with-surface --dry-run
    let (rc_surf, res_surf) = run_with_surface(
        &uikit_bin.to_string_lossy(),
        &SurfaceRunOptions {
            window_bin_arg: None,
            surface_bin_arg: None,
            width: 640,
            height: 480,
            frame_mode: "dmabuf",
            sfbr_ring: None,
            surface_sock_arg: None,
            window_sock_arg: None,
            title_arg: Some("UnitTitle"),
            runtime_arg: None,
            data_root_arg: Some(&data_root),
            darling_arg: None,
            prefix_arg: None,
            udid_arg: None,
            timeout: 15.0,
            dry_run: true,
            shim_dylib_arg: Some(&valid_shim.to_string_lossy()),
            passthrough: false,
            target_args: &[],
        },
    )
    .expect("run-with-surface dry");
    assert_eq!(rc_surf, 0);
    assert_eq!(res_surf["schema"], json!(SURFACE_RUN_SCHEMA));
    assert_eq!(res_surf["milestone"], json!(3));
    assert_eq!(res_surf["tier"], json!(TIER_INTERPOSE_READY));

    // smoke-runtime-binary live against mock darling
    let (rc_smoke, res_smoke) = smoke_runtime_binary(&SmokeOptions {
        runtime_arg: Some(&runtime_root),
        data_root_arg: None,
        darling_arg: Some(&mock_darling),
        binary_arg: None,
        prefix_arg: None,
        timeout: 15.0,
        dry_run: false,
        target_args: &[],
    })
    .expect("smoke");
    assert_eq!(rc_smoke, 0);
    assert_eq!(res_smoke["schema"], json!(SMOKE_SCHEMA));
    assert_eq!(res_smoke["ok"], Value::Bool(true));
    assert_eq!(res_smoke["relative_path"], json!("usr/bin/true"));
}

#[test]
fn build_shim_and_build_demo_dry_run_plans() {
    let repo_interpose = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tools")
        .join("onix-ios-direct-exec")
        .join("interpose");
    if !repo_interpose.is_dir() {
        return;
    }
    let src_dir = repo_interpose.to_string_lossy().into_owned();

    let (rc_s, res_s) = build_shim(&BuildShimOptions {
        target: "ios-sim-arm64",
        output_arg: None,
        compiler_arg: None,
        linker_arg: None,
        sdk_arg: None,
        runtime_arg: None,
        data_root_arg: None,
        minos: "17.0",
        install_name: "@rpath/libonix_direct_surface.dylib",
        tbd_arg: None,
        source_dir_arg: Some(&src_dir),
        dry_run: true,
    })
    .expect("build_shim dry");
    assert_eq!(rc_s, 0);
    assert_eq!(res_s["schema"], json!(BUILD_SHIM_SCHEMA));
    assert_eq!(res_s["ok"], Value::Bool(true));
    assert_eq!(res_s["zero_mac_tbd_mode"], Value::Bool(true));

    let (rc_d, res_d) = build_demo(&BuildDemoOptions {
        shim_arg: None,
        output_arg: None,
        target: "ios-sim-arm64",
        compiler_arg: None,
        linker_arg: None,
        tbd_arg: None,
        minos: "17.0",
        rpaths: &[],
        source_dir_arg: Some(&src_dir),
        dry_run: true,
    })
    .expect("build_demo dry");
    assert_eq!(rc_d, 0);
    assert_eq!(res_d["schema"], json!(BUILD_DEMO_SCHEMA));
    assert_eq!(res_d["ok"], Value::Bool(true));
}

fn wait_for_sock(path: &Path) {
    for _ in 0..200 {
        if path.exists() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("socket never appeared: {}", path.display());
}

fn expected_frame_hash(w: u32, h: u32, seq: u32) -> u64 {
    let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
    paint_animated_bgra(&mut buf, w, h, w * 4, seq);
    fnv1a_64(&buf)
}

#[test]
fn direct_surface_e2e_bgra_sfbr_and_dmabuf() {
    for mode in [FrameMode::Bgra, FrameMode::Dmabuf] {
        let tmp = TempDirGuard::new("onix-surf-e2e-").expect("tempdir");
        let surf_sock = tmp.path().join("surf.sock");
        let win_sock = tmp.path().join("win.sock");
        let sfbr_ring = tmp.path().join("ring.sfbr");
        let input_log = tmp.path().join("input.ndjson");
        let client_report = tmp.path().join("report.json");

        let srv_opts = SurfaceCliOpts {
            surface_sock: Some(surf_sock.to_string_lossy().into_owned()),
            window_sock: Some(win_sock.to_string_lossy().into_owned()),
            sfbr_ring: (mode == FrameMode::Bgra)
                .then(|| sfbr_ring.to_string_lossy().into_owned()),
            title: Some("RustSurfaceTest".to_owned()),
            input_log: Some(input_log.to_string_lossy().into_owned()),
            frame_mode: mode,
            wait_window: true,
            once: true,
            ..SurfaceCliOpts::default()
        };

        let srv_handle = thread::spawn(move || run_server(&srv_opts));
        wait_for_sock(&surf_sock);
        wait_for_sock(&win_sock);

        let win_sock_clone = win_sock.clone();
        let win_handle = thread::spawn(move || {
            let transport = Transport::open(Some(&win_sock_clone)).expect("connect win sock");
            let mut decoded = 0u32;
            let mut xor_hash = 0u64;
            let mut last_w = 0u32;
            let mut last_h = 0u32;
            while decoded < 5 {
                let (hdr, fd_opt) = transport
                    .read_header(None)
                    .expect("read hdr")
                    .expect("not eof");
                let mut payload = vec![0u8; hdr.payload_len as usize];
                if !payload.is_empty() {
                    transport.read_exact(&mut payload, None).expect("payload");
                }
                match hdr.msg_type {
                    MsgType::MetaJson => {}
                    MsgType::FrameBgra => {
                        xor_hash ^= fnv1a_64(&payload);
                        last_w = hdr.width;
                        last_h = hdr.height;
                        decoded += 1;
                    }
                    MsgType::FrameDmabufFd => {
                        let meta_str = String::from_utf8_lossy(&payload);
                        let meta = parse_dmabuf_meta(&meta_str, hdr.width);
                        let fd = fd_opt.expect("dmabuf fd");
                        use std::os::fd::AsRawFd;
                        let h = hash_dmabuf_fd_pixels(
                            fd.as_raw_fd(),
                            hdr.width,
                            hdr.height,
                            &meta,
                            None,
                        )
                        .expect("hash dmabuf");
                        xor_hash ^= h;
                        last_w = hdr.width;
                        last_h = hdr.height;
                        decoded += 1;
                    }
                    other => panic!("unexpected msg type: {other:?}"),
                }
            }
            transport
                .write_line("{\"type\":\"mouse_move\",\"x\":0.5,\"y\":0.5}\n")
                .expect("send mouse_move");
            transport
                .write_line("{\"type\":\"quit\"}\n")
                .expect("send quit");
            (decoded, xor_hash, last_w, last_h)
        });

        let cli_opts = SurfaceCliOpts {
            self_test_client: true,
            surface_sock: Some(surf_sock.to_string_lossy().into_owned()),
            width: 160,
            height: 120,
            frames: 5,
            resize_at: 4,
            resize_width: 240,
            resize_height: 180,
            frame_delay_ms: 10,
            wait_input_ms: 2000,
            client_report: Some(client_report.to_string_lossy().into_owned()),
            ..SurfaceCliOpts::default()
        };
        assert_eq!(run_self_test_client(&cli_opts), 0);

        let (decoded, xor_hash, last_w, last_h) = win_handle.join().expect("win join");
        assert_eq!(srv_handle.join().expect("srv join"), 0);

        assert_eq!(decoded, 5);
        assert_eq!((last_w, last_h), (240, 180));
        let expected_xor = expected_frame_hash(160, 120, 1)
            ^ expected_frame_hash(160, 120, 2)
            ^ expected_frame_hash(160, 120, 3)
            ^ expected_frame_hash(240, 180, 4)
            ^ expected_frame_hash(240, 180, 5);
        assert_eq!(xor_hash, expected_xor);

        let report: Value =
            serde_json::from_str(&fs::read_to_string(&client_report).expect("read report"))
                .expect("parse report");
        assert_eq!(report["ok"], Value::Bool(true));
        assert_eq!(report["frames_committed"], json!(5));
        assert_eq!(report["resized"], Value::Bool(true));
        assert_eq!(report["scm_rights_fds_received"], json!(2));
        assert_eq!(report["saw_mouse_move"], Value::Bool(true));
        assert_eq!(report["saw_quit"], Value::Bool(true));

        if mode == FrameMode::Bgra {
            let mut reader = SfbrReader::new(sfbr_ring.clone());
            let mut bgra = Vec::new();
            let (_seq, geom) = reader
                .read_latest(&SfbrCropOpts::default(), 0, false, &mut bgra)
                .expect("sfbr latest frame");
            assert_eq!((geom.out_w, geom.out_h), (240, 180));
            assert_eq!(fnv1a_64(&bgra), expected_frame_hash(240, 180, 5));
        }
    }
}

#[test]
fn surface_ipc_seals_memfd_and_preserves_partial_line_across_timeout() {
    use crate::surface_ipc::{
        LineReaderState, RecvLine, create_backing_memfd, recv_line_with_fd_buffered,
    };
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    // 1. Created memfd must be sealed against shrink/grow so clients cannot SIGBUS the server.
    let mfd = create_backing_memfd("onix-seal-test", 4096).expect("memfd");
    let rc = unsafe { libc::ftruncate(mfd.as_raw_fd(), 0) };
    assert_eq!(rc, -1, "sealed memfd must reject ftruncate");

    // 2. Partial bytes sent before a timeout must be preserved for the next buffered read.
    let (mut tx, rx) = UnixStream::pair().expect("socketpair");
    tx.write_all(b"{\"op\":\"PI").expect("write part 1");
    let mut state = LineReaderState::default();
    let r1 = recv_line_with_fd_buffered(rx.as_raw_fd(), 1024, Some(30), &mut state);
    assert!(matches!(r1, RecvLine::Timeout));

    tx.write_all(b"NG\"}\n").expect("write part 2");
    let r2 = recv_line_with_fd_buffered(rx.as_raw_fd(), 1024, Some(200), &mut state);
    match r2 {
        RecvLine::Line(line, _) => assert_eq!(line, "{\"op\":\"PING\"}"),
        other => panic!("expected complete preserved line, got {other:?}"),
    }
}

#[test]
fn macho_rejects_bundle_exec_escape_and_duplicate_cryptid_masking() {
    use crate::macho::{
        CPU_TYPE_ARM64, LC_BUILD_VERSION, LC_ENCRYPTION_INFO_64, MH_DYLIB, MH_MAGIC_64,
        PLATFORM_IOSSIMULATOR, inspect_shim_dylib, resolve_target_executable,
    };

    let tmp = TempDirGuard::new("onix-direct-macho-sec-").expect("tmp");

    // Duplicate LC_ENCRYPTION_INFO_64 (cryptid=1 followed by cryptid=0) must remain encrypted=true.
    let mut cmds = Vec::new();
    for w in [
        LC_BUILD_VERSION,
        24,
        PLATFORM_IOSSIMULATOR,
        18 << 16,
        18 << 16,
        0,
    ] {
        cmds.extend_from_slice(&w.to_le_bytes());
    }
    for cid in [1u32, 0u32] {
        for w in [LC_ENCRYPTION_INFO_64, 24, 0x4000, 0x1000, cid, 0] {
            cmds.extend_from_slice(&w.to_le_bytes());
        }
    }
    let mut macho = Vec::new();
    for w in [
        MH_MAGIC_64,
        CPU_TYPE_ARM64,
        0,
        MH_DYLIB,
        3,
        cmds.len() as u32,
        0x200085,
        0,
    ] {
        macho.extend_from_slice(&w.to_le_bytes());
    }
    macho.extend_from_slice(&cmds);

    let p = tmp.path().join("dup-enc.dylib");
    fs::write(&p, &macho).expect("write");
    let res = inspect_shim_dylib(&p.to_string_lossy());
    assert_eq!(res["ok"], Value::Bool(false));
    assert_eq!(res["encrypted"], Value::Bool(true));

    // CFBundleExecutable escaping bundle directory must be rejected.
    let outside = tmp.path().join("outside");
    fs::write(&outside, &macho).expect("write outside");
    let app = tmp.path().join("Bad.app");
    fs::create_dir_all(&app).expect("mkdir");
    let mut dict = plist::Dictionary::new();
    dict.insert(
        "CFBundleExecutable".to_string(),
        plist::Value::String("../outside".to_string()),
    );
    plist::to_file_xml(app.join("Info.plist"), &plist::Value::Dictionary(dict)).expect("plist");
    assert!(resolve_target_executable(&app.to_string_lossy()).is_err());
}
