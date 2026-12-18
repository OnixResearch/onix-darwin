// SPDX-License-Identifier: Apache-2.0

//! Milestone 3 pure-Linux zero-Mac cross-builders (`build-shim` & `build-demo`).

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use crate::discovery::{
    discover_macho_linker, discover_runtime_root, discover_shim_compiler, discover_shim_source,
};
use crate::macho::{PLATFORM_IOSSIMULATOR, inspect_shim_dylib, parse_macho_file};
use crate::{
    BUILD_DEMO_SCHEMA, BUILD_SHIM_SCHEMA, TempDirGuard, abspath, abspath_expanded, to_darling_path,
};

pub struct BuildShimOptions<'a> {
    pub target: &'a str,
    pub output_arg: Option<&'a str>,
    pub compiler_arg: Option<&'a str>,
    pub linker_arg: Option<&'a str>,
    pub sdk_arg: Option<&'a str>,
    pub runtime_arg: Option<&'a str>,
    pub data_root_arg: Option<&'a str>,
    pub minos: &'a str,
    pub install_name: &'a str,
    pub tbd_arg: Option<&'a str>,
    pub source_dir_arg: Option<&'a str>,
    pub dry_run: bool,
}

pub struct BuildDemoOptions<'a> {
    pub shim_arg: Option<&'a str>,
    pub output_arg: Option<&'a str>,
    pub target: &'a str,
    pub compiler_arg: Option<&'a str>,
    pub linker_arg: Option<&'a str>,
    pub tbd_arg: Option<&'a str>,
    pub minos: &'a str,
    pub rpaths: &'a [String],
    pub source_dir_arg: Option<&'a str>,
    pub dry_run: bool,
}

fn run_cmd_capture(argv: &[String]) -> Result<(i32, String, String), String> {
    if argv.is_empty() {
        return Err("empty command argv".to_owned());
    }
    let output = Command::new(&argv[0])
        .args(&argv[1..])
        .output()
        .map_err(|e| format!("failed executing {}: {e}", argv[0]))?;
    let rc = output.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Ok((rc, stdout, stderr))
}

struct ShimStepParams<'a> {
    effective_compiler: &'a [String],
    effective_linker: &'a [String],
    minos: &'a str,
    install_name: &'a str,
    source_dir: &'a str,
    c_file: &'a str,
    tbd_eff: &'a str,
    output_path: &'a str,
}

fn build_zero_sdk_shim_steps(
    params: &ShimStepParams<'_>,
    obj_path: &str,
) -> (Vec<String>, Vec<String>) {
    let mut c_argv = params.effective_compiler.to_vec();
    c_argv.extend([
        format!("--target=arm64-apple-ios{}-simulator", params.minos),
        "-std=c11".to_owned(),
        "-Wall".to_owned(),
        "-Wextra".to_owned(),
        "-Werror".to_owned(),
        "-O2".to_owned(),
        "-fPIC".to_owned(),
        "-nostdlibinc".to_owned(),
        "-fno-stack-protector".to_owned(),
        "-DONIX_SHIM_ZERO_SDK=1".to_owned(),
        format!("-I{}", params.source_dir),
        "-c".to_owned(),
        params.c_file.to_owned(),
        "-o".to_owned(),
        obj_path.to_owned(),
    ]);

    let mut l_argv = params.effective_linker.to_vec();
    l_argv.extend([
        "-arch".to_owned(),
        "arm64".to_owned(),
        "-platform_version".to_owned(),
        "ios-simulator".to_owned(),
        params.minos.to_owned(),
        params.minos.to_owned(),
        "-dylib".to_owned(),
        "-install_name".to_owned(),
        params.install_name.to_owned(),
        "-o".to_owned(),
        params.output_path.to_owned(),
        obj_path.to_owned(),
        params.tbd_eff.to_owned(),
    ]);
    (c_argv, l_argv)
}

pub fn build_shim(opts: &BuildShimOptions<'_>) -> Result<(i32, Value), String> {
    if opts.target != "ios-sim-arm64" && opts.target != "linux-hosttest" {
        return Err(format!(
            "Invalid --target: {} (expected ios-sim-arm64 or linux-hosttest)",
            opts.target
        ));
    }

    let src = discover_shim_source(opts.source_dir_arg);
    let (compiler_cmd, compiler_kind) = discover_shim_compiler(opts.target, opts.compiler_arg);
    let mut linker_cmd: Option<Vec<String>> = None;
    let mut linker_kind = "none".to_owned();

    let explicit_sdk = opts
        .sdk_arg
        .filter(|s| !s.is_empty())
        .map(abspath_expanded);
    let sdk_path = if opts.target == "ios-sim-arm64" {
        explicit_sdk
    } else {
        None
    };
    let runtime_root = if opts.target == "ios-sim-arm64" {
        discover_runtime_root(opts.runtime_arg, opts.data_root_arg)
    } else {
        None
    };
    let tbd_path = opts
        .tbd_arg
        .filter(|s| !s.is_empty())
        .map(abspath_expanded)
        .or_else(|| src.tbd_file.clone());

    let default_name = if opts.target == "ios-sim-arm64" {
        "libonix_direct_surface.dylib"
    } else {
        "libonix_direct_surface_hosttest.so"
    };
    let output_path = opts
        .output_arg
        .filter(|s| !s.is_empty())
        .map(abspath_expanded)
        .unwrap_or_else(|| abspath(default_name));

    let mut warnings: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    if !src.found || src.c_file.is_none() || src.source_dir.is_none() {
        errors.push(
            "Clean-room interpose source onix_direct_surface_shim.c not found; \
             pass --source-dir <DIR> or use packaged onix-ios-direct-exec."
                .to_owned(),
        );
    }

    let use_zero_sdk_tbd = opts.target == "ios-sim-arm64"
        && sdk_path.as_deref().is_none_or(|p| !Path::new(p).is_dir());
    if use_zero_sdk_tbd {
        let (lcmd, lkind) = discover_macho_linker(opts.linker_arg);
        linker_cmd = lcmd;
        linker_kind = lkind;
    }

    let effective_compiler = compiler_cmd.clone().unwrap_or_else(|| {
        vec![if opts.target == "ios-sim-arm64" {
            "clang".to_owned()
        } else {
            "cc".to_owned()
        }]
    });
    if compiler_cmd.is_none() {
        let msg = if opts.target == "ios-sim-arm64" {
            "No local C11 compiler (clang / zig cc) found on PATH; pass --compiler <CMD>."
        } else {
            "No local C11 compiler (cc / gcc / clang / zig cc) found on PATH; pass --compiler <CMD>."
        };
        if opts.dry_run {
            warnings.push(msg.to_owned());
        } else {
            errors.push(msg.to_owned());
        }
    }

    let effective_linker = linker_cmd
        .clone()
        .unwrap_or_else(|| vec!["ld64.lld".to_owned()]);
    if use_zero_sdk_tbd && linker_cmd.is_none() {
        let msg = "No Mach-O linker (ld64.lld / lld) found on PATH; pass --linker <CMD>.";
        if opts.dry_run {
            warnings.push(msg.to_owned());
        } else {
            errors.push(msg.to_owned());
        }
    }

    if use_zero_sdk_tbd
        && tbd_path
            .as_deref()
            .is_none_or(|p| !Path::new(p).is_file())
    {
        let msg = "Clean-room POSIX/Darwin ABI stub libSystem.B.tbd not found; \
                   pass --tbd <PATH> or use packaged onix-ios-direct-exec.";
        if opts.dry_run {
            warnings.push(msg.to_owned());
        } else {
            errors.push(msg.to_owned());
        }
    }

    let mut compile_argv: Vec<String> = Vec::new();
    let mut link_argv: Vec<String> = Vec::new();
    let mut argv: Vec<String> = Vec::new();
    let mut sysroot_mode = "none";

    if src.found
        && let (Some(c_file), Some(source_dir)) = (src.c_file.as_deref(), src.source_dir.as_deref())
    {
        if opts.target == "ios-sim-arm64" {
            if use_zero_sdk_tbd {
                sysroot_mode = "zero-sdk-tbd";
                let tbd_eff = tbd_path.as_deref().unwrap_or("libSystem.B.tbd");
                let params = ShimStepParams {
                    effective_compiler: &effective_compiler,
                    effective_linker: &effective_linker,
                    minos: opts.minos,
                    install_name: opts.install_name,
                    source_dir,
                    c_file,
                    tbd_eff,
                    output_path: &output_path,
                };
                let (c_a, l_a) = build_zero_sdk_shim_steps(&params, &format!("{output_path}.o"));
                argv = c_a.clone();
                argv.push("&&".to_owned());
                argv.extend(l_a.clone());
                compile_argv = c_a;
                link_argv = l_a;
            } else {
                sysroot_mode = "iphone-simulator-sdk";
                let is_zig = compiler_kind == "zig-cc"
                    || (effective_compiler.len() >= 2
                        && Path::new(&effective_compiler[0])
                            .file_name()
                            .and_then(|s| s.to_str())
                            == Some("zig")
                        && effective_compiler[1] == "cc");
                let mut cmd_vec = effective_compiler.clone();
                if is_zig {
                    cmd_vec.extend([
                        "-target".to_owned(),
                        format!("aarch64-ios.{}-simulator", opts.minos),
                        "-shared".to_owned(),
                    ]);
                } else {
                    cmd_vec.extend([
                        "-target".to_owned(),
                        format!("arm64-apple-ios{}-simulator", opts.minos),
                        "-dynamiclib".to_owned(),
                    ]);
                }
                cmd_vec.extend([
                    "-std=c11".to_owned(),
                    "-Wall".to_owned(),
                    "-Wextra".to_owned(),
                    "-Werror".to_owned(),
                    "-O2".to_owned(),
                    "-fPIC".to_owned(),
                    "-install_name".to_owned(),
                    opts.install_name.to_owned(),
                    format!("-I{source_dir}"),
                    "-isysroot".to_owned(),
                    sdk_path.clone().unwrap_or_default(),
                    "-Wl,-undefined,dynamic_lookup".to_owned(),
                    "-o".to_owned(),
                    output_path.clone(),
                    c_file.to_owned(),
                ]);
                compile_argv = cmd_vec.clone();
                argv = cmd_vec;
            }
        } else {
            sysroot_mode = "linux-host";
            let mut cmd_vec = effective_compiler.clone();
            cmd_vec.extend([
                "-std=c11".to_owned(),
                "-Wall".to_owned(),
                "-Wextra".to_owned(),
                "-Werror".to_owned(),
                "-O2".to_owned(),
                "-fPIC".to_owned(),
                "-shared".to_owned(),
                "-pthread".to_owned(),
                format!("-I{source_dir}"),
                "-o".to_owned(),
                output_path.clone(),
                c_file.to_owned(),
            ]);
            compile_argv = cmd_vec.clone();
            argv = cmd_vec;
        }
    }

    let install_name_out = (opts.target == "ios-sim-arm64").then_some(opts.install_name);
    let minos_out = (opts.target == "ios-sim-arm64").then_some(opts.minos);

    if opts.dry_run || !errors.is_empty() {
        let ok = errors.is_empty();
        let rc = if ok { 0 } else { 2 };
        return Ok((
            rc,
            json!({
                "ok": ok,
                "schema": BUILD_SHIM_SCHEMA,
                "dry_run": opts.dry_run,
                "target": opts.target,
                "zero_mac_tbd_mode": use_zero_sdk_tbd,
                "source_dir": src.source_dir,
                "c_file": src.c_file,
                "h_file": src.h_file,
                "tbd_file": tbd_path,
                "install_name": install_name_out,
                "output": output_path,
                "compiler": compiler_cmd,
                "compiler_kind": compiler_kind,
                "linker": linker_cmd,
                "linker_kind": linker_kind,
                "sdk": sdk_path,
                "runtime_root": runtime_root,
                "sysroot_mode": sysroot_mode,
                "minos": minos_out,
                "compile_argv": compile_argv,
                "link_argv": link_argv,
                "argv": argv,
                "returncode": rc,
                "stdout": "",
                "stderr": "",
                "inspection": Value::Null,
                "warnings": warnings,
                "errors": errors,
            }),
        ));
    }

    if let Some(parent) = Path::new(&output_path).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating output directory: {e}"))?;
    }

    let mut stdout_parts = String::new();
    let mut stderr_parts = String::new();
    let cmd_rc: i32;

    if use_zero_sdk_tbd {
        let tmpdir = TempDirGuard::new("onix-direct-shim-build-")?;
        let obj_path = tmpdir
            .path()
            .join("onix_direct_surface_shim.o")
            .to_string_lossy()
            .into_owned();
        let tbd_eff = tbd_path.as_deref().unwrap_or("libSystem.B.tbd");
        let params = ShimStepParams {
            effective_compiler: &effective_compiler,
            effective_linker: &effective_linker,
            minos: opts.minos,
            install_name: opts.install_name,
            source_dir: src.source_dir.as_deref().unwrap_or_default(),
            c_file: src.c_file.as_deref().unwrap_or_default(),
            tbd_eff,
            output_path: &output_path,
        };
        let (c_a, l_a) = build_zero_sdk_shim_steps(&params, &obj_path);
        argv = c_a.clone();
        argv.push("&&".to_owned());
        argv.extend(l_a.clone());
        compile_argv = c_a;
        link_argv = l_a;

        let (rc_c, out_c, err_c) = run_cmd_capture(&compile_argv)?;
        stdout_parts.push_str(&out_c);
        stderr_parts.push_str(&err_c);
        if rc_c == 0 {
            let (rc_l, out_l, err_l) = run_cmd_capture(&link_argv)?;
            stdout_parts.push_str(&out_l);
            stderr_parts.push_str(&err_l);
            cmd_rc = rc_l;
        } else {
            cmd_rc = rc_c;
        }
    } else {
        let (rc_s, out_s, err_s) = run_cmd_capture(&argv)?;
        stdout_parts.push_str(&out_s);
        stderr_parts.push_str(&err_s);
        cmd_rc = rc_s;
    }

    let mut inspection: Option<Value> = None;
    let mut build_errors: Vec<String> = Vec::new();

    if cmd_rc != 0 {
        build_errors.push(format!(
            "Shim compilation/linking failed with exit code {cmd_rc}"
        ));
    } else if !Path::new(&output_path).is_file() {
        build_errors.push(format!(
            "Compiler exited 0 but output file missing: {output_path}"
        ));
    } else if opts.target == "ios-sim-arm64" {
        let insp = inspect_shim_dylib(&output_path);
        if insp["milestone3_ready"].as_bool() != Some(true)
            && let Some(errs) = insp["errors"].as_array()
        {
            for e in errs {
                if let Some(s) = e.as_str() {
                    build_errors.push(s.to_owned());
                }
            }
        }
        inspection = Some(insp);
    } else {
        let bytes = fs::read(&output_path).unwrap_or_default();
        if bytes.get(0..4) != Some(b"\x7fELF") {
            build_errors.push(format!(
                "Expected ELF shared object for linux-hosttest, got magic {:?}",
                bytes.get(0..4)
            ));
        }
    }

    let ok = cmd_rc == 0 && build_errors.is_empty();
    let rc = if ok {
        0
    } else if cmd_rc != 0 {
        cmd_rc
    } else {
        2
    };

    Ok((
        rc,
        json!({
            "ok": ok,
            "schema": BUILD_SHIM_SCHEMA,
            "dry_run": false,
            "target": opts.target,
            "zero_mac_tbd_mode": use_zero_sdk_tbd,
            "source_dir": src.source_dir,
            "c_file": src.c_file,
            "h_file": src.h_file,
            "tbd_file": tbd_path,
            "install_name": install_name_out,
            "output": output_path,
            "compiler": compiler_cmd,
            "compiler_kind": compiler_kind,
            "linker": linker_cmd,
            "linker_kind": linker_kind,
            "sdk": sdk_path,
            "runtime_root": runtime_root,
            "sysroot_mode": sysroot_mode,
            "minos": minos_out,
            "compile_argv": compile_argv,
            "link_argv": link_argv,
            "argv": argv,
            "returncode": cmd_rc,
            "stdout": stdout_parts,
            "stderr": stderr_parts,
            "inspection": inspection,
            "warnings": warnings,
            "errors": build_errors,
        }),
    ))
}

fn build_demo_steps_inner(
    params: &DemoStepParams<'_>,
    obj_path: &str,
) -> (Vec<String>, Vec<String>) {
    let mut c_argv = params.effective_compiler.to_vec();
    c_argv.extend([
        format!("--target=arm64-apple-ios{}-simulator", params.minos),
        "-std=c11".to_owned(),
        "-Wall".to_owned(),
        "-Wextra".to_owned(),
        "-Werror".to_owned(),
        "-O2".to_owned(),
        "-nostdlibinc".to_owned(),
        "-fno-stack-protector".to_owned(),
        "-DONIX_SHIM_ZERO_SDK=1".to_owned(),
        format!("-I{}", params.source_dir),
        "-c".to_owned(),
        params.demo_c_file.to_owned(),
        "-o".to_owned(),
        obj_path.to_owned(),
    ]);

    let mut l_argv = params.effective_linker.to_vec();
    l_argv.extend([
        "-arch".to_owned(),
        "arm64".to_owned(),
        "-platform_version".to_owned(),
        "ios-simulator".to_owned(),
        params.minos.to_owned(),
        params.minos.to_owned(),
        "-e".to_owned(),
        "_main".to_owned(),
    ]);
    for rp in params.effective_rpaths {
        l_argv.push("-rpath".to_owned());
        l_argv.push(rp.clone());
    }
    l_argv.extend([
        "-o".to_owned(),
        params.output_path.to_owned(),
        obj_path.to_owned(),
        params.shim_eff.to_owned(),
        params.tbd_eff.to_owned(),
    ]);
    (c_argv, l_argv)
}

struct DemoStepParams<'a> {
    effective_compiler: &'a [String],
    effective_linker: &'a [String],
    minos: &'a str,
    source_dir: &'a str,
    demo_c_file: &'a str,
    effective_rpaths: &'a [String],
    output_path: &'a str,
    shim_eff: &'a str,
    tbd_eff: &'a str,
}

pub fn build_demo(opts: &BuildDemoOptions<'_>) -> Result<(i32, Value), String> {
    if opts.target != "ios-sim-arm64" && opts.target != "linux-hosttest" {
        return Err(format!(
            "Invalid --target: {} (expected ios-sim-arm64 or linux-hosttest)",
            opts.target
        ));
    }

    let src = discover_shim_source(opts.source_dir_arg);
    let (compiler_cmd, compiler_kind) = discover_shim_compiler(opts.target, opts.compiler_arg);
    let (linker_cmd, linker_kind) = if opts.target == "ios-sim-arm64" {
        discover_macho_linker(opts.linker_arg)
    } else {
        (None, "none".to_owned())
    };

    let tbd_path = opts
        .tbd_arg
        .filter(|s| !s.is_empty())
        .map(abspath_expanded)
        .or_else(|| src.tbd_file.clone());
    let mut abs_shim = opts
        .shim_arg
        .filter(|s| !s.is_empty())
        .map(abspath_expanded);

    let default_name = if opts.target == "ios-sim-arm64" {
        "onix-direct-demo-app"
    } else {
        "onix-direct-demo-app-hosttest"
    };
    let output_path = opts
        .output_arg
        .filter(|s| !s.is_empty())
        .map(abspath_expanded)
        .unwrap_or_else(|| abspath(default_name));

    let mut warnings: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut shim_inspection: Option<Value> = None;

    if !src.found || src.demo_c_file.is_none() || src.source_dir.is_none() {
        errors.push(
            "Clean-room demo source onix_direct_demo_app.c not found; \
             pass --source-dir <DIR> or use packaged onix-ios-direct-exec."
                .to_owned(),
        );
    }

    if abs_shim.is_none() {
        if opts.dry_run {
            warnings.push(
                "No --shim specified; using placeholder libonix_direct_surface.dylib in dry-run plan."
                    .to_owned(),
            );
            abs_shim = Some(abspath(if opts.target == "ios-sim-arm64" {
                "libonix_direct_surface.dylib"
            } else {
                "libonix_direct_surface_hosttest.so"
            }));
        } else {
            errors.push(
                "Missing required --shim <PATH>; build it first with \
                 'onix-ios-direct-exec build-shim --target ios-sim-arm64 -o libonix_direct_surface.dylib'."
                    .to_owned(),
            );
        }
    } else if !opts.dry_run
        && let Some(shim_p) = abs_shim.as_deref()
    {
        if !Path::new(shim_p).is_file() {
            errors.push(format!("Shim library does not exist: {shim_p}"));
        } else if opts.target == "ios-sim-arm64" {
            let insp = inspect_shim_dylib(shim_p);
            if insp["milestone3_ready"].as_bool() != Some(true)
                && let Some(errs) = insp["errors"].as_array()
            {
                for e in errs {
                    if let Some(s) = e.as_str() {
                        errors.push(format!("Invalid --shim: {s}"));
                    }
                }
            }
            shim_inspection = Some(insp);
        }
    }

    let effective_compiler = compiler_cmd.clone().unwrap_or_else(|| {
        vec![if opts.target == "ios-sim-arm64" {
            "clang".to_owned()
        } else {
            "cc".to_owned()
        }]
    });
    if compiler_cmd.is_none() {
        let msg = if opts.target == "ios-sim-arm64" {
            "No local C11 compiler (clang) found on PATH; pass --compiler <CMD>."
        } else {
            "No local C11 compiler (cc / gcc / clang) found on PATH; pass --compiler <CMD>."
        };
        if opts.dry_run {
            warnings.push(msg.to_owned());
        } else {
            errors.push(msg.to_owned());
        }
    }

    let effective_linker = linker_cmd
        .clone()
        .unwrap_or_else(|| vec!["ld64.lld".to_owned()]);
    if opts.target == "ios-sim-arm64" && linker_cmd.is_none() {
        let msg = "No Mach-O linker (ld64.lld / lld) found on PATH; pass --linker <CMD>.";
        if opts.dry_run {
            warnings.push(msg.to_owned());
        } else {
            errors.push(msg.to_owned());
        }
    }

    if opts.target == "ios-sim-arm64"
        && tbd_path
            .as_deref()
            .is_none_or(|p| !Path::new(p).is_file())
    {
        let msg = "Clean-room POSIX/Darwin ABI stub libSystem.B.tbd not found; \
                   pass --tbd <PATH> or use packaged onix-ios-direct-exec.";
        if opts.dry_run {
            warnings.push(msg.to_owned());
        } else {
            errors.push(msg.to_owned());
        }
    }

    let mut effective_rpaths: Vec<String> = Vec::new();
    if opts.target == "ios-sim-arm64" {
        let mut cand_rpaths: Vec<String> = vec!["@executable_path".to_owned()];
        if let Some(shim_p) = abs_shim.as_deref()
            && let Some(parent) = Path::new(shim_p).parent()
        {
            let shim_dir = parent.to_string_lossy().into_owned();
            cand_rpaths.push(shim_dir.clone());
            cand_rpaths.push(to_darling_path(&shim_dir));
        }
        for rp in opts.rpaths {
            if !rp.is_empty() {
                cand_rpaths.push(rp.clone());
            }
        }
        for rp in cand_rpaths {
            if !rp.is_empty() && !effective_rpaths.contains(&rp) {
                effective_rpaths.push(rp);
            }
        }
    }

    let mut compile_argv: Vec<String> = Vec::new();
    let mut link_argv: Vec<String> = Vec::new();
    let mut argv: Vec<String> = Vec::new();

    if src.found
        && let (Some(demo_c), Some(source_dir)) =
            (src.demo_c_file.as_deref(), src.source_dir.as_deref())
    {
        if opts.target == "ios-sim-arm64" {
            let params = DemoStepParams {
                effective_compiler: &effective_compiler,
                effective_linker: &effective_linker,
                minos: opts.minos,
                source_dir,
                demo_c_file: demo_c,
                effective_rpaths: &effective_rpaths,
                output_path: &output_path,
                shim_eff: abs_shim.as_deref().unwrap_or("libonix_direct_surface.dylib"),
                tbd_eff: tbd_path.as_deref().unwrap_or("libSystem.B.tbd"),
            };
            let (c_a, l_a) = build_demo_steps_inner(&params, &format!("{output_path}.o"));
            argv = c_a.clone();
            argv.push("&&".to_owned());
            argv.extend(l_a.clone());
            compile_argv = c_a;
            link_argv = l_a;
        } else {
            let shim_eff = abs_shim
                .as_deref()
                .unwrap_or("libonix_direct_surface_hosttest.so");
            let shim_dir = Path::new(shim_eff)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut cmd_vec = effective_compiler.clone();
            cmd_vec.extend([
                "-std=c11".to_owned(),
                "-Wall".to_owned(),
                "-Wextra".to_owned(),
                "-Werror".to_owned(),
                "-O2".to_owned(),
                format!("-I{source_dir}"),
                format!("-Wl,-rpath,{shim_dir}"),
                "-o".to_owned(),
                output_path.clone(),
                demo_c.to_owned(),
                shim_eff.to_owned(),
            ]);
            compile_argv = cmd_vec.clone();
            argv = cmd_vec;
        }
    }

    let minos_out = (opts.target == "ios-sim-arm64").then_some(opts.minos);

    if opts.dry_run || !errors.is_empty() {
        let ok = errors.is_empty();
        let rc = if ok { 0 } else { 2 };
        return Ok((
            rc,
            json!({
                "ok": ok,
                "schema": BUILD_DEMO_SCHEMA,
                "dry_run": opts.dry_run,
                "target": opts.target,
                "zero_mac_tbd_mode": opts.target == "ios-sim-arm64",
                "source_dir": src.source_dir,
                "demo_c_file": src.demo_c_file,
                "tbd_file": tbd_path,
                "shim": abs_shim,
                "shim_inspection": shim_inspection,
                "output": output_path,
                "compiler": compiler_cmd,
                "compiler_kind": compiler_kind,
                "linker": linker_cmd,
                "linker_kind": linker_kind,
                "minos": minos_out,
                "rpaths": effective_rpaths,
                "compile_argv": compile_argv,
                "link_argv": link_argv,
                "argv": argv,
                "arch": Value::Null,
                "platform": Value::Null,
                "filetype": Value::Null,
                "encrypted": false,
                "macho": Value::Null,
                "returncode": rc,
                "stdout": "",
                "stderr": "",
                "warnings": warnings,
                "errors": errors,
            }),
        ));
    }

    if let Some(parent) = Path::new(&output_path).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating output directory: {e}"))?;
    }

    let mut stdout_parts = String::new();
    let mut stderr_parts = String::new();
    let cmd_rc: i32;

    if opts.target == "ios-sim-arm64" {
        let tmpdir = TempDirGuard::new("onix-direct-demo-build-")?;
        let obj_path = tmpdir
            .path()
            .join("onix_direct_demo_app.o")
            .to_string_lossy()
            .into_owned();
        let params = DemoStepParams {
            effective_compiler: &effective_compiler,
            effective_linker: &effective_linker,
            minos: opts.minos,
            source_dir: src.source_dir.as_deref().unwrap_or_default(),
            demo_c_file: src.demo_c_file.as_deref().unwrap_or_default(),
            effective_rpaths: &effective_rpaths,
            output_path: &output_path,
            shim_eff: abs_shim.as_deref().unwrap_or("libonix_direct_surface.dylib"),
            tbd_eff: tbd_path.as_deref().unwrap_or("libSystem.B.tbd"),
        };
        let (c_a, l_a) = build_demo_steps_inner(&params, &obj_path);
        argv = c_a.clone();
        argv.push("&&".to_owned());
        argv.extend(l_a.clone());
        compile_argv = c_a;
        link_argv = l_a;

        let (rc_c, out_c, err_c) = run_cmd_capture(&compile_argv)?;
        stdout_parts.push_str(&out_c);
        stderr_parts.push_str(&err_c);
        if rc_c == 0 {
            let (rc_l, out_l, err_l) = run_cmd_capture(&link_argv)?;
            stdout_parts.push_str(&out_l);
            stderr_parts.push_str(&err_l);
            cmd_rc = rc_l;
        } else {
            cmd_rc = rc_c;
        }
    } else {
        let (rc_s, out_s, err_s) = run_cmd_capture(&argv)?;
        stdout_parts.push_str(&out_s);
        stderr_parts.push_str(&err_s);
        cmd_rc = rc_s;
    }

    let mut build_errors: Vec<String> = Vec::new();
    let mut macho_out: Option<Value> = None;
    let mut arch_out: Option<String> = None;
    let mut platform_out: Option<String> = None;
    let mut filetype_out: Option<String> = None;
    let mut encrypted_out = false;

    if cmd_rc != 0 {
        build_errors.push(format!(
            "Demo compilation/linking failed with exit code {cmd_rc}"
        ));
    } else if !Path::new(&output_path).is_file() {
        build_errors.push(format!(
            "Compiler exited 0 but output file missing: {output_path}"
        ));
    } else if opts.target == "ios-sim-arm64" {
        match parse_macho_file(Path::new(&output_path)) {
            Ok(macho) => {
                if let Some(primary) = macho.slices.first() {
                    arch_out = Some(primary.arch.clone());
                    platform_out = Some(primary.platform.clone());
                    filetype_out = Some(primary.filetype.clone());
                    encrypted_out = macho.slices.iter().any(|s| s.encrypted);
                    if primary.filetype != "MH_EXECUTE" {
                        build_errors
                            .push(format!("Expected MH_EXECUTE, got {}", primary.filetype));
                    }
                    if primary.arch != "arm64" {
                        build_errors.push(format!("Expected arm64, got {}", primary.arch));
                    }
                    if primary.platform_id != Some(PLATFORM_IOSSIMULATOR) {
                        build_errors.push(format!(
                            "Expected PLATFORM_IOSSIMULATOR=7, got {}",
                            primary.platform
                        ));
                    }
                    if encrypted_out {
                        build_errors.push(
                            "Demo binary unexpectedly marked encrypted (cryptid != 0)".to_owned(),
                        );
                    }
                } else {
                    build_errors.push("Output Mach-O contains no slices".to_owned());
                }
                macho_out = serde_json::to_value(&macho).ok();
            }
            Err(exc) => {
                build_errors.push(format!("Failed to validate output Mach-O: {exc}"));
            }
        }
    } else {
        let bytes = fs::read(&output_path).unwrap_or_default();
        if bytes.get(0..4) != Some(b"\x7fELF") {
            build_errors.push(format!(
                "Expected ELF executable for linux-hosttest, got magic {:?}",
                bytes.get(0..4)
            ));
        }
    }

    let ok = cmd_rc == 0 && build_errors.is_empty();
    let rc = if ok {
        0
    } else if cmd_rc != 0 {
        cmd_rc
    } else {
        2
    };

    Ok((
        rc,
        json!({
            "ok": ok,
            "schema": BUILD_DEMO_SCHEMA,
            "dry_run": false,
            "target": opts.target,
            "zero_mac_tbd_mode": opts.target == "ios-sim-arm64",
            "source_dir": src.source_dir,
            "demo_c_file": src.demo_c_file,
            "tbd_file": tbd_path,
            "shim": abs_shim,
            "shim_inspection": shim_inspection,
            "output": output_path,
            "compiler": compiler_cmd,
            "compiler_kind": compiler_kind,
            "linker": linker_cmd,
            "linker_kind": linker_kind,
            "minos": minos_out,
            "rpaths": effective_rpaths,
            "compile_argv": compile_argv,
            "link_argv": link_argv,
            "argv": argv,
            "arch": arch_out,
            "platform": platform_out,
            "filetype": filetype_out,
            "encrypted": encrypted_out,
            "macho": macho_out,
            "returncode": cmd_rc,
            "stdout": stdout_parts,
            "stderr": stderr_parts,
            "warnings": warnings,
            "errors": build_errors,
        }),
    ))
}
