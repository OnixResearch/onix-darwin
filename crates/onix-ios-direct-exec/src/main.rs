// SPDX-License-Identifier: Apache-2.0

//! `onix-ios-direct-exec` — Layer B.2 Milestones 1, 2 & 3 Zero-SpringBoard
//! arm64 iOS Simulator Mach-O Runner, Direct Surface Launcher & Pure-Linux
//! Cross-Builder (v0.4.0).

use std::io::Write;
use std::process::ExitCode;

use serde_json::Value;

use onix_ios_direct_exec::discovery::probe_runtime;
use onix_ios_direct_exec::exec::{
    RunOptions, SmokeOptions, SurfaceRunOptions, run_direct_exec, run_with_surface,
    smoke_runtime_binary,
};
use onix_ios_direct_exec::macho::inspect_shim_dylib;
use onix_ios_direct_exec::plan::{PlanOptions, build_exec_plan};
use onix_ios_direct_exec::shim_build::{BuildDemoOptions, BuildShimOptions, build_demo, build_shim};
use onix_ios_direct_exec::{
    DEFAULT_SURFACE_HEIGHT, DEFAULT_SURFACE_WIDTH, DEFAULT_TIMEOUT_SECS, VERSION,
};

fn emit_json(payload: &Value, compact: bool) {
    let text = if compact {
        serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned())
    } else {
        serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{}".to_owned())
    };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}

fn emit_passthrough_errors(result: &Value) {
    if result["ok"].as_bool() != Some(true)
        && let Some(errs) = result["errors"].as_array()
    {
        let mut err_out = std::io::stderr().lock();
        for e in errs {
            if let Some(s) = e.as_str() {
                let _ = writeln!(err_out, "onix-ios-direct-exec: {s}");
            }
        }
        let _ = err_out.flush();
    }
}

fn print_top_usage() {
    println!(
        "usage: onix-ios-direct-exec [-h] [--version] SUBCOMMAND ...\n\
         \n\
         Layer B.2 Milestones 1, 2 & 3 (v{VERSION}): Zero-SpringBoard arm64 iOS Simulator\n\
         Mach-O Runner, Direct Surface Launcher & Interpose Shim Manager (Apache-2.0)\n\
         \n\
         subcommands:\n\
         \x20 probe-runtime         Auto-discover and validate an arm64 iOS Simulator RuntimeRoot and Darling binary\n\
         \x20 plan                  Validate Mach-O / .app bundle and emit zero-SpringBoard Darling invocation plan JSON\n\
         \x20 run                   Execute an unencrypted arm64 iOS Simulator Mach-O directly under Darling without SpringBoard\n\
         \x20 run-with-surface      Milestone 2/3: Launch direct-exec Mach-O wired to onix-ios-direct-surface, optional --shim-dylib & Wayland window\n\
         \x20 inspect-shim          Milestone 3: Validate a Mach-O interpose dylib (arm64, PLATFORM_IOSSIMULATOR, MH_DYLIB, unencrypted)\n\
         \x20 build-shim            Milestone 3: Compile clean-room arm64 iOS Simulator libonix_direct_surface.dylib (zero-Mac) or Linux hosttest .so\n\
         \x20 build-demo            Milestone 3: Compile clean-room zero-SDK interactive arm64 iOS Simulator demo app linked against libonix_direct_surface.dylib\n\
         \x20 smoke-runtime-binary  Locate a tiny CLI Mach-O inside local RuntimeRoot (e.g. usr/bin/true) and verify live Milestone 1 exec"
    );
}

enum ParseExit {
    Help(String),
    UsageError(String),
}

struct ArgIter<'a> {
    args: &'a [String],
    idx: usize,
}

impl<'a> ArgIter<'a> {
    fn new(args: &'a [String]) -> Self {
        Self { args, idx: 0 }
    }

    fn next(&mut self) -> Option<&'a str> {
        let s = self.args.get(self.idx)?;
        self.idx += 1;
        Some(s.as_str())
    }

    fn next_val(&mut self, flag: &str, inline: Option<&'a str>) -> Result<String, ParseExit> {
        if let Some(v) = inline {
            return Ok(v.to_owned());
        }
        self.next()
            .map(ToOwned::to_owned)
            .ok_or_else(|| ParseExit::UsageError(format!("argument {flag}: expected one argument")))
    }
}

fn split_flag(tok: &str) -> (&str, Option<&str>) {
    if tok.starts_with("--")
        && let Some((k, v)) = tok.split_once('=')
    {
        return (k, Some(v));
    }
    if tok.starts_with("-o") && tok.len() > 2 {
        let rest = tok[2..].strip_prefix('=').unwrap_or(&tok[2..]);
        return ("-o", Some(rest));
    }
    (tok, None)
}

fn parse_u32_flag(flag: &str, val: &str) -> Result<u32, ParseExit> {
    val.parse::<u32>()
        .map_err(|_| ParseExit::UsageError(format!("argument {flag}: invalid int value: '{val}'")))
}

fn parse_f64_flag(flag: &str, val: &str) -> Result<f64, ParseExit> {
    val.parse::<f64>().map_err(|_| {
        ParseExit::UsageError(format!("argument {flag}: invalid float value: '{val}'"))
    })
}

fn cmd_probe_runtime(args: &[String]) -> Result<i32, ParseExit> {
    let mut runtime: Option<String> = None;
    let mut data_root: Option<String> = None;
    let mut darling_bin: Option<String> = None;
    let mut compact = false;

    let mut it = ArgIter::new(args);
    while let Some(tok) = it.next() {
        let (flag, inline) = split_flag(tok);
        match flag {
            "-h" | "--help" => {
                return Err(ParseExit::Help(
                    "usage: onix-ios-direct-exec probe-runtime [--runtime DIR] [--data-root DIR] [--darling-bin PATH] [--compact]".to_owned(),
                ));
            }
            "--runtime" => runtime = Some(it.next_val(flag, inline)?),
            "--data-root" => data_root = Some(it.next_val(flag, inline)?),
            "--darling-bin" => darling_bin = Some(it.next_val(flag, inline)?),
            "--compact" => compact = true,
            other => {
                return Err(ParseExit::UsageError(format!(
                    "unrecognized arguments: {other}"
                )));
            }
        }
    }

    let report = probe_runtime(
        runtime.as_deref(),
        data_root.as_deref(),
        darling_bin.as_deref(),
    );
    emit_json(&report, compact);
    Ok(0)
}

fn cmd_plan(args: &[String], forwarded: &[String]) -> Result<Result<i32, String>, ParseExit> {
    let mut target: Option<String> = None;
    let mut runtime: Option<String> = None;
    let mut data_root: Option<String> = None;
    let mut darling_bin: Option<String> = None;
    let mut prefix: Option<String> = None;
    let mut udid: Option<String> = None;
    let mut shim_dylib: Option<String> = None;
    let mut allow_uikit_experimental = false;
    let mut compact = false;

    let mut it = ArgIter::new(args);
    while let Some(tok) = it.next() {
        let (flag, inline) = split_flag(tok);
        match flag {
            "-h" | "--help" => {
                return Err(ParseExit::Help(
                    "usage: onix-ios-direct-exec plan TARGET [--runtime DIR] [--data-root DIR] [--darling-bin PATH] [--prefix DIR] [--udid UDID] [--shim-dylib PATH] [--allow-uikit-experimental] [--compact]".to_owned(),
                ));
            }
            "--runtime" => runtime = Some(it.next_val(flag, inline)?),
            "--data-root" => data_root = Some(it.next_val(flag, inline)?),
            "--darling-bin" => darling_bin = Some(it.next_val(flag, inline)?),
            "--prefix" => prefix = Some(it.next_val(flag, inline)?),
            "--udid" => udid = Some(it.next_val(flag, inline)?),
            "--shim-dylib" => shim_dylib = Some(it.next_val(flag, inline)?),
            "--allow-uikit-experimental" => allow_uikit_experimental = true,
            "--compact" => compact = true,
            other if !other.starts_with('-') && target.is_none() => {
                target = Some(other.to_owned());
            }
            other => {
                return Err(ParseExit::UsageError(format!(
                    "unrecognized arguments: {other}"
                )));
            }
        }
    }

    let target = target.ok_or_else(|| {
        ParseExit::UsageError("the following arguments are required: target".to_owned())
    })?;

    Ok(build_exec_plan(
        &target,
        &PlanOptions {
            runtime_arg: runtime.as_deref(),
            data_root_arg: data_root.as_deref(),
            darling_arg: darling_bin.as_deref(),
            prefix_arg: prefix.as_deref(),
            udid_arg: udid.as_deref(),
            allow_uikit_experimental,
            shim_dylib_arg: shim_dylib.as_deref(),
            target_args: forwarded,
        },
    )
    .map(|report| {
        emit_json(&report, compact);
        if report["ok"].as_bool() == Some(true) {
            0
        } else {
            2
        }
    }))
}

fn cmd_run(args: &[String], forwarded: &[String]) -> Result<Result<i32, String>, ParseExit> {
    let mut target: Option<String> = None;
    let mut dry_run = false;
    let mut runtime: Option<String> = None;
    let mut data_root: Option<String> = None;
    let mut darling_bin: Option<String> = None;
    let mut prefix: Option<String> = None;
    let mut udid: Option<String> = None;
    let mut shim_dylib: Option<String> = None;
    let mut timeout = DEFAULT_TIMEOUT_SECS;
    let mut allow_uikit_experimental = false;
    let mut passthrough = false;
    let mut compact = false;

    let mut it = ArgIter::new(args);
    while let Some(tok) = it.next() {
        let (flag, inline) = split_flag(tok);
        match flag {
            "-h" | "--help" => {
                return Err(ParseExit::Help(
                    "usage: onix-ios-direct-exec run TARGET [--dry-run] [--runtime DIR] [--data-root DIR] [--darling-bin PATH] [--prefix DIR] [--udid UDID] [--shim-dylib PATH] [--timeout SECS] [--allow-uikit-experimental] [--passthrough] [--compact]".to_owned(),
                ));
            }
            "--dry-run" => dry_run = true,
            "--runtime" => runtime = Some(it.next_val(flag, inline)?),
            "--data-root" => data_root = Some(it.next_val(flag, inline)?),
            "--darling-bin" => darling_bin = Some(it.next_val(flag, inline)?),
            "--prefix" => prefix = Some(it.next_val(flag, inline)?),
            "--udid" => udid = Some(it.next_val(flag, inline)?),
            "--shim-dylib" => shim_dylib = Some(it.next_val(flag, inline)?),
            "--timeout" => {
                let v = it.next_val(flag, inline)?;
                timeout = parse_f64_flag(flag, &v)?;
            }
            "--allow-uikit-experimental" => allow_uikit_experimental = true,
            "--passthrough" => passthrough = true,
            "--compact" => compact = true,
            other if !other.starts_with('-') && target.is_none() => {
                target = Some(other.to_owned());
            }
            other => {
                return Err(ParseExit::UsageError(format!(
                    "unrecognized arguments: {other}"
                )));
            }
        }
    }

    let target = target.ok_or_else(|| {
        ParseExit::UsageError("the following arguments are required: target".to_owned())
    })?;

    Ok(run_direct_exec(
        &target,
        &RunOptions {
            runtime_arg: runtime.as_deref(),
            data_root_arg: data_root.as_deref(),
            darling_arg: darling_bin.as_deref(),
            prefix_arg: prefix.as_deref(),
            udid_arg: udid.as_deref(),
            timeout,
            dry_run,
            allow_uikit_experimental,
            shim_dylib_arg: shim_dylib.as_deref(),
            passthrough,
            target_args: forwarded,
        },
    )
    .map(|(rc, result)| {
        if passthrough {
            emit_passthrough_errors(&result);
        } else {
            emit_json(&result, compact);
        }
        rc
    }))
}

fn cmd_run_with_surface(
    args: &[String],
    forwarded: &[String],
) -> Result<Result<i32, String>, ParseExit> {
    let mut target: Option<String> = None;
    let mut window_bin: Option<String> = None;
    let mut surface_bin: Option<String> = None;
    let mut shim_dylib: Option<String> = None;
    let mut width = DEFAULT_SURFACE_WIDTH;
    let mut height = DEFAULT_SURFACE_HEIGHT;
    let mut frame_mode = "bgra".to_owned();
    let mut sfbr_ring: Option<String> = None;
    let mut surface_sock: Option<String> = None;
    let mut window_sock: Option<String> = None;
    let mut title: Option<String> = None;
    let mut dry_run = false;
    let mut runtime: Option<String> = None;
    let mut data_root: Option<String> = None;
    let mut darling_bin: Option<String> = None;
    let mut prefix: Option<String> = None;
    let mut udid: Option<String> = None;
    let mut timeout = DEFAULT_TIMEOUT_SECS;
    let mut passthrough = false;
    let mut compact = false;

    let mut it = ArgIter::new(args);
    while let Some(tok) = it.next() {
        let (flag, inline) = split_flag(tok);
        match flag {
            "-h" | "--help" => {
                return Err(ParseExit::Help(
                    "usage: onix-ios-direct-exec run-with-surface TARGET [--window-bin PATH] [--surface-bin PATH] [--shim-dylib PATH] [--width W] [--height H] [--frame-mode bgra|dmabuf] [--sfbr-ring PATH] [--surface-sock PATH] [--window-sock PATH] [--title STR] [--dry-run] [--runtime DIR] [--data-root DIR] [--darling-bin PATH] [--prefix DIR] [--udid UDID] [--timeout SECS] [--passthrough] [--compact]".to_owned(),
                ));
            }
            "--window-bin" => window_bin = Some(it.next_val(flag, inline)?),
            "--surface-bin" => surface_bin = Some(it.next_val(flag, inline)?),
            "--shim-dylib" => shim_dylib = Some(it.next_val(flag, inline)?),
            "--width" => {
                let v = it.next_val(flag, inline)?;
                width = parse_u32_flag(flag, &v)?;
            }
            "--height" => {
                let v = it.next_val(flag, inline)?;
                height = parse_u32_flag(flag, &v)?;
            }
            "--frame-mode" => {
                let v = it.next_val(flag, inline)?;
                if v != "bgra" && v != "dmabuf" {
                    return Err(ParseExit::UsageError(format!(
                        "argument --frame-mode: invalid choice: '{v}' (choose from 'bgra', 'dmabuf')"
                    )));
                }
                frame_mode = v;
            }
            "--sfbr-ring" => sfbr_ring = Some(it.next_val(flag, inline)?),
            "--surface-sock" => surface_sock = Some(it.next_val(flag, inline)?),
            "--window-sock" => window_sock = Some(it.next_val(flag, inline)?),
            "--title" => title = Some(it.next_val(flag, inline)?),
            "--dry-run" => dry_run = true,
            "--runtime" => runtime = Some(it.next_val(flag, inline)?),
            "--data-root" => data_root = Some(it.next_val(flag, inline)?),
            "--darling-bin" => darling_bin = Some(it.next_val(flag, inline)?),
            "--prefix" => prefix = Some(it.next_val(flag, inline)?),
            "--udid" => udid = Some(it.next_val(flag, inline)?),
            "--timeout" => {
                let v = it.next_val(flag, inline)?;
                timeout = parse_f64_flag(flag, &v)?;
            }
            "--passthrough" => passthrough = true,
            "--compact" => compact = true,
            other if !other.starts_with('-') && target.is_none() => {
                target = Some(other.to_owned());
            }
            other => {
                return Err(ParseExit::UsageError(format!(
                    "unrecognized arguments: {other}"
                )));
            }
        }
    }

    let target = target.ok_or_else(|| {
        ParseExit::UsageError("the following arguments are required: target".to_owned())
    })?;

    Ok(run_with_surface(
        &target,
        &SurfaceRunOptions {
            window_bin_arg: window_bin.as_deref(),
            surface_bin_arg: surface_bin.as_deref(),
            width,
            height,
            frame_mode: &frame_mode,
            sfbr_ring: sfbr_ring.as_deref(),
            surface_sock_arg: surface_sock.as_deref(),
            window_sock_arg: window_sock.as_deref(),
            title_arg: title.as_deref(),
            runtime_arg: runtime.as_deref(),
            data_root_arg: data_root.as_deref(),
            darling_arg: darling_bin.as_deref(),
            prefix_arg: prefix.as_deref(),
            udid_arg: udid.as_deref(),
            timeout,
            dry_run,
            shim_dylib_arg: shim_dylib.as_deref(),
            passthrough,
            target_args: forwarded,
        },
    )
    .map(|(rc, result)| {
        if passthrough {
            emit_passthrough_errors(&result);
        } else {
            emit_json(&result, compact);
        }
        rc
    }))
}

fn cmd_inspect_shim(args: &[String]) -> Result<i32, ParseExit> {
    let mut shim: Option<String> = None;
    let mut compact = false;

    let mut it = ArgIter::new(args);
    while let Some(tok) = it.next() {
        let (flag, _) = split_flag(tok);
        match flag {
            "-h" | "--help" => {
                return Err(ParseExit::Help(
                    "usage: onix-ios-direct-exec inspect-shim SHIM [--compact]".to_owned(),
                ));
            }
            "--compact" => compact = true,
            other if !other.starts_with('-') && shim.is_none() => {
                shim = Some(other.to_owned());
            }
            other => {
                return Err(ParseExit::UsageError(format!(
                    "unrecognized arguments: {other}"
                )));
            }
        }
    }

    let shim = shim.ok_or_else(|| {
        ParseExit::UsageError("the following arguments are required: shim".to_owned())
    })?;
    let report = inspect_shim_dylib(&shim);
    emit_json(&report, compact);
    Ok(if report["milestone3_ready"].as_bool() == Some(true) {
        0
    } else {
        2
    })
}

fn cmd_build_shim(args: &[String]) -> Result<Result<i32, String>, ParseExit> {
    let mut target = "ios-sim-arm64".to_owned();
    let mut output: Option<String> = None;
    let mut compiler: Option<String> = None;
    let mut linker: Option<String> = None;
    let mut tbd: Option<String> = None;
    let mut install_name = "@rpath/libonix_direct_surface.dylib".to_owned();
    let mut sdk: Option<String> = None;
    let mut runtime: Option<String> = None;
    let mut data_root: Option<String> = None;
    let mut minos = "17.0".to_owned();
    let mut source_dir: Option<String> = None;
    let mut dry_run = false;
    let mut compact = false;

    let mut it = ArgIter::new(args);
    while let Some(tok) = it.next() {
        let (flag, inline) = split_flag(tok);
        match flag {
            "-h" | "--help" => {
                return Err(ParseExit::Help(
                    "usage: onix-ios-direct-exec build-shim [--target ios-sim-arm64|linux-hosttest] [-o|--output PATH] [--compiler CMD] [--linker CMD] [--tbd PATH] [--install-name NAME] [--sdk DIR] [--runtime DIR] [--data-root DIR] [--minos VER] [--source-dir DIR] [--dry-run] [--compact]".to_owned(),
                ));
            }
            "--target" => {
                let v = it.next_val(flag, inline)?;
                if v != "ios-sim-arm64" && v != "linux-hosttest" {
                    return Err(ParseExit::UsageError(format!(
                        "argument --target: invalid choice: '{v}' (choose from 'ios-sim-arm64', 'linux-hosttest')"
                    )));
                }
                target = v;
            }
            "-o" | "--output" => output = Some(it.next_val(flag, inline)?),
            "--compiler" => compiler = Some(it.next_val(flag, inline)?),
            "--linker" => linker = Some(it.next_val(flag, inline)?),
            "--tbd" => tbd = Some(it.next_val(flag, inline)?),
            "--install-name" => install_name = it.next_val(flag, inline)?,
            "--sdk" => sdk = Some(it.next_val(flag, inline)?),
            "--runtime" => runtime = Some(it.next_val(flag, inline)?),
            "--data-root" => data_root = Some(it.next_val(flag, inline)?),
            "--minos" => minos = it.next_val(flag, inline)?,
            "--source-dir" => source_dir = Some(it.next_val(flag, inline)?),
            "--dry-run" => dry_run = true,
            "--compact" => compact = true,
            other => {
                return Err(ParseExit::UsageError(format!(
                    "unrecognized arguments: {other}"
                )));
            }
        }
    }

    Ok(build_shim(&BuildShimOptions {
        target: &target,
        output_arg: output.as_deref(),
        compiler_arg: compiler.as_deref(),
        linker_arg: linker.as_deref(),
        sdk_arg: sdk.as_deref(),
        runtime_arg: runtime.as_deref(),
        data_root_arg: data_root.as_deref(),
        minos: &minos,
        install_name: &install_name,
        tbd_arg: tbd.as_deref(),
        source_dir_arg: source_dir.as_deref(),
        dry_run,
    })
    .map(|(rc, result)| {
        emit_json(&result, compact);
        rc
    }))
}

fn cmd_build_demo(args: &[String]) -> Result<Result<i32, String>, ParseExit> {
    let mut shim: Option<String> = None;
    let mut output: Option<String> = None;
    let mut target = "ios-sim-arm64".to_owned();
    let mut compiler: Option<String> = None;
    let mut linker: Option<String> = None;
    let mut tbd: Option<String> = None;
    let mut minos = "17.0".to_owned();
    let mut rpaths: Vec<String> = Vec::new();
    let mut source_dir: Option<String> = None;
    let mut dry_run = false;
    let mut compact = false;

    let mut it = ArgIter::new(args);
    while let Some(tok) = it.next() {
        let (flag, inline) = split_flag(tok);
        match flag {
            "-h" | "--help" => {
                return Err(ParseExit::Help(
                    "usage: onix-ios-direct-exec build-demo [--shim PATH] [-o|--output PATH] [--target ios-sim-arm64|linux-hosttest] [--compiler CMD] [--linker CMD] [--tbd PATH] [--minos VER] [--rpath DIR]... [--source-dir DIR] [--dry-run] [--compact]".to_owned(),
                ));
            }
            "--shim" => shim = Some(it.next_val(flag, inline)?),
            "-o" | "--output" => output = Some(it.next_val(flag, inline)?),
            "--target" => {
                let v = it.next_val(flag, inline)?;
                if v != "ios-sim-arm64" && v != "linux-hosttest" {
                    return Err(ParseExit::UsageError(format!(
                        "argument --target: invalid choice: '{v}' (choose from 'ios-sim-arm64', 'linux-hosttest')"
                    )));
                }
                target = v;
            }
            "--compiler" => compiler = Some(it.next_val(flag, inline)?),
            "--linker" => linker = Some(it.next_val(flag, inline)?),
            "--tbd" => tbd = Some(it.next_val(flag, inline)?),
            "--minos" => minos = it.next_val(flag, inline)?,
            "--rpath" => rpaths.push(it.next_val(flag, inline)?),
            "--source-dir" => source_dir = Some(it.next_val(flag, inline)?),
            "--dry-run" => dry_run = true,
            "--compact" => compact = true,
            other => {
                return Err(ParseExit::UsageError(format!(
                    "unrecognized arguments: {other}"
                )));
            }
        }
    }

    Ok(build_demo(&BuildDemoOptions {
        shim_arg: shim.as_deref(),
        output_arg: output.as_deref(),
        target: &target,
        compiler_arg: compiler.as_deref(),
        linker_arg: linker.as_deref(),
        tbd_arg: tbd.as_deref(),
        minos: &minos,
        rpaths: &rpaths,
        source_dir_arg: source_dir.as_deref(),
        dry_run,
    })
    .map(|(rc, result)| {
        emit_json(&result, compact);
        rc
    }))
}

fn cmd_smoke_runtime_binary(
    args: &[String],
    forwarded: &[String],
) -> Result<Result<i32, String>, ParseExit> {
    let mut runtime: Option<String> = None;
    let mut data_root: Option<String> = None;
    let mut darling_bin: Option<String> = None;
    let mut binary: Option<String> = None;
    let mut prefix: Option<String> = None;
    let mut timeout = 30.0_f64;
    let mut dry_run = false;
    let mut compact = false;

    let mut it = ArgIter::new(args);
    while let Some(tok) = it.next() {
        let (flag, inline) = split_flag(tok);
        match flag {
            "-h" | "--help" => {
                return Err(ParseExit::Help(
                    "usage: onix-ios-direct-exec smoke-runtime-binary [--runtime DIR] [--data-root DIR] [--darling-bin PATH] [--binary PATH] [--prefix DIR] [--timeout SECS] [--dry-run] [--compact]".to_owned(),
                ));
            }
            "--runtime" => runtime = Some(it.next_val(flag, inline)?),
            "--data-root" => data_root = Some(it.next_val(flag, inline)?),
            "--darling-bin" => darling_bin = Some(it.next_val(flag, inline)?),
            "--binary" => binary = Some(it.next_val(flag, inline)?),
            "--prefix" => prefix = Some(it.next_val(flag, inline)?),
            "--timeout" => {
                let v = it.next_val(flag, inline)?;
                timeout = parse_f64_flag(flag, &v)?;
            }
            "--dry-run" => dry_run = true,
            "--compact" => compact = true,
            other => {
                return Err(ParseExit::UsageError(format!(
                    "unrecognized arguments: {other}"
                )));
            }
        }
    }

    Ok(smoke_runtime_binary(&SmokeOptions {
        runtime_arg: runtime.as_deref(),
        data_root_arg: data_root.as_deref(),
        darling_arg: darling_bin.as_deref(),
        binary_arg: binary.as_deref(),
        prefix_arg: prefix.as_deref(),
        timeout,
        dry_run,
        target_args: forwarded,
    })
    .map(|(rc, result)| {
        emit_json(&result, compact);
        rc
    }))
}

fn run_cli() -> i32 {
    let raw_argv: Vec<String> = std::env::args().skip(1).collect();
    let (cli_argv, forwarded): (&[String], &[String]) =
        match raw_argv.iter().position(|a| a == "--") {
            Some(sep) => (&raw_argv[..sep], &raw_argv[sep + 1..]),
            None => (&raw_argv[..], &[]),
        };

    let Some(first) = cli_argv.first().map(String::as_str) else {
        eprintln!("onix-ios-direct-exec: error: subcommand is required");
        print_top_usage();
        return 2;
    };

    if first == "-h" || first == "--help" {
        print_top_usage();
        return 0;
    }
    if first == "--version" {
        println!("onix-ios-direct-exec {VERSION}");
        return 0;
    }

    let rest = &cli_argv[1..];
    let outcome: Result<Result<i32, String>, ParseExit> = match first {
        "probe-runtime" => cmd_probe_runtime(rest).map(Ok),
        "plan" => cmd_plan(rest, forwarded),
        "run" => cmd_run(rest, forwarded),
        "run-with-surface" => cmd_run_with_surface(rest, forwarded),
        "inspect-shim" => cmd_inspect_shim(rest).map(Ok),
        "build-shim" => cmd_build_shim(rest),
        "build-demo" => cmd_build_demo(rest),
        "smoke-runtime-binary" => cmd_smoke_runtime_binary(rest, forwarded),
        other => Err(ParseExit::UsageError(format!(
            "invalid choice: '{other}' (choose from 'probe-runtime', 'plan', 'run', 'run-with-surface', 'inspect-shim', 'build-shim', 'build-demo', 'smoke-runtime-binary')"
        ))),
    };

    match outcome {
        Ok(Ok(rc)) => rc,
        Ok(Err(err)) => {
            eprintln!("onix-ios-direct-exec: error: {err}");
            1
        }
        Err(ParseExit::Help(msg)) => {
            println!("{msg}");
            0
        }
        Err(ParseExit::UsageError(msg)) => {
            eprintln!("onix-ios-direct-exec: error: {msg}");
            2
        }
    }
}

fn main() -> ExitCode {
    let code = run_cli();
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
