// SPDX-License-Identifier: Apache-2.0

//! CLI argument parser and command dispatcher for `onix-darwin-ctl`.

use std::env;

use serde_json::{Value, json};

use crate::VERSION;
use crate::ctl::apple_compute::cmd_apple_compute;
use crate::ctl::aspen_lease::cmd_aspen_lease;
use crate::ctl::mcp::serve_stdio;
use crate::ctl::registry::{build_backend, discover_devices, select_backend};
use crate::ctl::remote_mac::RemoteMacBackend;
use crate::ctl::vault_bridge::inspect_vault;
use crate::ctl::{BACKEND_NAMES, BackendError, BackendOptions, DeviceBackend};

const TOP_HELP: &str = "\
usage: onix-darwin-ctl [-h] [--version]
                       {devices,select,capabilities,apps,screenshot,input,check-tcc,vault-inspect,aspen-lease,apple-compute,mcp-serve}
                       ...

Unified Apache-2.0 DeviceBackend control plane and MCP server for onix-darwin

positional arguments:
  {devices,select,capabilities,apps,screenshot,input,check-tcc,vault-inspect,aspen-lease,apple-compute,mcp-serve}
    devices             Auto-discover available backends on current host/arch/sockets
    select              Deterministically select a backend (`auto` or explicit)
    capabilities        Print structured capability matrix for a backend
    apps                List or launch apps on a backend
    screenshot          Capture a screenshot from a backend
    input               Inject tap, swipe, text, or key input
    check-tcc           Query macOS TCC permissions via remote-mac onix-ios-window-host
    vault-inspect       Inspect BYO Apple asset vault, manifest, or IPA
    aspen-lease         Apple Secure Enclave onix.mesh.lease.v1 & aspen_quorum_auth bridge
    apple-compute       Apple Silicon compute preflight, kernel-ICD ABI guard & Borealis drirc
    mcp-serve           Run stdio JSON-RPC 2.0 MCP server exposing unified backend tools

options:
  -h, --help            show this help message and exit
  --version             show program's version number and exit";

fn split_flag_value(arg: &str) -> (&str, Option<&str>) {
    if let Some((flag, val)) = arg.split_once('=') {
        (flag, Some(val))
    } else {
        (arg, None)
    }
}

fn next_value(
    args: &[String],
    idx: &mut usize,
    inline: Option<&str>,
    flag: &str,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    if *idx + 1 >= args.len() {
        return Err(format!("argument {flag}: expected one argument"));
    }
    *idx += 1;
    Ok(args[*idx].clone())
}

fn is_valid_backend_choice(s: &str) -> bool {
    s == "auto" || BACKEND_NAMES.contains(&s)
}

fn parse_endpoint_flag(
    flag: &str,
    inline: Option<&str>,
    args: &[String],
    idx: &mut usize,
    opts: &mut BackendOptions,
) -> Result<bool, String> {
    match flag {
        "--ring" => opts.ring = Some(next_value(args, idx, inline, flag)?),
        "--hid-sock" => opts.hid_sock = Some(next_value(args, idx, inline, flag)?),
        "--agent-sim-bin" => opts.agent_sim_bin = Some(next_value(args, idx, inline, flag)?),
        "--x86sim-bin" => opts.x86sim_bin = Some(next_value(args, idx, inline, flag)?),
        "--qmp" => opts.qmp = Some(next_value(args, idx, inline, flag)?),
        "--vphoned-vsock" => opts.vphoned_vsock = Some(next_value(args, idx, inline, flag)?),
        "--vphoned-unix" => opts.vphoned_unix = Some(next_value(args, idx, inline, flag)?),
        "--vphoned-uds-hybrid" => opts.vphoned_uds_hybrid = Some(true),
        "--fb-dump" => opts.fb_dump = Some(next_value(args, idx, inline, flag)?),
        "--fb-width" => {
            let v = next_value(args, idx, inline, flag)?;
            opts.fb_width = Some(
                v.parse::<u32>()
                    .map_err(|_| format!("argument {flag}: invalid int value: '{v}'"))?,
            );
        }
        "--fb-height" => {
            let v = next_value(args, idx, inline, flag)?;
            opts.fb_height = Some(
                v.parse::<u32>()
                    .map_err(|_| format!("argument {flag}: invalid int value: '{v}'"))?,
            );
        }
        "--input-in" => opts.input_in = Some(next_value(args, idx, inline, flag)?),
        "--control-sock" => opts.control_sock = Some(next_value(args, idx, inline, flag)?),
        "--socket" => opts.socket = Some(next_value(args, idx, inline, flag)?),
        "--host" => opts.host = Some(next_value(args, idx, inline, flag)?),
        "--host-bin" => opts.host_bin = Some(next_value(args, idx, inline, flag)?),
        "--host-cmd" => opts.host_cmd = Some(next_value(args, idx, inline, flag)?),
        "--window-id" => opts.window_id = Some(next_value(args, idx, inline, flag)?),
        "--synthetic-test" => opts.synthetic_test = true,
        _ => return Ok(false),
    }
    Ok(true)
}

fn resolve_backend(
    requested: &str,
    opts: &BackendOptions,
) -> Result<Box<dyn DeviceBackend>, BackendError> {
    if requested == "auto" {
        let sel = select_backend("auto", opts, None, false)?;
        let Some(chosen) = sel.get("selected").and_then(Value::as_str) else {
            let reason = sel
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("No backend available");
            return Err(BackendError::new("auto", reason, "no_backend_selected"));
        };
        return build_backend(chosen, opts);
    }
    build_backend(requested, opts)
}

fn emit(data: &Value, as_json: bool, text_lines: Option<&[String]>) -> i32 {
    let ok = data.get("ok").and_then(Value::as_bool).unwrap_or(true);
    if as_json {
        if let Ok(s) = serde_json::to_string_pretty(data) {
            println!("{s}");
        }
    } else if let Some(lines) = text_lines {
        for line in lines {
            println!("{line}");
        }
    } else if let Ok(s) = serde_json::to_string_pretty(data) {
        println!("{s}");
    }
    if ok { 0 } else { 1 }
}

fn emit_backend_error(exc: &BackendError, as_json: bool) -> i32 {
    if as_json {
        if let Ok(s) = serde_json::to_string_pretty(&exc.to_json()) {
            println!("{s}");
        }
    } else {
        eprintln!("error [{}/{}]: {}", exc.backend, exc.code, exc.message);
    }
    1
}

fn cmd_devices(args: &[String]) -> i32 {
    let mut as_json = false;
    let mut opts = BackendOptions::default();
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-darwin-ctl devices [-h] [--json] [endpoint flags]\n\n\
                     Auto-discover available backends on current host/arch/sockets"
                );
                return 0;
            }
            "--json" => as_json = true,
            _ => match parse_endpoint_flag(flag, inline, args, &mut i, &mut opts) {
                Ok(true) => {}
                Ok(false) => {
                    eprintln!("onix-darwin-ctl devices: error: unrecognized argument: {flag}");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl devices: error: {e}");
                    return 2;
                }
            },
        }
        i += 1;
    }

    let res = discover_devices(&opts);
    let host_os = res.get("host_os").and_then(Value::as_str).unwrap_or("");
    let host_arch = res.get("host_arch").and_then(Value::as_str).unwrap_or("");
    let prio: Vec<&str> = res
        .get("priority_order")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut lines = vec![format!(
        "Host: {host_os}/{host_arch} (priority: {})",
        prio.join(", ")
    )];
    if let Some(devs) = res.get("devices").and_then(Value::as_array) {
        for dev in devs {
            let ready = dev.get("ready").and_then(Value::as_bool).unwrap_or(false);
            let avail = dev
                .get("available")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let status = if ready {
                "READY"
            } else if avail {
                "AVAILABLE"
            } else {
                "UNAVAILABLE"
            };
            let bname = dev.get("backend").and_then(Value::as_str).unwrap_or("");
            let reason = dev.get("reason").and_then(Value::as_str).unwrap_or("");
            lines.push(format!("  - {bname:10} [{status:11}] {reason}"));
        }
    }
    emit(&res, as_json, Some(&lines))
}

fn cmd_select(args: &[String]) -> i32 {
    let mut backend = "auto".to_string();
    let mut prefer: Option<String> = None;
    let mut require_ready = false;
    let mut as_json = false;
    let mut opts = BackendOptions::default();

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-darwin-ctl select [-h] [--backend BACKEND] [--prefer PREFER] [--require-ready] [--json]"
                );
                return 0;
            }
            "--backend" => match next_value(args, &mut i, inline, "--backend") {
                Ok(v) if is_valid_backend_choice(&v) => backend = v,
                Ok(v) => {
                    eprintln!("onix-darwin-ctl select: error: invalid --backend choice: '{v}'");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl select: error: {e}");
                    return 2;
                }
            },
            "--prefer" => match next_value(args, &mut i, inline, "--prefer") {
                Ok(v) => prefer = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl select: error: {e}");
                    return 2;
                }
            },
            "--require-ready" => require_ready = true,
            "--json" => as_json = true,
            _ => match parse_endpoint_flag(flag, inline, args, &mut i, &mut opts) {
                Ok(true) => {}
                Ok(false) => {
                    eprintln!("onix-darwin-ctl select: error: unrecognized argument: {flag}");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl select: error: {e}");
                    return 2;
                }
            },
        }
        i += 1;
    }

    let pref_vec: Option<Vec<String>> = prefer.map(|p| {
        p.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    });
    match select_backend(&backend, &opts, pref_vec.as_deref(), require_ready) {
        Ok(res) => {
            let ok = res.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let reason = res.get("reason").and_then(Value::as_str).unwrap_or("");
            if !ok && !as_json {
                eprintln!("error: {reason}");
                return 1;
            }
            let lines = if let Some(sel) = res.get("selected").and_then(Value::as_str) {
                vec![sel.to_string()]
            } else {
                vec![format!("error: {reason}")]
            };
            emit(&res, as_json, Some(&lines))
        }
        Err(exc) => emit_backend_error(&exc, as_json),
    }
}

fn cmd_capabilities(args: &[String]) -> i32 {
    let mut backend_arg: Option<String> = None;
    let mut as_json = false;
    let mut opts = BackendOptions::default();

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!("usage: onix-darwin-ctl capabilities [-h] --backend BACKEND [--json]");
                return 0;
            }
            "--backend" => match next_value(args, &mut i, inline, "--backend") {
                Ok(v) if is_valid_backend_choice(&v) => backend_arg = Some(v),
                Ok(v) => {
                    eprintln!(
                        "onix-darwin-ctl capabilities: error: invalid --backend choice: '{v}'"
                    );
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl capabilities: error: {e}");
                    return 2;
                }
            },
            "--json" => as_json = true,
            _ => match parse_endpoint_flag(flag, inline, args, &mut i, &mut opts) {
                Ok(true) => {}
                Ok(false) => {
                    eprintln!("onix-darwin-ctl capabilities: error: unrecognized argument: {flag}");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl capabilities: error: {e}");
                    return 2;
                }
            },
        }
        i += 1;
    }

    let Some(req) = backend_arg else {
        eprintln!(
            "onix-darwin-ctl capabilities: error: the following arguments are required: --backend"
        );
        return 2;
    };

    let backend = match resolve_backend(&req, &opts) {
        Ok(b) => b,
        Err(exc) => return emit_backend_error(&exc, as_json),
    };
    let caps = backend.capabilities();
    let res = json!({
        "ok": true,
        "backend": backend.name(),
        "capabilities": caps,
    });

    let s = |k: &str| -> &str { caps.get(k).and_then(Value::as_str).unwrap_or("") };
    let b = |k: &str| -> bool { caps.get(k).and_then(Value::as_bool).unwrap_or(false) };
    let hosts: Vec<&str> = caps
        .get("supported_hosts")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let lines = vec![
        format!("Backend:   {} ({})", s("backend"), s("display_name")),
        format!("Isolation: {}", s("isolation_boundary")),
        format!("Protocol:  {}", s("protocol")),
        format!("Hosts:     {}", hosts.join(", ")),
        format!(
            "Features:  screenshot={} apps={}/{} input={}/{}/{}/{} tcc={}",
            b("screenshot"),
            b("apps_list"),
            b("apps_launch"),
            b("input_tap"),
            b("input_swipe"),
            b("input_text"),
            b("input_key"),
            b("tcc_check"),
        ),
    ];
    emit(&res, as_json, Some(&lines))
}

fn cmd_apps(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("usage: onix-darwin-ctl apps [-h] {{list,launch}} ...");
        return 2;
    }
    match args[0].as_str() {
        "-h" | "--help" => {
            println!("usage: onix-darwin-ctl apps [-h] {{list,launch}} ...");
            0
        }
        "list" => cmd_apps_list(&args[1..]),
        "launch" => cmd_apps_launch(&args[1..]),
        other => {
            eprintln!("onix-darwin-ctl apps: error: invalid choice: '{other}'");
            2
        }
    }
}

fn cmd_apps_list(args: &[String]) -> i32 {
    let mut backend_arg: Option<String> = None;
    let mut ios_only = false;
    let mut as_json = false;
    let mut opts = BackendOptions::default();

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-darwin-ctl apps list [-h] --backend BACKEND [--ios-only] [--json]"
                );
                return 0;
            }
            "--backend" => match next_value(args, &mut i, inline, "--backend") {
                Ok(v) if is_valid_backend_choice(&v) => backend_arg = Some(v),
                Ok(v) => {
                    eprintln!("onix-darwin-ctl apps list: error: invalid --backend choice: '{v}'");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl apps list: error: {e}");
                    return 2;
                }
            },
            "--ios-only" => ios_only = true,
            "--json" => as_json = true,
            _ => match parse_endpoint_flag(flag, inline, args, &mut i, &mut opts) {
                Ok(true) => {}
                Ok(false) => {
                    eprintln!("onix-darwin-ctl apps list: error: unrecognized argument: {flag}");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl apps list: error: {e}");
                    return 2;
                }
            },
        }
        i += 1;
    }

    let Some(req) = backend_arg else {
        eprintln!("onix-darwin-ctl apps list: error: --backend is required");
        return 2;
    };

    let res = match resolve_backend(&req, &opts).and_then(|b| b.list_apps(ios_only)) {
        Ok(r) => r,
        Err(exc) => return emit_backend_error(&exc, as_json),
    };
    let mut lines: Vec<String> = Vec::new();
    if let Some(apps) = res.get("apps").and_then(Value::as_array) {
        for app in apps {
            let bid = app.get("bundle_id").and_then(Value::as_str).unwrap_or("");
            let name = app.get("name").and_then(Value::as_str).unwrap_or("");
            lines.push(format!("{bid}\t{name}").trim_end().to_string());
        }
    }
    emit(&res, as_json, Some(&lines))
}

fn cmd_apps_launch(args: &[String]) -> i32 {
    let mut backend_arg: Option<String> = None;
    let mut bundle_id: Option<String> = None;
    let mut bundle_id_pos: Option<String> = None;
    let mut app_path: Option<String> = None;
    let mut app_args: Vec<String> = Vec::new();
    let mut as_json = false;
    let mut opts = BackendOptions::default();

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-darwin-ctl apps launch [-h] --backend BACKEND [--bundle-id ID] [--app PATH] [--arg ARG] [--json] [bundle_id]"
                );
                return 0;
            }
            "--backend" => match next_value(args, &mut i, inline, "--backend") {
                Ok(v) if is_valid_backend_choice(&v) => backend_arg = Some(v),
                Ok(v) => {
                    eprintln!(
                        "onix-darwin-ctl apps launch: error: invalid --backend choice: '{v}'"
                    );
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl apps launch: error: {e}");
                    return 2;
                }
            },
            "--bundle-id" => match next_value(args, &mut i, inline, "--bundle-id") {
                Ok(v) => bundle_id = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl apps launch: error: {e}");
                    return 2;
                }
            },
            "--app" => match next_value(args, &mut i, inline, "--app") {
                Ok(v) => app_path = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl apps launch: error: {e}");
                    return 2;
                }
            },
            "--arg" => match next_value(args, &mut i, inline, "--arg") {
                Ok(v) => app_args.push(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl apps launch: error: {e}");
                    return 2;
                }
            },
            "--json" => as_json = true,
            _ if flag.starts_with('-') => {
                match parse_endpoint_flag(flag, inline, args, &mut i, &mut opts) {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!(
                            "onix-darwin-ctl apps launch: error: unrecognized argument: {flag}"
                        );
                        return 2;
                    }
                    Err(e) => {
                        eprintln!("onix-darwin-ctl apps launch: error: {e}");
                        return 2;
                    }
                }
            }
            pos => {
                if bundle_id_pos.is_some() {
                    eprintln!("onix-darwin-ctl apps launch: error: unexpected argument: {pos}");
                    return 2;
                }
                bundle_id_pos = Some(pos.to_string());
            }
        }
        i += 1;
    }

    let Some(req) = backend_arg else {
        eprintln!("onix-darwin-ctl apps launch: error: --backend is required");
        return 2;
    };

    let Some(bid) = bundle_id.or(bundle_id_pos) else {
        return emit_backend_error(
            &BackendError::new(
                &req,
                "apps launch requires --bundle-id <ID> (or positional bundle ID)",
                "invalid_args",
            ),
            as_json,
        );
    };

    opts.bundle_id = Some(bid.clone());
    opts.app_path = app_path.clone();

    let backend = match resolve_backend(&req, &opts) {
        Ok(b) => b,
        Err(exc) => return emit_backend_error(&exc, as_json),
    };
    let extra = if app_args.is_empty() {
        None
    } else {
        Some(app_args.as_slice())
    };
    match backend.launch_app(&bid, app_path.as_deref(), extra) {
        Ok(res) => emit(
            &res,
            as_json,
            Some(&[format!("Launched {bid} on {}", backend.name())]),
        ),
        Err(exc) => emit_backend_error(&exc, as_json),
    }
}

fn cmd_screenshot(args: &[String]) -> i32 {
    let mut backend_arg: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut fmt: Option<String> = None;
    let mut as_json = false;
    let mut opts = BackendOptions::default();

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-darwin-ctl screenshot [-h] --backend BACKEND --out OUT [--format {{png,bgra,ppm,jpeg}}] [--json]"
                );
                return 0;
            }
            "--backend" => match next_value(args, &mut i, inline, "--backend") {
                Ok(v) if is_valid_backend_choice(&v) => backend_arg = Some(v),
                Ok(v) => {
                    eprintln!("onix-darwin-ctl screenshot: error: invalid --backend choice: '{v}'");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl screenshot: error: {e}");
                    return 2;
                }
            },
            "--out" => match next_value(args, &mut i, inline, "--out") {
                Ok(v) => out_path = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl screenshot: error: {e}");
                    return 2;
                }
            },
            "--format" => match next_value(args, &mut i, inline, "--format") {
                Ok(v) if matches!(v.as_str(), "png" | "bgra" | "ppm" | "jpeg") => fmt = Some(v),
                Ok(v) => {
                    eprintln!("onix-darwin-ctl screenshot: error: invalid --format choice: '{v}'");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl screenshot: error: {e}");
                    return 2;
                }
            },
            "--bundle-id" => match next_value(args, &mut i, inline, "--bundle-id") {
                Ok(v) => opts.bundle_id = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl screenshot: error: {e}");
                    return 2;
                }
            },
            "--app" => match next_value(args, &mut i, inline, "--app") {
                Ok(v) => opts.app_path = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl screenshot: error: {e}");
                    return 2;
                }
            },
            "--json" => as_json = true,
            _ => match parse_endpoint_flag(flag, inline, args, &mut i, &mut opts) {
                Ok(true) => {}
                Ok(false) => {
                    eprintln!("onix-darwin-ctl screenshot: error: unrecognized argument: {flag}");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl screenshot: error: {e}");
                    return 2;
                }
            },
        }
        i += 1;
    }

    let (Some(req), Some(out)) = (backend_arg, out_path) else {
        eprintln!("onix-darwin-ctl screenshot: error: --backend and --out are required");
        return 2;
    };

    let backend = match resolve_backend(&req, &opts) {
        Ok(b) => b,
        Err(exc) => return emit_backend_error(&exc, as_json),
    };
    match backend.screenshot(&out, fmt.as_deref()) {
        Ok(res) => {
            let w = res.get("width").and_then(Value::as_u64).unwrap_or(0);
            let h = res.get("height").and_then(Value::as_u64).unwrap_or(0);
            let f = res.get("format").and_then(Value::as_str).unwrap_or("");
            let p = res.get("path").and_then(Value::as_str).unwrap_or("");
            let bytes = res.get("bytes").and_then(Value::as_u64).unwrap_or(0);
            emit(
                &res,
                as_json,
                Some(&[format!(
                    "Saved {w}x{h} {f} screenshot to {p} ({bytes} bytes)"
                )]),
            )
        }
        Err(exc) => emit_backend_error(&exc, as_json),
    }
}

fn cmd_input(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("usage: onix-darwin-ctl input [-h] {{tap,swipe,text,key}} ...");
        return 2;
    }
    match args[0].as_str() {
        "-h" | "--help" => {
            println!("usage: onix-darwin-ctl input [-h] {{tap,swipe,text,key}} ...");
            0
        }
        "tap" => cmd_input_tap(&args[1..]),
        "swipe" => cmd_input_swipe(&args[1..]),
        "text" => cmd_input_text(&args[1..]),
        "key" => cmd_input_key(&args[1..]),
        other => {
            eprintln!("onix-darwin-ctl input: error: invalid choice: '{other}'");
            2
        }
    }
}

fn cmd_input_tap(args: &[String]) -> i32 {
    let mut backend_arg: Option<String> = None;
    let mut x: Option<f64> = None;
    let mut y: Option<f64> = None;
    let mut button: i32 = 1;
    let mut as_json = false;
    let mut opts = BackendOptions::default();

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-darwin-ctl input tap [-h] --backend BACKEND --x X --y Y [--button BUTTON] [--json]"
                );
                return 0;
            }
            "--backend" => match next_value(args, &mut i, inline, "--backend") {
                Ok(v) if is_valid_backend_choice(&v) => backend_arg = Some(v),
                Ok(v) => {
                    eprintln!("onix-darwin-ctl input tap: error: invalid --backend choice: '{v}'");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl input tap: error: {e}");
                    return 2;
                }
            },
            "--x" => match next_value(args, &mut i, inline, "--x").and_then(|v| {
                v.parse::<f64>()
                    .map_err(|_| format!("invalid float: '{v}'"))
            }) {
                Ok(v) => x = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl input tap: error: {e}");
                    return 2;
                }
            },
            "--y" => match next_value(args, &mut i, inline, "--y").and_then(|v| {
                v.parse::<f64>()
                    .map_err(|_| format!("invalid float: '{v}'"))
            }) {
                Ok(v) => y = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl input tap: error: {e}");
                    return 2;
                }
            },
            "--button" => match next_value(args, &mut i, inline, "--button")
                .and_then(|v| v.parse::<i32>().map_err(|_| format!("invalid int: '{v}'")))
            {
                Ok(v) => button = v,
                Err(e) => {
                    eprintln!("onix-darwin-ctl input tap: error: {e}");
                    return 2;
                }
            },
            "--bundle-id" => match next_value(args, &mut i, inline, "--bundle-id") {
                Ok(v) => opts.bundle_id = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl input tap: error: {e}");
                    return 2;
                }
            },
            "--json" => as_json = true,
            _ => match parse_endpoint_flag(flag, inline, args, &mut i, &mut opts) {
                Ok(true) => {}
                Ok(false) => {
                    eprintln!("onix-darwin-ctl input tap: error: unrecognized argument: {flag}");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl input tap: error: {e}");
                    return 2;
                }
            },
        }
        i += 1;
    }

    let (Some(req), Some(xv), Some(yv)) = (backend_arg, x, y) else {
        eprintln!("onix-darwin-ctl input tap: error: --backend, --x, and --y are required");
        return 2;
    };

    let backend = match resolve_backend(&req, &opts) {
        Ok(b) => b,
        Err(exc) => return emit_backend_error(&exc, as_json),
    };
    match backend.input_tap(xv, yv, button) {
        Ok(res) => emit(
            &res,
            as_json,
            Some(&[format!("Tap ({xv}, {yv}) sent to {}", backend.name())]),
        ),
        Err(exc) => emit_backend_error(&exc, as_json),
    }
}

fn cmd_input_swipe(args: &[String]) -> i32 {
    let mut backend_arg: Option<String> = None;
    let mut x1: Option<f64> = None;
    let mut y1: Option<f64> = None;
    let mut x2: Option<f64> = None;
    let mut y2: Option<f64> = None;
    let mut duration_ms: i32 = 200;
    let mut steps: i32 = 8;
    let mut as_json = false;
    let mut opts = BackendOptions::default();

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-darwin-ctl input swipe [-h] --backend BACKEND --x1 X1 --y1 Y1 --x2 X2 --y2 Y2 [--duration-ms MS] [--steps N] [--json]"
                );
                return 0;
            }
            "--backend" => match next_value(args, &mut i, inline, "--backend") {
                Ok(v) if is_valid_backend_choice(&v) => backend_arg = Some(v),
                Ok(v) => {
                    eprintln!(
                        "onix-darwin-ctl input swipe: error: invalid --backend choice: '{v}'"
                    );
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl input swipe: error: {e}");
                    return 2;
                }
            },
            "--x1" | "--y1" | "--x2" | "--y2" => {
                let parsed = next_value(args, &mut i, inline, flag).and_then(|v| {
                    v.parse::<f64>()
                        .map_err(|_| format!("invalid float: '{v}'"))
                });
                match parsed {
                    Ok(v) => match flag {
                        "--x1" => x1 = Some(v),
                        "--y1" => y1 = Some(v),
                        "--x2" => x2 = Some(v),
                        _ => y2 = Some(v),
                    },
                    Err(e) => {
                        eprintln!("onix-darwin-ctl input swipe: error: {e}");
                        return 2;
                    }
                }
            }
            "--duration-ms" => match next_value(args, &mut i, inline, "--duration-ms")
                .and_then(|v| v.parse::<i32>().map_err(|_| format!("invalid int: '{v}'")))
            {
                Ok(v) => duration_ms = v,
                Err(e) => {
                    eprintln!("onix-darwin-ctl input swipe: error: {e}");
                    return 2;
                }
            },
            "--steps" => match next_value(args, &mut i, inline, "--steps")
                .and_then(|v| v.parse::<i32>().map_err(|_| format!("invalid int: '{v}'")))
            {
                Ok(v) => steps = v,
                Err(e) => {
                    eprintln!("onix-darwin-ctl input swipe: error: {e}");
                    return 2;
                }
            },
            "--bundle-id" => match next_value(args, &mut i, inline, "--bundle-id") {
                Ok(v) => opts.bundle_id = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl input swipe: error: {e}");
                    return 2;
                }
            },
            "--json" => as_json = true,
            _ => match parse_endpoint_flag(flag, inline, args, &mut i, &mut opts) {
                Ok(true) => {}
                Ok(false) => {
                    eprintln!("onix-darwin-ctl input swipe: error: unrecognized argument: {flag}");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl input swipe: error: {e}");
                    return 2;
                }
            },
        }
        i += 1;
    }

    let (Some(req), Some(sx), Some(sy), Some(ex), Some(ey)) = (backend_arg, x1, y1, x2, y2) else {
        eprintln!(
            "onix-darwin-ctl input swipe: error: --backend, --x1, --y1, --x2, and --y2 are required"
        );
        return 2;
    };

    let backend = match resolve_backend(&req, &opts) {
        Ok(b) => b,
        Err(exc) => return emit_backend_error(&exc, as_json),
    };
    match backend.input_swipe(sx, sy, ex, ey, duration_ms, steps) {
        Ok(res) => emit(
            &res,
            as_json,
            Some(&[format!(
                "Swipe ({sx},{sy})->({ex},{ey}) sent to {}",
                backend.name()
            )]),
        ),
        Err(exc) => emit_backend_error(&exc, as_json),
    }
}

fn cmd_input_text(args: &[String]) -> i32 {
    let mut backend_arg: Option<String> = None;
    let mut text: Option<String> = None;
    let mut text_pos: Option<String> = None;
    let mut as_json = false;
    let mut opts = BackendOptions::default();

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-darwin-ctl input text [-h] --backend BACKEND [--text TEXT] [--json] [text]"
                );
                return 0;
            }
            "--backend" => match next_value(args, &mut i, inline, "--backend") {
                Ok(v) if is_valid_backend_choice(&v) => backend_arg = Some(v),
                Ok(v) => {
                    eprintln!("onix-darwin-ctl input text: error: invalid --backend choice: '{v}'");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl input text: error: {e}");
                    return 2;
                }
            },
            "--text" => match next_value(args, &mut i, inline, "--text") {
                Ok(v) => text = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl input text: error: {e}");
                    return 2;
                }
            },
            "--bundle-id" => match next_value(args, &mut i, inline, "--bundle-id") {
                Ok(v) => opts.bundle_id = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl input text: error: {e}");
                    return 2;
                }
            },
            "--json" => as_json = true,
            _ if flag.starts_with('-') => {
                match parse_endpoint_flag(flag, inline, args, &mut i, &mut opts) {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!(
                            "onix-darwin-ctl input text: error: unrecognized argument: {flag}"
                        );
                        return 2;
                    }
                    Err(e) => {
                        eprintln!("onix-darwin-ctl input text: error: {e}");
                        return 2;
                    }
                }
            }
            pos => {
                if text_pos.is_some() {
                    eprintln!("onix-darwin-ctl input text: error: unexpected argument: {pos}");
                    return 2;
                }
                text_pos = Some(pos.to_string());
            }
        }
        i += 1;
    }

    let Some(req) = backend_arg else {
        eprintln!("onix-darwin-ctl input text: error: --backend is required");
        return 2;
    };

    let Some(txt) = text.or(text_pos).filter(|s| !s.is_empty()) else {
        return emit_backend_error(
            &BackendError::new(
                &req,
                "input text requires --text <STR> (or positional text)",
                "invalid_args",
            ),
            as_json,
        );
    };

    let backend = match resolve_backend(&req, &opts) {
        Ok(b) => b,
        Err(exc) => return emit_backend_error(&exc, as_json),
    };
    match backend.input_text(&txt) {
        Ok(res) => emit(
            &res,
            as_json,
            Some(&[format!(
                "Sent {} chars to {}",
                txt.chars().count(),
                backend.name()
            )]),
        ),
        Err(exc) => emit_backend_error(&exc, as_json),
    }
}

fn cmd_input_key(args: &[String]) -> i32 {
    let mut backend_arg: Option<String> = None;
    let mut key: Option<String> = None;
    let mut key_pos: Option<String> = None;
    let mut action = "press".to_string();
    let mut as_json = false;
    let mut opts = BackendOptions::default();

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-darwin-ctl input key [-h] --backend BACKEND [--key KEY] [--action {{press,down,up}}] [--json] [key]"
                );
                return 0;
            }
            "--backend" => match next_value(args, &mut i, inline, "--backend") {
                Ok(v) if is_valid_backend_choice(&v) => backend_arg = Some(v),
                Ok(v) => {
                    eprintln!("onix-darwin-ctl input key: error: invalid --backend choice: '{v}'");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl input key: error: {e}");
                    return 2;
                }
            },
            "--key" => match next_value(args, &mut i, inline, "--key") {
                Ok(v) => key = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl input key: error: {e}");
                    return 2;
                }
            },
            "--action" => match next_value(args, &mut i, inline, "--action") {
                Ok(v) if matches!(v.as_str(), "press" | "down" | "up") => action = v,
                Ok(v) => {
                    eprintln!("onix-darwin-ctl input key: error: invalid --action choice: '{v}'");
                    return 2;
                }
                Err(e) => {
                    eprintln!("onix-darwin-ctl input key: error: {e}");
                    return 2;
                }
            },
            "--bundle-id" => match next_value(args, &mut i, inline, "--bundle-id") {
                Ok(v) => opts.bundle_id = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl input key: error: {e}");
                    return 2;
                }
            },
            "--json" => as_json = true,
            _ if flag.starts_with('-') => {
                match parse_endpoint_flag(flag, inline, args, &mut i, &mut opts) {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!(
                            "onix-darwin-ctl input key: error: unrecognized argument: {flag}"
                        );
                        return 2;
                    }
                    Err(e) => {
                        eprintln!("onix-darwin-ctl input key: error: {e}");
                        return 2;
                    }
                }
            }
            pos => {
                if key_pos.is_some() {
                    eprintln!("onix-darwin-ctl input key: error: unexpected argument: {pos}");
                    return 2;
                }
                key_pos = Some(pos.to_string());
            }
        }
        i += 1;
    }

    let Some(req) = backend_arg else {
        eprintln!("onix-darwin-ctl input key: error: --backend is required");
        return 2;
    };

    let Some(k) = key.or(key_pos).filter(|s| !s.is_empty()) else {
        return emit_backend_error(
            &BackendError::new(
                &req,
                "input key requires --key <KEY> (or positional key)",
                "invalid_args",
            ),
            as_json,
        );
    };

    let backend = match resolve_backend(&req, &opts) {
        Ok(b) => b,
        Err(exc) => return emit_backend_error(&exc, as_json),
    };
    match backend.input_key(&k, &action) {
        Ok(res) => emit(
            &res,
            as_json,
            Some(&[format!("Sent key {k} ({action}) to {}", backend.name())]),
        ),
        Err(exc) => emit_backend_error(&exc, as_json),
    }
}

fn cmd_check_tcc(args: &[String]) -> i32 {
    let mut opts = BackendOptions::default();
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-darwin-ctl check-tcc [-h] [--host HOST] [--host-bin HOST_BIN] [--host-cmd HOST_CMD] [--json]"
                );
                return 0;
            }
            "--host" => match next_value(args, &mut i, inline, "--host") {
                Ok(v) => opts.host = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl check-tcc: error: {e}");
                    return 2;
                }
            },
            "--host-bin" => match next_value(args, &mut i, inline, "--host-bin") {
                Ok(v) => opts.host_bin = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl check-tcc: error: {e}");
                    return 2;
                }
            },
            "--host-cmd" => match next_value(args, &mut i, inline, "--host-cmd") {
                Ok(v) => opts.host_cmd = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl check-tcc: error: {e}");
                    return 2;
                }
            },
            "--json" => as_json = true,
            other => {
                eprintln!("onix-darwin-ctl check-tcc: error: unrecognized argument: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let backend = RemoteMacBackend::from_options(&opts);
    match backend.check_tcc() {
        Ok(res) => {
            let tcc = res.get("tcc").cloned().unwrap_or(Value::Null);
            let sr = tcc
                .get("screen_recording_granted")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let ax = tcc
                .get("accessibility_granted")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let gui = tcc
                .get("gui_session_active")
                .cloned()
                .unwrap_or(Value::Null);
            let mut lines = vec![
                format!(
                    "Screen Recording TCC: {}",
                    if sr { "granted" } else { "NOT granted" }
                ),
                format!(
                    "Accessibility TCC:    {}",
                    if ax { "granted" } else { "NOT granted" }
                ),
                format!("GUI Session Active:   {gui}"),
            ];
            if let Some(instrs) = tcc.get("instructions").and_then(Value::as_array) {
                for instr in instrs.iter().filter_map(Value::as_str) {
                    lines.push(format!("  - {instr}"));
                }
            }
            emit(&res, as_json, Some(&lines))
        }
        Err(exc) => emit_backend_error(&exc, as_json),
    }
}

fn cmd_vault_inspect(args: &[String]) -> i32 {
    let mut vault_dir: Option<String> = None;
    let mut manifest: Option<String> = None;
    let mut ipa: Option<String> = None;
    let mut metadata_only = false;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-darwin-ctl vault-inspect [-h] [--vault-dir DIR] [--manifest PATH] [--ipa PATH] [--metadata-only] [--json]"
                );
                return 0;
            }
            "--vault-dir" => match next_value(args, &mut i, inline, "--vault-dir") {
                Ok(v) => vault_dir = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl vault-inspect: error: {e}");
                    return 2;
                }
            },
            "--manifest" => match next_value(args, &mut i, inline, "--manifest") {
                Ok(v) => manifest = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl vault-inspect: error: {e}");
                    return 2;
                }
            },
            "--ipa" => match next_value(args, &mut i, inline, "--ipa") {
                Ok(v) => ipa = Some(v),
                Err(e) => {
                    eprintln!("onix-darwin-ctl vault-inspect: error: {e}");
                    return 2;
                }
            },
            "--metadata-only" => metadata_only = true,
            "--json" => as_json = true,
            other => {
                eprintln!("onix-darwin-ctl vault-inspect: error: unrecognized argument: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let res = inspect_vault(
        vault_dir.as_deref(),
        manifest.as_deref(),
        ipa.as_deref(),
        metadata_only,
    );
    emit(&res, as_json, None)
}

fn cmd_mcp_serve(args: &[String]) -> i32 {
    if let Some(arg) = args.first() {
        if arg == "-h" || arg == "--help" {
            println!(
                "usage: onix-darwin-ctl mcp-serve [-h]\n\n\
                 Run stdio JSON-RPC 2.0 MCP server exposing unified backend tools"
            );
            return 0;
        }
        eprintln!("onix-darwin-ctl mcp-serve: error: unrecognized argument: {arg}");
        return 2;
    }
    serve_stdio()
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("{TOP_HELP}");
        return 2;
    }
    match args[0].as_str() {
        "-h" | "--help" => {
            println!("{TOP_HELP}");
            0
        }
        "--version" => {
            println!("onix-darwin-ctl {VERSION}");
            0
        }
        "devices" => cmd_devices(&args[1..]),
        "select" => cmd_select(&args[1..]),
        "capabilities" => cmd_capabilities(&args[1..]),
        "apps" => cmd_apps(&args[1..]),
        "screenshot" => cmd_screenshot(&args[1..]),
        "input" => cmd_input(&args[1..]),
        "check-tcc" => cmd_check_tcc(&args[1..]),
        "vault-inspect" => cmd_vault_inspect(&args[1..]),
        "aspen-lease" => cmd_aspen_lease(&args[1..]),
        "apple-compute" => cmd_apple_compute(&args[1..]),
        "mcp-serve" => cmd_mcp_serve(&args[1..]),
        other => {
            eprintln!("onix-darwin-ctl: error: invalid choice: '{other}'");
            2
        }
    }
}

pub fn run_from_env() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    run(&args)
}
