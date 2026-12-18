// SPDX-License-Identifier: Apache-2.0

//! Pure-Linux clean-room arm64 iOS Simulator `SimFramebuffer.framework/SimFramebuffer`
//! cross-compiler (`onix-ios-display-ctl build-simfb`).
//!
//! Zero Apple SDKs, zero Xcode, zero macOS, and zero Nix store references to
//! `x86sim`, `qemu-vphone`, or LLVM in the runtime closure.

use std::env;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::sfbr::{absolutize_path, clean_lexical_path};
use crate::types::print_json;

pub const SIMFB_BUILD_SCHEMA: &str = "onix-ios-display-ctl-build-simfb-v1";
pub const SIMFB_INSTALL_NAME: &str =
    "/System/Library/PrivateFrameworks/SimFramebuffer.framework/SimFramebuffer";
pub const SIMFB_TARGET_TRIPLE: &str = "arm64-apple-ios17.0-simulator";
pub const SIMFB_MIN_IOS_VERSION: &str = "17.0";
pub const SIMFB_TBDS: &[&str] = &[
    "CoreFoundation.tbd",
    "CoreGraphics.tbd",
    "IOSurface.tbd",
    "libobjc.A.tbd",
    "libSystem.B.tbd",
];

// Mach-O 64-bit arm64 dylib header invariants
pub const MH_MAGIC_64: u32 = 0xFEED_FACF;
pub const CPU_TYPE_ARM64: u32 = 0x0100_000C;
pub const MH_DYLIB: u32 = 0x6;

#[derive(Debug, Clone)]
pub struct BuildSimfbArgs {
    pub simfb_c: Option<String>,
    pub x86sim_data: Option<String>,
    pub patch: Option<String>,
    pub no_patch: bool,
    pub output: Option<String>,
    pub install: bool,
    pub install_target: Option<String>,
    pub restore: bool,
    pub clang: Option<String>,
    pub lld: Option<String>,
    pub width0: i64,
    pub height0: i64,
    pub dry_run: bool,
    pub pretty: bool,
}

impl Default for BuildSimfbArgs {
    fn default() -> Self {
        Self {
            simfb_c: None,
            x86sim_data: None,
            patch: None,
            no_patch: false,
            output: None,
            install: false,
            install_target: None,
            restore: false,
            clang: None,
            lld: None,
            width0: 1206,
            height0: 2622,
            dry_run: false,
            pretty: false,
        }
    }
}

/// Validate that the leading Mach-O header is a 64-bit arm64 `MH_DYLIB`.
pub fn validate_macho_arm64_dylib(header_bytes: &[u8]) -> Result<&'static str, String> {
    if header_bytes.len() < 28 {
        return Err(format!("binary too short ({} bytes < 28)", header_bytes.len()));
    }
    let magic = u32::from_le_bytes([
        header_bytes[0],
        header_bytes[1],
        header_bytes[2],
        header_bytes[3],
    ]);
    let cputype = u32::from_le_bytes([
        header_bytes[4],
        header_bytes[5],
        header_bytes[6],
        header_bytes[7],
    ]);
    let filetype = u32::from_le_bytes([
        header_bytes[12],
        header_bytes[13],
        header_bytes[14],
        header_bytes[15],
    ]);
    if magic != MH_MAGIC_64 {
        return Err(format!(
            "unexpected Mach-O magic 0x{magic:08x} (expected 0x{MH_MAGIC_64:08x})"
        ));
    }
    if cputype != CPU_TYPE_ARM64 {
        return Err(format!(
            "unexpected CPU type 0x{cputype:08x} (expected arm64 0x{CPU_TYPE_ARM64:08x})"
        ));
    }
    if filetype != MH_DYLIB {
        return Err(format!(
            "unexpected Mach-O filetype {filetype} (expected MH_DYLIB={MH_DYLIB})"
        ));
    }
    Ok("Mach-O 64-bit arm64 MH_DYLIB")
}

/// Build deterministic `clang` argv for cross-compiling `simfb.c` to `arm64-apple-ios17.0-simulator`.
#[must_use]
pub fn build_simfb_compile_argv(
    clang_bin: &str,
    include_dir: &str,
    source_c: &str,
    obj_out: &str,
    width0: i64,
    height0: i64,
) -> Vec<String> {
    vec![
        clang_bin.to_string(),
        format!("--target={SIMFB_TARGET_TRIPLE}"),
        "-fblocks".to_string(),
        "-fPIC".to_string(),
        "-O2".to_string(),
        "-Wall".to_string(),
        "-Wno-four-char-constants".to_string(),
        format!("-DWIDTH0={width0}"),
        format!("-DHEIGHT0={height0}"),
        "-nostdinc".to_string(),
        format!("-I{include_dir}"),
        "-c".to_string(),
        source_c.to_string(),
        "-o".to_string(),
        obj_out.to_string(),
    ]
}

/// Build deterministic `ld64.lld` argv for linking an ad-hoc signed arm64 `SimFramebuffer` dylib.
#[must_use]
pub fn build_simfb_link_argv(
    lld_bin: &str,
    obj_in: &str,
    tbd_paths: &[String],
    dylib_out: &str,
) -> Vec<String> {
    let mut argv = vec![
        lld_bin.to_string(),
        "-arch".to_string(),
        "arm64".to_string(),
        "-platform_version".to_string(),
        "ios-simulator".to_string(),
        SIMFB_MIN_IOS_VERSION.to_string(),
        SIMFB_MIN_IOS_VERSION.to_string(),
        "-dylib".to_string(),
        "-adhoc_codesign".to_string(),
        "-install_name".to_string(),
        SIMFB_INSTALL_NAME.to_string(),
        obj_in.to_string(),
    ];
    argv.extend(tbd_paths.iter().cloned());
    argv.push("-o".to_string());
    argv.push(dylib_out.to_string());
    argv
}

/// Sort `x86sim` app version directory names (e.g. `'0.9.0' < '0.10.0'`) deterministically.
#[must_use]
pub fn parse_version_sort_key(version_name: &str) -> Vec<(i64, String)> {
    version_name
        .split('.')
        .map(|token| {
            if !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()) {
                match token.parse::<i64>() {
                    Ok(n) => (n, String::new()),
                    Err(_) => (-1, token.to_string()),
                }
            } else {
                (-1, token.to_string())
            }
        })
        .collect()
}

/// Locate the installed `share/onix-ios-display-ctl` directory or repo source directory.
#[must_use]
pub fn resolve_share_dir() -> PathBuf {
    if let Ok(env_share) = env::var("ONIX_IOS_DISPLAY_CTL_SHARE")
        && !env_share.is_empty()
    {
        let p = PathBuf::from(env_share);
        if p.is_dir() {
            return absolutize_path(&p).unwrap_or(p);
        }
    }

    let here = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let candidates = [
        clean_lexical_path(&here.join("..").join("share").join("onix-ios-display-ctl")),
        clean_lexical_path(&here),
    ];
    for cand in &candidates {
        if cand.join("simfb-sdk-stub").is_dir() {
            return cand.clone();
        }
    }
    candidates[0].clone()
}

/// Auto-discover locally installed `x86sim` `host/simfb/simfb.c` and arm64 `SimFramebuffer`.
#[must_use]
pub fn discover_x86sim_simfb_paths(
    x86sim_data: Option<&str>,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let data_root = if let Some(d) = x86sim_data
        && !d.is_empty()
    {
        PathBuf::from(d)
    } else if let Ok(d) = env::var("X86SIM_DATA")
        && !d.is_empty()
    {
        PathBuf::from(d)
    } else {
        let xdg = env::var("XDG_DATA_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
                PathBuf::from(home).join(".local").join("share")
            });
        xdg.join("x86sim")
    };

    let app_dir = data_root.join("app");
    if app_dir.is_dir()
        && let Ok(read_dir) = fs::read_dir(&app_dir)
    {
        let mut entries: Vec<String> = read_dir
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        entries.sort_by_key(|b| std::cmp::Reverse(parse_version_sort_key(b)));
        for ver in &entries {
            let simfb_c = app_dir.join(ver).join("host").join("simfb").join("simfb.c");
            let target_fb = app_dir
                .join(ver)
                .join("host")
                .join("simfb")
                .join("arm64")
                .join("SimFramebuffer.framework")
                .join("SimFramebuffer");
            if simfb_c.is_file() {
                return (Some(simfb_c), Some(target_fb));
            }
        }
    }

    let direct_c = data_root.join("host").join("simfb").join("simfb.c");
    let direct_fb = data_root
        .join("host")
        .join("simfb")
        .join("arm64")
        .join("SimFramebuffer.framework")
        .join("SimFramebuffer");
    if direct_c.is_file() {
        return (Some(direct_c), Some(direct_fb));
    }

    (None, None)
}

pub fn find_in_path(bin: &str) -> Option<String> {
    if bin.is_empty() {
        return None;
    }
    if bin.contains('/') {
        let p = Path::new(bin);
        if p.is_file() {
            return Some(bin.to_string());
        }
        return None;
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let cand = dir.join(bin);
        if let Ok(meta) = fs::metadata(&cand)
            && meta.is_file()
            && (meta.permissions().mode() & 0o111) != 0
        {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn atomic_copy_file(src: &Path, dst: &Path, mode: u32) -> io::Result<()> {
    let dst_abs = absolutize_path(dst)?;
    if let Some(parent) = dst_abs.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp_dst = PathBuf::from(format!("{}.tmp.{}", dst.display(), std::process::id()));
    let res = (|| -> io::Result<()> {
        fs::copy(src, &tmp_dst)?;
        fs::set_permissions(&tmp_dst, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp_dst, dst)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_dst);
    }
    res
}

struct TempWorkDir {
    path: PathBuf,
}

impl TempWorkDir {
    fn new(prefix: &str) -> io::Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let base = env::temp_dir();
        for _ in 0..64 {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let cand = base.join(format!("{prefix}{}.{n}", std::process::id()));
            match fs::create_dir(&cand) {
                Ok(()) => return Ok(Self { path: cand }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to create unique temp workdir",
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn abs_string(p: &Path) -> String {
    absolutize_path(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

pub fn run_build_simfb(args: &BuildSimfbArgs) -> i32 {
    let share_dir = resolve_share_dir();
    let stub_dir = share_dir.join("simfb-sdk-stub");
    let stub_inc = stub_dir.join("include");
    let stub_tbd_dir = stub_dir.join("tbd");
    let patch_path = args.patch.as_ref().map_or_else(
        || share_dir.join("patches").join("simfb-multidisplay-resize.patch"),
        PathBuf::from,
    );

    let (disc_c, disc_target) = discover_x86sim_simfb_paths(args.x86sim_data.as_deref());
    let simfb_c: Option<PathBuf> = args.simfb_c.as_ref().map(PathBuf::from).or(disc_c);
    let install_target: Option<PathBuf> = args
        .install_target
        .as_ref()
        .map(PathBuf::from)
        .or(disc_target);

    if args.restore {
        let Some(ref target) = install_target else {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "action": "restore",
                    "error": "could not locate installed SimFramebuffer (pass --install-target <PATH>)",
                }),
                false,
            );
            return 1;
        };
        let target_str = target.to_string_lossy().into_owned();
        let backup_str = format!("{target_str}.stock.bak");
        let backup_path = PathBuf::from(&backup_str);
        if !backup_path.is_file() {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "action": "restore",
                    "install_target": target_str,
                    "backup_path": backup_str,
                    "error": format!("backup file not found: {backup_str}"),
                }),
                false,
            );
            return 1;
        }
        if args.dry_run {
            print_json(
                &json!({
                    "ok": true,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "action": "restore",
                    "dry_run": true,
                    "install_target": target_str,
                    "backup_path": backup_str,
                }),
                args.pretty,
            );
            return 0;
        }
        if let Err(err) = atomic_copy_file(&backup_path, target, 0o644) {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "action": "restore",
                    "install_target": target_str,
                    "backup_path": backup_str,
                    "error": format!("failed to restore backup: {err}"),
                }),
                false,
            );
            return 1;
        }
        let sha = sha256_file(target).unwrap_or_default();
        print_json(
            &json!({
                "ok": true,
                "schema": SIMFB_BUILD_SCHEMA,
                "action": "restore",
                "install_target": target_str,
                "backup_path": backup_str,
                "sha256": sha,
            }),
            args.pretty,
        );
        return 0;
    }

    let clang_bin = args
        .clang
        .clone()
        .or_else(|| find_in_path("clang"))
        .unwrap_or_else(|| "clang".to_string());
    let lld_bin = args
        .lld
        .clone()
        .or_else(|| find_in_path("ld64.lld"))
        .unwrap_or_else(|| "ld64.lld".to_string());
    let patch_bin = find_in_path("patch").unwrap_or_else(|| "patch".to_string());

    let tbd_paths: Vec<String> = SIMFB_TBDS
        .iter()
        .map(|name| stub_tbd_dir.join(name).to_string_lossy().into_owned())
        .collect();
    let stub_inc_str = stub_inc.to_string_lossy().into_owned();

    let mut missing_stubs = Vec::new();
    if !stub_inc.exists() {
        missing_stubs.push(stub_inc_str.clone());
    }
    for p in &tbd_paths {
        if !Path::new(p).exists() {
            missing_stubs.push(p.clone());
        }
    }
    if !missing_stubs.is_empty() {
        print_json(
            &json!({
                "ok": false,
                "schema": SIMFB_BUILD_SCHEMA,
                "error": format!(
                    "clean-room simfb-sdk-stub incomplete; missing: {}",
                    missing_stubs.join(", ")
                ),
            }),
            false,
        );
        return 1;
    }

    let apply_patch = !args.no_patch;
    if apply_patch && !patch_path.is_file() {
        print_json(
            &json!({
                "ok": false,
                "schema": SIMFB_BUILD_SCHEMA,
                "error": format!("patch file not found: {}", patch_path.display()),
            }),
            false,
        );
        return 1;
    }

    let output_path: PathBuf = if let Some(ref out) = args.output {
        PathBuf::from(out)
    } else if args.install
        && let Some(ref tgt) = install_target
    {
        tgt.clone()
    } else {
        absolutize_path(Path::new("SimFramebuffer"))
            .unwrap_or_else(|_| PathBuf::from("SimFramebuffer"))
    };
    let output_str = output_path.to_string_lossy().into_owned();

    let simfb_c_str = simfb_c.as_ref().map(|p| p.to_string_lossy().into_owned());
    let patch_str = if apply_patch {
        Some(patch_path.to_string_lossy().into_owned())
    } else {
        None
    };
    let install_target_plan = if args.install {
        install_target
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
    } else {
        None
    };

    let plan = json!({
        "ok": true,
        "schema": SIMFB_BUILD_SCHEMA,
        "action": "build-simfb",
        "dry_run": args.dry_run,
        "target_triple": SIMFB_TARGET_TRIPLE,
        "install_name": SIMFB_INSTALL_NAME,
        "simfb_c": simfb_c_str,
        "patch_path": patch_str,
        "apply_patch": apply_patch,
        "stub_include_dir": stub_inc_str,
        "stub_tbds": tbd_paths,
        "clang": clang_bin,
        "ld64_lld": lld_bin,
        "output": output_str,
        "install": args.install,
        "install_target": install_target_plan,
        "compile_cmd": build_simfb_compile_argv(
            &clang_bin,
            &stub_inc_str,
            "<staged>/host/simfb/simfb.c",
            "<staged>/simfb.o",
            args.width0,
            args.height0,
        ),
        "link_cmd": build_simfb_link_argv(&lld_bin, "<staged>/simfb.o", &tbd_paths, &output_str),
    });

    if args.dry_run {
        print_json(&plan, args.pretty);
        return 0;
    }

    let Some(ref simfb_c_path) = simfb_c else {
        print_json(
            &json!({
                "ok": false,
                "schema": SIMFB_BUILD_SCHEMA,
                "error": "simfb.c not found (auto-discovery found none); pass --simfb-c <PATH> pointing to x86sim's host/simfb/simfb.c",
            }),
            false,
        );
        return 1;
    };
    if !simfb_c_path.is_file() {
        print_json(
            &json!({
                "ok": false,
                "schema": SIMFB_BUILD_SCHEMA,
                "error": format!(
                    "simfb.c not found ({}); pass --simfb-c <PATH> pointing to x86sim's host/simfb/simfb.c",
                    simfb_c_path.display()
                ),
            }),
            false,
        );
        return 1;
    }

    if find_in_path(&clang_bin).is_none() && !Path::new(&clang_bin).is_file() {
        print_json(
            &json!({
                "ok": false,
                "schema": SIMFB_BUILD_SCHEMA,
                "error": format!(
                    "clang not found ('{clang_bin}'); run inside `nix shell nixpkgs#llvmPackages_20.clang-unwrapped nixpkgs#llvmPackages_20.lld` or pass --clang / --lld"
                ),
            }),
            false,
        );
        return 1;
    }

    if find_in_path(&lld_bin).is_none() && !Path::new(&lld_bin).is_file() {
        print_json(
            &json!({
                "ok": false,
                "schema": SIMFB_BUILD_SCHEMA,
                "error": format!(
                    "ld64.lld not found ('{lld_bin}'); run inside `nix shell nixpkgs#llvmPackages_20.clang-unwrapped nixpkgs#llvmPackages_20.lld` or pass --clang / --lld"
                ),
            }),
            false,
        );
        return 1;
    }

    let workdir = match TempWorkDir::new("onix-simfb-build.") {
        Ok(w) => w,
        Err(err) => {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "error": format!("failed to create temporary workdir: {err}"),
                }),
                false,
            );
            return 1;
        }
    };

    let staged_dir = workdir.path().join("host").join("simfb");
    if let Err(err) = fs::create_dir_all(&staged_dir) {
        print_json(
            &json!({
                "ok": false,
                "schema": SIMFB_BUILD_SCHEMA,
                "error": format!("failed to stage build dir: {err}"),
            }),
            false,
        );
        return 1;
    }
    let staged_c = staged_dir.join("simfb.c");
    if let Err(err) = fs::copy(simfb_c_path, &staged_c)
        .and_then(|_| fs::set_permissions(&staged_c, fs::Permissions::from_mode(0o644)))
    {
        print_json(
            &json!({
                "ok": false,
                "schema": SIMFB_BUILD_SCHEMA,
                "error": format!("failed to stage simfb.c: {err}"),
            }),
            false,
        );
        return 1;
    }

    let mut patch_applied = false;
    if apply_patch {
        let patch_file = match File::open(&patch_path) {
            Ok(f) => f,
            Err(err) => {
                print_json(
                    &json!({
                        "ok": false,
                        "schema": SIMFB_BUILD_SCHEMA,
                        "step": "patch",
                        "error": format!("failed to open patch file: {err}"),
                    }),
                    false,
                );
                return 1;
            }
        };
        let pr = match Command::new(&patch_bin)
            .arg("-p1")
            .current_dir(workdir.path())
            .stdin(Stdio::from(patch_file))
            .output()
        {
            Ok(o) => o,
            Err(err) => {
                print_json(
                    &json!({
                        "ok": false,
                        "schema": SIMFB_BUILD_SCHEMA,
                        "step": "patch",
                        "error": format!("failed to spawn patch: {err}"),
                    }),
                    false,
                );
                return 1;
            }
        };
        if !pr.status.success() {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "step": "patch",
                    "returncode": pr.status.code().unwrap_or(1),
                    "stdout": String::from_utf8_lossy(&pr.stdout),
                    "stderr": String::from_utf8_lossy(&pr.stderr),
                }),
                false,
            );
            return 1;
        }
        patch_applied = true;
    }

    let obj_out = workdir.path().join("simfb.o");
    let dylib_staged = workdir.path().join("SimFramebuffer");
    let staged_c_str = staged_c.to_string_lossy().into_owned();
    let obj_out_str = obj_out.to_string_lossy().into_owned();
    let dylib_staged_str = dylib_staged.to_string_lossy().into_owned();

    let compile_argv = build_simfb_compile_argv(
        &clang_bin,
        &stub_inc_str,
        &staged_c_str,
        &obj_out_str,
        args.width0,
        args.height0,
    );
    let cr = match Command::new(&compile_argv[0])
        .args(&compile_argv[1..])
        .output()
    {
        Ok(o) => o,
        Err(err) => {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "step": "compile",
                    "cmd": compile_argv,
                    "error": format!("failed to spawn clang: {err}"),
                }),
                false,
            );
            return 1;
        }
    };
    if !cr.status.success() {
        print_json(
            &json!({
                "ok": false,
                "schema": SIMFB_BUILD_SCHEMA,
                "step": "compile",
                "returncode": cr.status.code().unwrap_or(1),
                "cmd": compile_argv,
                "stderr": String::from_utf8_lossy(&cr.stderr),
            }),
            false,
        );
        return 1;
    }

    let link_argv = build_simfb_link_argv(&lld_bin, &obj_out_str, &tbd_paths, &dylib_staged_str);
    let lr = match Command::new(&link_argv[0]).args(&link_argv[1..]).output() {
        Ok(o) => o,
        Err(err) => {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "step": "link",
                    "cmd": link_argv,
                    "error": format!("failed to spawn ld64.lld: {err}"),
                }),
                false,
            );
            return 1;
        }
    };
    if !lr.status.success() {
        print_json(
            &json!({
                "ok": false,
                "schema": SIMFB_BUILD_SCHEMA,
                "step": "link",
                "returncode": lr.status.code().unwrap_or(1),
                "cmd": link_argv,
                "stderr": String::from_utf8_lossy(&lr.stderr),
            }),
            false,
        );
        return 1;
    }

    let mut hdr = vec![0u8; 64];
    let hdr_len = match File::open(&dylib_staged).and_then(|mut f| f.read(&mut hdr)) {
        Ok(n) => n,
        Err(err) => {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "step": "verify",
                    "error": format!("failed to read compiled dylib header: {err}"),
                }),
                false,
            );
            return 1;
        }
    };
    hdr.truncate(hdr_len);
    let macho_desc = match validate_macho_arm64_dylib(&hdr) {
        Ok(desc) => desc,
        Err(err) => {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "step": "verify",
                    "error": err,
                }),
                false,
            );
            return 1;
        }
    };

    if let Err(err) = atomic_copy_file(&dylib_staged, &output_path, 0o755) {
        print_json(
            &json!({
                "ok": false,
                "schema": SIMFB_BUILD_SCHEMA,
                "error": format!("failed to write output dylib: {err}"),
            }),
            false,
        );
        return 1;
    }

    let mut installed_path: Option<PathBuf> = None;
    let mut backup_path: Option<PathBuf> = None;
    if args.install {
        let Some(ref target) = install_target else {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "step": "install",
                    "error": "could not locate target SimFramebuffer to install into (pass --install-target <PATH>)",
                }),
                false,
            );
            return 1;
        };
        let bak = PathBuf::from(format!("{}.stock.bak", target.display()));
        if target.is_file() && !bak.exists()
            && let Err(err) = atomic_copy_file(target, &bak, 0o644)
        {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "step": "install",
                    "error": format!("failed to create backup: {err}"),
                }),
                false,
            );
            return 1;
        }
        let out_abs = abs_string(&output_path);
        let tgt_abs = abs_string(target);
        if out_abs != tgt_abs
            && let Err(err) = atomic_copy_file(&dylib_staged, target, 0o755)
        {
            print_json(
                &json!({
                    "ok": false,
                    "schema": SIMFB_BUILD_SCHEMA,
                    "step": "install",
                    "error": format!("failed to install SimFramebuffer: {err}"),
                }),
                false,
            );
            return 1;
        }
        installed_path = Some(target.clone());
        backup_path = Some(bak);
    }

    let size_bytes = fs::metadata(&output_path).map(|m| m.len()).unwrap_or(0);
    let sha = sha256_file(&output_path).unwrap_or_default();

    let result = json!({
        "ok": true,
        "schema": SIMFB_BUILD_SCHEMA,
        "action": "build-simfb",
        "target_triple": SIMFB_TARGET_TRIPLE,
        "install_name": SIMFB_INSTALL_NAME,
        "macho": macho_desc,
        "simfb_c": abs_string(simfb_c_path),
        "patch_applied": patch_applied,
        "patch_path": if patch_applied { Some(abs_string(&patch_path)) } else { None },
        "output": abs_string(&output_path),
        "size_bytes": size_bytes,
        "sha256": sha,
        "installed_path": installed_path.as_ref().map(|p| abs_string(p)),
        "backup_path": backup_path.as_ref().map(|p| abs_string(p)),
        "zero_apple_sdk": true,
    });
    print_json(&result, args.pretty);
    0
}
