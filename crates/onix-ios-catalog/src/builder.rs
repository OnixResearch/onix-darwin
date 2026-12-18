// SPDX-License-Identifier: Apache-2.0
//! Zero-Mac local cross-compile build planner, executor, Mach-O stub packager,
//! and `--watch` hot-reload loop (`build-local`).

use crate::error::{
    CATALOG_SCHEMA, CatalogError, TempDir, VERSION, abs_path, rel_path_str, resolve_onix_ios_bin,
    shell_join, shell_quote,
};
use crate::macho::{
    build_macho_arm64_simulator_stub, plist_value_to_json, validate_arm64_simulator_bundle,
};
use crate::project::{
    AvailableToolchains, CLEANROOM_LIBSYSTEM_TBD_SYMBOLS, IGNORED_PROJECT_DIRS, ProjectInfo,
    SdkInfo, ZeroMacBuildParams, assemble_app_bundle_metadata, build_bundle_info_plist_dict,
    build_remote_mac_fallback, build_zero_mac_clang_commands, detect_local_toolchains,
    discover_ios_sdk, inspect_ios_project, lld_darwin_prefix, render_cleanroom_libsystem_tbd,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

pub struct BuildLocalArgs {
    pub project_dir: String,
    pub out: Option<String>,
    pub name: Option<String>,
    pub bundle_id: Option<String>,
    pub scheme: Option<String>,
    pub ios_version: String,
    pub toolchain: String,
    pub sdk: Option<String>,
    pub clang_bin: Option<String>,
    pub lld_bin: Option<String>,
    pub swiftc_bin: Option<String>,
    pub zig_bin: Option<String>,
    pub ssh_bin: Option<String>,
    pub plist_format: String,
    pub emit_macho_stub: bool,
    pub remote_mac: Option<String>,
    pub watch: bool,
    pub watch_once: bool,
    pub watch_wait_change: bool,
    pub watch_interval: f64,
    pub watch_timeout: f64,
    pub on_rebuild: Option<String>,
    pub onix_ios_bin: Option<String>,
    pub device: String,
    pub dry_run: bool,
    pub json: bool,
}

struct BuildPlan {
    strategy: String,
    zero_mac_tbd_mode: bool,
    output_bundle: PathBuf,
    executable_path: PathBuf,
    obj_dir: PathBuf,
    plist_format: String,
    commands: Vec<Vec<String>>,
    default_deploy_command: Vec<String>,
    remote_mac_fallback: Value,
    diagnostics: Vec<String>,
    json_value: Value,
}

fn plan_local_build(
    project: &ProjectInfo,
    args: &BuildLocalArgs,
    sdk: &SdkInfo,
    tools: &AvailableToolchains,
    onix_ios_bin: &str,
    ssh_bin: &str,
) -> BuildPlan {
    let app_name = &project.name;
    let app_bundle = if let Some(out_path) = &args.out {
        let out_abs = abs_path(out_path);
        if out_abs.to_string_lossy().ends_with(".app") {
            out_abs
        } else {
            out_abs.join(format!("{app_name}.app"))
        }
    } else {
        project
            .dir
            .join(".onix-build")
            .join(format!("{app_name}.app"))
    };

    let exec_out = app_bundle.join(app_name);
    let obj_dir = app_bundle.parent().unwrap_or(Path::new(".")).join("obj");
    let target_triple = &project.target_triple;
    let ios_ver = &project.ios_version;
    let sdk_dir_for_cmd = sdk
        .path
        .as_deref()
        .unwrap_or("<IOS_SIMULATOR_SDK_OR_RUNTIMEROOT>");

    let swift_sources = &project.swift_sources;
    let mut c_objc_sources: Vec<PathBuf> = project.objc_sources.clone();
    c_objc_sources.extend(project.c_sources.iter().cloned());

    let selected = if args.emit_macho_stub {
        "macho-stub"
    } else if args.toolchain != "auto" {
        args.toolchain.as_str()
    } else if !swift_sources.is_empty() && c_objc_sources.is_empty() {
        "swiftc"
    } else if !c_objc_sources.is_empty() && swift_sources.is_empty() {
        if tools.clang.is_some() {
            "clang"
        } else if tools.zig.is_some() {
            "zig"
        } else {
            "clang"
        }
    } else if !swift_sources.is_empty() && !c_objc_sources.is_empty() {
        if tools.swiftc.is_some() {
            "swiftc"
        } else if tools.clang.is_some() {
            "clang"
        } else {
            "swiftc"
        }
    } else if tools.clang.is_some() {
        "clang"
    } else if tools.swiftc.is_some() {
        "swiftc"
    } else {
        "zig"
    };

    let mut commands: Vec<Vec<String>> = Vec::new();
    let mut diagnostics: Vec<String> = Vec::new();
    let mut ready = false;
    let mut strategy = "diagnostic-plan".to_string();
    let mut zero_mac_tbd_mode = false;

    match selected {
        "macho-stub" => {
            ready = true;
            strategy = "macho-stub".to_string();
            diagnostics.push(format!(
                "Pure-Rust arm64 PLATFORM_IOSSIMULATOR Mach-O stub packager enabled (target={target_triple})."
            ));
        }
        "swiftc" => {
            let swiftc_path = tools.swiftc.as_deref().unwrap_or("swiftc");
            let mut cmd = vec![
                swiftc_path.to_string(),
                "-target".to_string(),
                target_triple.clone(),
                "-sdk".to_string(),
                sdk_dir_for_cmd.to_string(),
                "-F".to_string(),
                Path::new(sdk_dir_for_cmd)
                    .join("System")
                    .join("Library")
                    .join("Frameworks")
                    .to_string_lossy()
                    .into_owned(),
                "-L".to_string(),
                Path::new(sdk_dir_for_cmd)
                    .join("usr")
                    .join("lib")
                    .to_string_lossy()
                    .into_owned(),
            ];
            for inc in &project.include_dirs {
                cmd.push("-I".to_string());
                cmd.push(inc.to_string_lossy().into_owned());
            }
            let mut needs_parse_as_lib = swift_sources.len() > 1;
            if !needs_parse_as_lib {
                for src in swift_sources {
                    if fs::read_to_string(src).is_ok_and(|s| s.contains("@main")) {
                        needs_parse_as_lib = true;
                        break;
                    }
                }
            }
            if needs_parse_as_lib {
                cmd.push("-parse-as-library".to_string());
            }
            cmd.push("-o".to_string());
            cmd.push(exec_out.to_string_lossy().into_owned());
            for src in swift_sources {
                cmd.push(src.to_string_lossy().into_owned());
            }
            commands.push(cmd);

            if tools.swiftc.is_none() {
                diagnostics.push(
                    "Linux `swiftc` not found on PATH (install Swift toolchain + Swift SDK for iOS Simulator)."
                        .to_string(),
                );
            }
            if !sdk.found {
                diagnostics.push(
                    "No iOS Simulator SDK / RuntimeRoot discovered (pass --sdk <DIR> or set X86SIM_DATA)."
                        .to_string(),
                );
            }
            if swift_sources.is_empty() {
                diagnostics.push("No .swift source files found in project directory.".to_string());
            }
            ready = tools.swiftc.is_some() && sdk.found && !swift_sources.is_empty();
            if ready {
                strategy = "local-swiftc".to_string();
            }
        }
        "clang" => {
            let clang_path = tools.clang.as_deref().unwrap_or("clang");
            let lld_path = tools.ld64_lld.as_deref();
            let sdk_absent = !sdk.found && sdk.source != "explicit-missing";
            let pure_c_sources = &project.c_sources;
            let can_zero_mac_tbd = sdk_absent
                && !pure_c_sources.is_empty()
                && project.objc_sources.is_empty()
                && tools.clang.is_some()
                && lld_path.is_some();

            if can_zero_mac_tbd && let Some(lld) = lld_path {
                zero_mac_tbd_mode = true;
                let (_tbd, zero_cmds) = build_zero_mac_clang_commands(&ZeroMacBuildParams {
                    clang_path,
                    lld_path: lld,
                    target_triple,
                    ios_ver,
                    c_sources: pure_c_sources,
                    include_dirs: &project.include_dirs,
                    work_dir: Path::new("<TMP_BUILD_DIR>"),
                    exec_out: &exec_out,
                });
                commands = zero_cmds;
                ready = true;
                strategy = "local-clang-lld-zero-mac".to_string();
                diagnostics.push(format!(
                    "Zero-Mac clean-room libSystem.B.tbd mode enabled (target={target_triple}; no Apple SDK required)."
                ));
            } else {
                if let Some(lld) = lld_path {
                    let mut objs: Vec<String> = Vec::new();
                    for (idx, src) in c_objc_sources.iter().enumerate() {
                        let base = src
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "unit.c".to_string());
                        let obj = obj_dir
                            .join(format!("unit_{idx}_{base}.o"))
                            .to_string_lossy()
                            .into_owned();
                        objs.push(obj.clone());

                        let mut c_cmd = vec![
                            clang_path.to_string(),
                            "-target".to_string(),
                            target_triple.clone(),
                            "-isysroot".to_string(),
                            sdk_dir_for_cmd.to_string(),
                        ];
                        for inc in &project.include_dirs {
                            c_cmd.push("-I".to_string());
                            c_cmd.push(inc.to_string_lossy().into_owned());
                        }
                        let src_low = src.to_string_lossy().to_ascii_lowercase();
                        if src_low.ends_with(".m") || src_low.ends_with(".mm") {
                            c_cmd.push("-fobjc-arc".to_string());
                        }
                        c_cmd.extend([
                            "-c".to_string(),
                            src.to_string_lossy().into_owned(),
                            "-o".to_string(),
                            obj,
                        ]);
                        commands.push(c_cmd);
                    }

                    let mut l_cmd = lld_darwin_prefix(lld);
                    l_cmd.extend([
                        "-arch".to_string(),
                        "arm64".to_string(),
                        "-platform_version".to_string(),
                        "ios-simulator".to_string(),
                        ios_ver.clone(),
                        ios_ver.clone(),
                        "-syslibroot".to_string(),
                        sdk_dir_for_cmd.to_string(),
                        "-F".to_string(),
                        Path::new(sdk_dir_for_cmd)
                            .join("System")
                            .join("Library")
                            .join("Frameworks")
                            .to_string_lossy()
                            .into_owned(),
                        "-L".to_string(),
                        Path::new(sdk_dir_for_cmd)
                            .join("usr")
                            .join("lib")
                            .to_string_lossy()
                            .into_owned(),
                        "-o".to_string(),
                        exec_out.to_string_lossy().into_owned(),
                    ]);
                    l_cmd.extend(objs);
                    l_cmd.push("-lSystem".to_string());
                    if !project.objc_sources.is_empty() {
                        l_cmd.extend(
                            ["-framework", "Foundation", "-framework", "UIKit"]
                                .into_iter()
                                .map(String::from),
                        );
                    }
                    commands.push(l_cmd);
                } else {
                    let mut c_cmd = vec![
                        clang_path.to_string(),
                        "-target".to_string(),
                        target_triple.clone(),
                        "-isysroot".to_string(),
                        sdk_dir_for_cmd.to_string(),
                    ];
                    for inc in &project.include_dirs {
                        c_cmd.push("-I".to_string());
                        c_cmd.push(inc.to_string_lossy().into_owned());
                    }
                    if !project.objc_sources.is_empty() {
                        c_cmd.extend(
                            [
                                "-fobjc-arc",
                                "-framework",
                                "Foundation",
                                "-framework",
                                "UIKit",
                            ]
                            .into_iter()
                            .map(String::from),
                        );
                    }
                    c_cmd.extend([
                        "-F".to_string(),
                        Path::new(sdk_dir_for_cmd)
                            .join("System")
                            .join("Library")
                            .join("Frameworks")
                            .to_string_lossy()
                            .into_owned(),
                        "-L".to_string(),
                        Path::new(sdk_dir_for_cmd)
                            .join("usr")
                            .join("lib")
                            .to_string_lossy()
                            .into_owned(),
                        "-o".to_string(),
                        exec_out.to_string_lossy().into_owned(),
                    ]);
                    for src in &c_objc_sources {
                        c_cmd.push(src.to_string_lossy().into_owned());
                    }
                    commands.push(c_cmd);
                }

                if tools.clang.is_none() {
                    diagnostics.push("`clang` not found on PATH.".to_string());
                }
                if sdk_absent
                    && !pure_c_sources.is_empty()
                    && project.objc_sources.is_empty()
                    && lld_path.is_none()
                {
                    diagnostics.push(
                        "`ld64.lld` not found on PATH (required for Zero-Mac libSystem.B.tbd cross-linking without an Apple SDK)."
                            .to_string(),
                    );
                }
                if !sdk.found {
                    diagnostics.push(
                        "No iOS Simulator SDK / RuntimeRoot discovered (pass --sdk <DIR> or set X86SIM_DATA)."
                            .to_string(),
                    );
                }
                if c_objc_sources.is_empty() {
                    diagnostics.push(
                        "No C/ObjC (.c/.m/.mm/.cpp) sources found; Swift projects require --toolchain swiftc, --emit-macho-stub, or --remote-mac."
                            .to_string(),
                    );
                }
                ready = tools.clang.is_some() && sdk.found && !c_objc_sources.is_empty();
                if ready {
                    strategy = if lld_path.is_some() {
                        "local-clang-lld".to_string()
                    } else {
                        "local-clang".to_string()
                    };
                }
            }
        }
        "zig" => {
            let zig_path = tools.zig.as_deref().unwrap_or("zig");
            let mut z_cmd = vec![
                zig_path.to_string(),
                "cc".to_string(),
                "-target".to_string(),
                "aarch64-ios-simulator".to_string(),
                "-isysroot".to_string(),
                sdk_dir_for_cmd.to_string(),
                "-F".to_string(),
                Path::new(sdk_dir_for_cmd)
                    .join("System")
                    .join("Library")
                    .join("Frameworks")
                    .to_string_lossy()
                    .into_owned(),
                "-L".to_string(),
                Path::new(sdk_dir_for_cmd)
                    .join("usr")
                    .join("lib")
                    .to_string_lossy()
                    .into_owned(),
                "-o".to_string(),
                exec_out.to_string_lossy().into_owned(),
            ];
            for src in &c_objc_sources {
                z_cmd.push(src.to_string_lossy().into_owned());
            }
            commands.push(z_cmd);

            if tools.zig.is_none() {
                diagnostics.push("`zig` not found on PATH.".to_string());
            }
            if !sdk.found {
                diagnostics.push(
                    "No iOS Simulator SDK / RuntimeRoot discovered (pass --sdk <DIR> or set X86SIM_DATA)."
                        .to_string(),
                );
            }
            if c_objc_sources.is_empty() {
                diagnostics.push("No C/ObjC sources found for `zig cc` backend.".to_string());
            }
            ready = tools.zig.is_some() && sdk.found && !c_objc_sources.is_empty();
            if ready {
                strategy = "local-zig".to_string();
            }
        }
        _ => {}
    }

    let remote_fallback =
        build_remote_mac_fallback(project, args.remote_mac.as_deref(), &app_bundle, ssh_bin);
    if !ready {
        if let Some(rm) = &args.remote_mac {
            strategy = "remote-mac-fallback".to_string();
            diagnostics.push(format!(
                "Local SDK/toolchain unavailable on Linux; automatic fallback configured for remote Mac '{rm}' via SSH xcodebuild."
            ));
        } else {
            diagnostics.push(
                "Remediation: supply --sdk <DIR> (or X86SIM_DATA runtime), use --emit-macho-stub for CI/bundle validation, or pass --remote-mac <HOST> for SSH xcodebuild."
                    .to_string(),
            );
        }
    }

    let default_deploy_cmd = vec![
        onix_ios_bin.to_string(),
        "--install-app".to_string(),
        app_bundle.to_string_lossy().into_owned(),
        "--open".to_string(),
        project.bundle_id.clone(),
    ];

    let plist_preview =
        plist_value_to_json(&plist::Value::Dictionary(build_bundle_info_plist_dict(project)));

    let json_value = json!({
        "ok": true,
        "schema": CATALOG_SCHEMA,
        "version": VERSION,
        "action": "build-local",
        "target_triple": target_triple,
        "strategy": strategy,
        "zero_mac_tbd_mode": zero_mac_tbd_mode,
        "ready": ready,
        "project": project.to_json(),
        "sdk": sdk.to_json(),
        "toolchain": {
            "requested": args.toolchain,
            "selected": selected,
            "available": tools.to_json(),
            "ready": ready,
        },
        "output_bundle": app_bundle.to_string_lossy(),
        "executable_path": exec_out.to_string_lossy(),
        "obj_dir": obj_dir.to_string_lossy(),
        "plist_format": args.plist_format,
        "info_plist_preview": plist_preview,
        "commands": commands,
        "remote_mac_fallback": remote_fallback,
        "watch": {
            "enabled": args.watch,
            "once": args.watch_once,
            "interval_s": args.watch_interval,
            "default_deploy_command": default_deploy_cmd,
            "on_rebuild": args.on_rebuild,
            "device": args.device,
        },
        "diagnostics": diagnostics,
    });

    BuildPlan {
        strategy,
        zero_mac_tbd_mode,
        output_bundle: app_bundle,
        executable_path: exec_out,
        obj_dir,
        plist_format: args.plist_format.clone(),
        commands,
        default_deploy_command: default_deploy_cmd,
        remote_mac_fallback: remote_fallback,
        diagnostics,
        json_value,
    }
}

struct BuildOutput {
    strategy: String,
    zero_mac_tbd_mode: bool,
    output_bundle: PathBuf,
    executable_path: PathBuf,
    info_plist_path: PathBuf,
    plist_format: String,
    icon_path: Option<PathBuf>,
    executed_commands: Vec<Vec<String>>,
    validation: Value,
}

fn run_subprocess_step(cmd: &[String]) -> Result<(i32, String, String), CatalogError> {
    let output = Command::new(&cmd[0])
        .args(&cmd[1..])
        .output()
        .map_err(|e| CatalogError::new(format!("Failed to execute '{}': {e}", cmd[0]), 1))?;
    let code = output.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Ok((code, stdout, stderr))
}

fn mark_executable(path: &Path) -> Result<(), CatalogError> {
    let meta = fs::metadata(path)
        .map_err(|e| CatalogError::new(format!("Failed to stat '{}': {e}", path.display()), 1))?;
    let mut perms = meta.permissions();
    perms.set_mode(perms.mode() | 0o111);
    fs::set_permissions(path, perms)
        .map_err(|e| CatalogError::new(format!("Failed to chmod '{}': {e}", path.display()), 1))
}

fn run_local_build_once(
    plan: &BuildPlan,
    project: &ProjectInfo,
    tools: &AvailableToolchains,
) -> Result<BuildOutput, CatalogError> {
    let app_bundle = &plan.output_bundle;
    let exec_out = &plan.executable_path;

    if plan.strategy == "macho-stub" {
        fs::create_dir_all(app_bundle).map_err(|e| {
            CatalogError::new(
                format!("Failed creating bundle dir '{}': {e}", app_bundle.display()),
                1,
            )
        })?;
        let stub_bytes = build_macho_arm64_simulator_stub(&project.ios_version);
        fs::write(exec_out, &stub_bytes).map_err(|e| {
            CatalogError::new(
                format!("Failed writing stub '{}': {e}", exec_out.display()),
                1,
            )
        })?;
        let _ = fs::set_permissions(exec_out, fs::Permissions::from_mode(0o755));
        let meta = assemble_app_bundle_metadata(app_bundle, project, &plan.plist_format)?;
        let validation = validate_arm64_simulator_bundle(app_bundle)?;
        return Ok(BuildOutput {
            strategy: plan.strategy.clone(),
            zero_mac_tbd_mode: false,
            output_bundle: app_bundle.clone(),
            executable_path: exec_out.clone(),
            info_plist_path: meta.info_plist_path,
            plist_format: meta.plist_format,
            icon_path: meta.icon_path,
            executed_commands: Vec::new(),
            validation,
        });
    }

    if plan.strategy == "local-clang-lld-zero-mac" {
        fs::create_dir_all(app_bundle).map_err(|e| {
            CatalogError::new(
                format!("Failed creating bundle dir '{}': {e}", app_bundle.display()),
                1,
            )
        })?;
        let (Some(clang_path), Some(lld_path)) =
            (tools.clang.as_deref(), tools.ld64_lld.as_deref())
        else {
            return Err(CatalogError::new(
                "Zero-Mac libSystem.B.tbd mode requires both `clang` and `ld64.lld` on PATH.",
                1,
            ));
        };

        let mut executed_log: Vec<Value> = Vec::new();
        let mut executed_cmds: Vec<Vec<String>> = Vec::new();
        {
            let tmp = TempDir::new("onix-ios-zero-mac-")?;
            let (tbd_path, cmds) = build_zero_mac_clang_commands(&ZeroMacBuildParams {
                clang_path,
                lld_path,
                target_triple: &project.target_triple,
                ios_ver: &project.ios_version,
                c_sources: &project.c_sources,
                include_dirs: &project.include_dirs,
                work_dir: tmp.path(),
                exec_out,
            });
            fs::write(
                &tbd_path,
                render_cleanroom_libsystem_tbd(CLEANROOM_LIBSYSTEM_TBD_SYMBOLS),
            )
            .map_err(|e| {
                CatalogError::new(format!("Failed writing '{}': {e}", tbd_path.display()), 1)
            })?;

            for cmd in cmds {
                let (rc, stdout, stderr) = run_subprocess_step(&cmd)?;
                executed_log.push(json!({
                    "command": cmd,
                    "returncode": rc,
                    "stdout": stdout,
                    "stderr": stderr,
                }));
                if rc != 0 {
                    let detail = if !stderr.trim().is_empty() {
                        stderr.trim().to_string()
                    } else {
                        stdout.trim().to_string()
                    };
                    return Err(CatalogError::with_details(
                        format!(
                            "Zero-Mac cross-compile step failed (exit {rc}): {}\n{detail}",
                            shell_join(&cmd)
                        ),
                        rc,
                        json!({"executed_commands": executed_log, "plan": plan.json_value}),
                    ));
                }
                executed_cmds.push(cmd);
            }
        }

        if !exec_out.is_file() {
            return Err(CatalogError::with_details(
                format!(
                    "Zero-Mac toolchain succeeded but did not produce expected executable '{}'.",
                    exec_out.display()
                ),
                1,
                json!({"executed_commands": executed_log}),
            ));
        }
        mark_executable(exec_out)?;
        let meta = assemble_app_bundle_metadata(app_bundle, project, &plan.plist_format)?;
        let validation = validate_arm64_simulator_bundle(app_bundle)?;
        return Ok(BuildOutput {
            strategy: plan.strategy.clone(),
            zero_mac_tbd_mode: true,
            output_bundle: app_bundle.clone(),
            executable_path: exec_out.clone(),
            info_plist_path: meta.info_plist_path,
            plist_format: meta.plist_format,
            icon_path: meta.icon_path,
            executed_commands: executed_cmds,
            validation,
        });
    }

    if matches!(
        plan.strategy.as_str(),
        "local-swiftc" | "local-clang-lld" | "local-clang" | "local-zig"
    ) {
        fs::create_dir_all(app_bundle).map_err(|e| {
            CatalogError::new(
                format!("Failed creating bundle dir '{}': {e}", app_bundle.display()),
                1,
            )
        })?;
        if plan.strategy == "local-clang-lld" {
            fs::create_dir_all(&plan.obj_dir).map_err(|e| {
                CatalogError::new(
                    format!("Failed creating obj dir '{}': {e}", plan.obj_dir.display()),
                    1,
                )
            })?;
        }

        let mut executed_log: Vec<Value> = Vec::new();
        let mut executed_cmds: Vec<Vec<String>> = Vec::new();
        for cmd in &plan.commands {
            let (rc, stdout, stderr) = run_subprocess_step(cmd)?;
            executed_log.push(json!({
                "command": cmd,
                "returncode": rc,
                "stdout": stdout,
                "stderr": stderr,
            }));
            if rc != 0 {
                let detail = if !stderr.trim().is_empty() {
                    stderr.trim().to_string()
                } else {
                    stdout.trim().to_string()
                };
                return Err(CatalogError::with_details(
                    format!(
                        "Local cross-compile step failed (exit {rc}): {}\n{detail}",
                        shell_join(cmd)
                    ),
                    rc,
                    json!({"executed_commands": executed_log, "plan": plan.json_value}),
                ));
            }
            executed_cmds.push(cmd.clone());
        }

        if !exec_out.is_file() {
            return Err(CatalogError::with_details(
                format!(
                    "Toolchain succeeded but did not produce expected executable '{}'.",
                    exec_out.display()
                ),
                1,
                json!({"executed_commands": executed_log}),
            ));
        }
        mark_executable(exec_out)?;
        let meta = assemble_app_bundle_metadata(app_bundle, project, &plan.plist_format)?;
        let validation = validate_arm64_simulator_bundle(app_bundle)?;
        return Ok(BuildOutput {
            strategy: plan.strategy.clone(),
            zero_mac_tbd_mode: false,
            output_bundle: app_bundle.clone(),
            executable_path: exec_out.clone(),
            info_plist_path: meta.info_plist_path,
            plist_format: meta.plist_format,
            icon_path: meta.icon_path,
            executed_commands: executed_cmds,
            validation,
        });
    }

    if plan.strategy == "remote-mac-fallback" {
        fs::create_dir_all(app_bundle).map_err(|e| {
            CatalogError::new(
                format!("Failed creating bundle dir '{}': {e}", app_bundle.display()),
                1,
            )
        })?;
        let extract_vec = |key: &str| -> Vec<String> {
            plan.remote_mac_fallback[key]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let steps = [
            extract_vec("rsync_push"),
            extract_vec("ssh_command"),
            extract_vec("rsync_pull"),
        ];
        let mut executed_log: Vec<Value> = Vec::new();
        let mut executed_cmds: Vec<Vec<String>> = Vec::new();
        for step_cmd in steps {
            let (rc, stdout, stderr) = run_subprocess_step(&step_cmd)?;
            executed_log.push(json!({
                "command": step_cmd,
                "returncode": rc,
                "stdout": stdout,
                "stderr": stderr,
            }));
            if rc != 0 {
                let detail = if !stderr.trim().is_empty() {
                    stderr.trim().to_string()
                } else {
                    stdout.trim().to_string()
                };
                return Err(CatalogError::with_details(
                    format!(
                        "Remote Mac fallback step failed (exit {rc}): {}\n{detail}",
                        shell_join(&step_cmd)
                    ),
                    rc,
                    json!({
                        "executed_commands": executed_log,
                        "remote_mac_fallback": plan.remote_mac_fallback,
                    }),
                ));
            }
            executed_cmds.push(step_cmd);
        }
        let validation = validate_arm64_simulator_bundle(app_bundle)?;
        let exec_path = PathBuf::from(
            validation["executable_path"]
                .as_str()
                .unwrap_or(&exec_out.to_string_lossy()),
        );
        return Ok(BuildOutput {
            strategy: plan.strategy.clone(),
            zero_mac_tbd_mode: false,
            output_bundle: app_bundle.clone(),
            executable_path: exec_path,
            info_plist_path: app_bundle.join("Info.plist"),
            plist_format: plan.plist_format.clone(),
            icon_path: None,
            executed_commands: executed_cmds,
            validation,
        });
    }

    Err(CatalogError::with_details(
        format!(
            "Cannot build locally on Linux: {}",
            plan.diagnostics.join(" ")
        ),
        1,
        json!({
            "target_triple": plan.json_value["target_triple"],
            "sdk": plan.json_value["sdk"],
            "toolchain": plan.json_value["toolchain"],
            "remote_mac_fallback": plan.remote_mac_fallback,
            "diagnostics": plan.diagnostics,
        }),
    ))
}

pub fn snapshot_project_mtimes(project_dir: &Path) -> BTreeMap<String, (i128, u64)> {
    let mut snap = BTreeMap::new();
    walk_snapshot_mtimes(project_dir, project_dir, &mut snap);
    snap
}

fn walk_snapshot_mtimes(base: &Path, dir: &Path, snap: &mut BTreeMap<String, (i128, u64)>) {
    const WATCH_EXTS: &[&str] = &[
        ".swift", ".m", ".mm", ".c", ".cc", ".cpp", ".cxx", ".h", ".hpp", ".plist", ".png",
    ];
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(String, PathBuf, bool)> = rd
        .flatten()
        .map(|e| {
            let p = e.path();
            let is_dir = p.is_dir();
            (e.file_name().to_string_lossy().into_owned(), p, is_dir)
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path, is_dir) in entries {
        if is_dir {
            if IGNORED_PROJECT_DIRS.contains(&name.as_str()) || name.ends_with(".app") {
                continue;
            }
            walk_snapshot_mtimes(base, &path, snap);
        } else {
            let low = name.to_ascii_lowercase();
            let watched = WATCH_EXTS.iter().any(|ext| low.ends_with(ext))
                || name == "Info.plist"
                || name == "Package.swift";
            if watched && let Ok(meta) = fs::metadata(&path) {
                let mtime_ns =
                    (meta.mtime() as i128) * 1_000_000_000i128 + (meta.mtime_nsec() as i128);
                snap.insert(rel_path_str(&path, base), (mtime_ns, meta.len()));
            }
        }
    }
}

fn diff_mtime_snapshots(
    before: &BTreeMap<String, (i128, u64)>,
    after: &BTreeMap<String, (i128, u64)>,
) -> Vec<String> {
    let mut keys: BTreeSet<&String> = BTreeSet::new();
    keys.extend(before.keys());
    keys.extend(after.keys());
    let mut changed = Vec::new();
    for k in keys {
        if before.get(k) != after.get(k) {
            changed.push(k.clone());
        }
    }
    changed
}

struct RebuildHookParams<'a> {
    on_rebuild: Option<&'a str>,
    default_deploy_cmd: &'a [String],
    app_bundle: &'a Path,
    bundle_id: &'a str,
    app_name: &'a str,
    project_dir: &'a Path,
    rebuild_count: usize,
}

fn run_rebuild_hook(params: &RebuildHookParams<'_>) -> Result<Value, CatalogError> {
    let bundle_str = params.app_bundle.to_string_lossy().into_owned();
    let proj_str = params.project_dir.to_string_lossy().into_owned();
    let count_str = params.rebuild_count.to_string();

    let (mode, cmd_json, output) = if let Some(template) = params.on_rebuild {
        let rendered = template
            .replace("{bundle}", &shell_quote(&bundle_str))
            .replace("{bundle_id}", &shell_quote(params.bundle_id))
            .replace("{app_name}", &shell_quote(params.app_name))
            .replace("{project_dir}", &shell_quote(&proj_str));
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(&rendered)
            .env("ONIX_APP_BUNDLE", &bundle_str)
            .env("ONIX_BUNDLE_ID", params.bundle_id)
            .env("ONIX_APP_NAME", params.app_name)
            .env("ONIX_PROJECT_DIR", &proj_str)
            .env("ONIX_REBUILD_COUNT", &count_str)
            .output()
            .map_err(|e| CatalogError::new(format!("Failed running rebuild hook: {e}"), 1))?;
        ("on-rebuild", Value::String(rendered), out)
    } else {
        let out = Command::new(&params.default_deploy_cmd[0])
            .args(&params.default_deploy_cmd[1..])
            .env("ONIX_APP_BUNDLE", &bundle_str)
            .env("ONIX_BUNDLE_ID", params.bundle_id)
            .env("ONIX_APP_NAME", params.app_name)
            .env("ONIX_PROJECT_DIR", &proj_str)
            .env("ONIX_REBUILD_COUNT", &count_str)
            .output()
            .map_err(|e| CatalogError::new(format!("Failed running deploy hook: {e}"), 1))?;
        ("onix-ios-deploy", json!(params.default_deploy_cmd), out)
    };

    let rc = output.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let hook_res = json!({
        "mode": mode,
        "command": cmd_json,
        "returncode": rc,
        "stdout": stdout,
        "stderr": stderr,
    });
    if rc != 0 {
        let msg_detail = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else {
            stdout.trim().to_string()
        };
        return Err(CatalogError::with_details(
            format!("Rebuild hook failed with exit code {rc}: {msg_detail}"),
            rc,
            json!({"rebuild_hook": hook_res}),
        ));
    }
    Ok(hook_res)
}

pub fn cmd_build_local(args: &BuildLocalArgs) -> Result<i32, CatalogError> {
    let mut project = inspect_ios_project(
        &args.project_dir,
        args.name.as_deref(),
        args.bundle_id.as_deref(),
        args.scheme.as_deref(),
        Some(args.ios_version.as_str()),
    )?;
    let sdk = discover_ios_sdk(args.sdk.as_deref());
    let tools = detect_local_toolchains(
        args.clang_bin.as_deref(),
        args.lld_bin.as_deref(),
        args.swiftc_bin.as_deref(),
        args.zig_bin.as_deref(),
    );
    let onix_ios_bin = resolve_onix_ios_bin(args.onix_ios_bin.as_deref());
    let ssh_bin = args.ssh_bin.as_deref().unwrap_or("ssh");

    let mut plan = plan_local_build(&project, args, &sdk, &tools, &onix_ios_bin, ssh_bin);

    if args.dry_run {
        let mut dry = plan.json_value.clone();
        if let Some(obj) = dry.as_object_mut() {
            obj.insert("dry_run".to_string(), Value::Bool(true));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&dry).expect("serialize json")
        );
        return Ok(0);
    }

    let initial_snap = if args.watch {
        snapshot_project_mtimes(&project.dir)
    } else {
        BTreeMap::new()
    };
    let mut build_res = run_local_build_once(&plan, &project, &tools)?;
    let mut watch_report: Option<Value> = None;

    if args.watch {
        let mut snap = initial_snap;
        let mut rebuild_count = 1usize;
        let mut hook_results: Vec<Value> = Vec::new();
        let mut changed_files: Vec<String> = Vec::new();

        if args.watch_once && !args.watch_wait_change {
            let hook_res = run_rebuild_hook(&RebuildHookParams {
                on_rebuild: args.on_rebuild.as_deref(),
                default_deploy_cmd: &plan.default_deploy_command,
                app_bundle: &build_res.output_bundle,
                bundle_id: &project.bundle_id,
                app_name: &project.name,
                project_dir: &project.dir,
                rebuild_count,
            })?;
            hook_results.push(hook_res);
        } else {
            if !args.watch_wait_change {
                let hook_res = run_rebuild_hook(&RebuildHookParams {
                    on_rebuild: args.on_rebuild.as_deref(),
                    default_deploy_cmd: &plan.default_deploy_command,
                    app_bundle: &build_res.output_bundle,
                    bundle_id: &project.bundle_id,
                    app_name: &project.name,
                    project_dir: &project.dir,
                    rebuild_count,
                })?;
                hook_results.push(hook_res);
            }

            let deadline = if args.watch_once || args.watch_wait_change {
                Some(Instant::now() + Duration::from_secs_f64(args.watch_timeout.max(0.0)))
            } else {
                None
            };
            let interval = Duration::from_secs_f64(args.watch_interval.max(0.01));

            loop {
                thread::sleep(interval);
                let new_snap = snapshot_project_mtimes(&project.dir);
                let diff = diff_mtime_snapshots(&snap, &new_snap);
                if !diff.is_empty() {
                    snap = new_snap;
                    changed_files = diff;
                    project = inspect_ios_project(
                        &args.project_dir,
                        args.name.as_deref(),
                        args.bundle_id.as_deref(),
                        args.scheme.as_deref(),
                        Some(args.ios_version.as_str()),
                    )?;
                    plan = plan_local_build(&project, args, &sdk, &tools, &onix_ios_bin, ssh_bin);
                    build_res = run_local_build_once(&plan, &project, &tools)?;
                    rebuild_count += 1;
                    let hook_res = run_rebuild_hook(&RebuildHookParams {
                        on_rebuild: args.on_rebuild.as_deref(),
                        default_deploy_cmd: &plan.default_deploy_command,
                        app_bundle: &build_res.output_bundle,
                        bundle_id: &project.bundle_id,
                        app_name: &project.name,
                        project_dir: &project.dir,
                        rebuild_count,
                    })?;
                    hook_results.push(hook_res);
                    if args.watch_once {
                        break;
                    }
                }
                if let Some(dl) = deadline
                    && Instant::now() >= dl
                {
                    return Err(CatalogError::new(
                        format!(
                            "Watch timed out after {}s waiting for a source change in {}.",
                            args.watch_timeout,
                            project.dir.display()
                        ),
                        1,
                    ));
                }
            }
        }

        let watched_files: Vec<String> = snap.keys().cloned().collect();
        watch_report = Some(json!({
            "enabled": true,
            "once": args.watch_once,
            "wait_change": args.watch_wait_change,
            "rebuild_count": rebuild_count,
            "watched_files": watched_files,
            "changed_files": changed_files,
            "hook_runs": hook_results,
        }));
    }

    let zero_mac_tbd = build_res.zero_mac_tbd_mode || plan.zero_mac_tbd_mode;
    let watch_val = watch_report
        .clone()
        .unwrap_or_else(|| plan.json_value["watch"].clone());

    let result = json!({
        "ok": true,
        "schema": CATALOG_SCHEMA,
        "version": VERSION,
        "action": "build-local",
        "dry_run": false,
        "target_triple": plan.json_value["target_triple"],
        "strategy": build_res.strategy,
        "zero_mac_tbd_mode": zero_mac_tbd,
        "project": plan.json_value["project"],
        "sdk": plan.json_value["sdk"],
        "toolchain": plan.json_value["toolchain"],
        "output_bundle": build_res.output_bundle.to_string_lossy(),
        "executable_path": build_res.executable_path.to_string_lossy(),
        "info_plist_path": build_res.info_plist_path.to_string_lossy(),
        "plist_format": build_res.plist_format,
        "icon_path": build_res.icon_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
        "validation": build_res.validation,
        "executed_commands": build_res.executed_commands,
        "remote_mac_fallback": plan.remote_mac_fallback,
        "watch": watch_val,
        "diagnostics": plan.diagnostics,
    });

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).expect("serialize json")
        );
    } else {
        let val = &build_res.validation;
        let arches = val["arches"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        let zero_suffix = if zero_mac_tbd {
            " (zero-Mac libSystem.B.tbd)"
        } else {
            ""
        };
        println!(
            "Built {} ({}) -> {}\n  Target:   {}\n  Strategy: {}{}\n  Mach-O:   arches={} platform={} (7) cryptid={}",
            val["bundle_name"].as_str().unwrap_or(""),
            val["bundle_id"].as_str().unwrap_or(""),
            build_res.output_bundle.display(),
            plan.json_value["target_triple"].as_str().unwrap_or(""),
            build_res.strategy,
            zero_suffix,
            arches,
            val["platform"].as_str().unwrap_or(""),
            val["cryptid"].as_u64().unwrap_or(0),
        );
        if let Some(wr) = &watch_report {
            println!(
                "  Watch:    cycles={} watched={} hook_runs={}",
                wr["rebuild_count"].as_u64().unwrap_or(0),
                wr["watched_files"].as_array().map(Vec::len).unwrap_or(0),
                wr["hook_runs"].as_array().map(Vec::len).unwrap_or(0),
            );
        }
    }
    Ok(0)
}
