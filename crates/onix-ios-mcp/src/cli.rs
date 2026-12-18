// SPDX-License-Identifier: Apache-2.0

//! Standalone CLI argument parsing and command execution for `onix-ios-mcp`.

use std::fs;
use std::thread;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::ax_tree::normalize_ax_tree;
use crate::engine::{EngineConfig, OnixIosMcpEngine};
use crate::hid::DEFAULT_DEVICE;
use crate::schema::{SERVER_NAME, VERSION};
use crate::server::McpStdioServer;

fn print_root_help() {
    println!(
        "\
usage: {SERVER_NAME} [-h] [--version] [--device DEV] [--data-root DIR]
                    [--ax-cmd CMD] [--simhid-sock PATH]
                    [--display-ctl-sock PATH]
                    {{serve,tree,find,click,type,wait,diff,status,hinge,display-out}} ...

Semantic Accessibility-Tree MCP v2 Server & CLI for OnixOS iOS/iPadOS (pure Apache-2.0, zero x86sim/Apple store references).

options:
  -h, --help            show this help message and exit
  --version             show program's version number and exit
  --device DEV          Target iOS device slug (default: $ONIX_IOS_DEVICE or {DEFAULT_DEVICE})
  --data-root DIR       Simulator data root directory (default: $X86SIM_DATA)
  --ax-cmd CMD          Command emitting live iOS AX JSON (default: $ONIX_IOS_AX_CMD, x86sim-ax, or x86sim)
  --simhid-sock PATH    Path to simhid.sock Unix domain socket (default: $ONIX_IOS_SIMHID_SOCK or auto-discovered)
  --display-ctl-sock PATH
                        Path to onix-ios-display-ctl Unix socket (default: $ONIX_IOS_DISPLAY_CTL_SOCK)

subcommands:
  serve                 Run MCP JSON-RPC 2.0 server over stdio
  tree                  Read and print normalized iOS Accessibility tree JSON
  find                  Find elements in the live AX tree by semantic selector
  click                 Click an AX element by ID or semantic selector via simhid.sock
  type                  Focus an AX element (optional) and type text via simhid.sock
  wait                  Wait for an AX element to appear or disappear
  diff                  Diff two AX snapshots (JSON files or live polling)
  status                Show AX backend and simhid.sock readiness JSON
  hinge                 Control iPhone Duo hinge posture (fold, unfold, angle)
  display-out           Manage secondary Display Out capabilities.plist & windows"
    );
}

fn print_subcommand_help(cmd: &str) {
    let detail = match cmd {
        "serve" => "Run MCP JSON-RPC 2.0 server over stdio.",
        "tree" => "Read and print normalized iOS Accessibility tree JSON.\n  --interactive-only    Only return interactive elements\n  --max-depth N         Maximum AX tree depth\n  --pretty              Pretty-print JSON output",
        "find" => "Find elements in the live AX tree by semantic selector.\n  --role ROLE --label LABEL --label-contains SUB --identifier ID --value-contains SUB\n  --interactive-only --case-sensitive --limit N",
        "click" => "Click an AX element by ID or semantic selector via simhid.sock.\n  [target] --id ID --role ROLE --label LABEL --label-contains SUB --identifier ID --value-contains SUB\n  --mode {pointer,touch} --display-id N --dry-run",
        "type" => "Focus an AX element (optional) and type text via simhid.sock.\n  <text> --id ID --role ROLE --label LABEL --label-contains SUB --identifier ID\n  --display-id N --clear-first --submit --dry-run",
        "wait" => "Wait for an AX element to appear or disappear.\n  --role ROLE --label LABEL --label-contains SUB --identifier ID --value-contains SUB\n  --interactive-only --state {present,absent} --timeout-ms N --interval-ms N",
        "diff" => "Diff two AX snapshots (JSON files or live polling).\n  --before JSON_FILE --after JSON_FILE --delay-ms N",
        "status" => "Show AX backend and simhid.sock readiness JSON.\n  --probe-ax",
        "hinge" => "Control iPhone Duo hinge posture (fold, unfold, angle).\n  {fold,unfold,angle} [--degrees DEG] [--duration-ms MS] [--dry-run]",
        "display-out" => "Manage secondary Display Out capabilities.plist & windows.\n  {enable,disable,open,status} [--size WxH] [--scale F] [--mode {external,integrated}]\n  [--display-id N] [--wayland-native] [--capabilities PATH] [--dry-run]",
        _ => "Unknown subcommand",
    };
    println!("usage: {SERVER_NAME} {cmd} [options]\n\n{detail}");
}

/// Split `--flag=value` into `("--flag", Some("value"))`.
fn split_opt(arg: &str) -> (&str, Option<&str>) {
    if arg.starts_with("--")
        && let Some(eq) = arg.find('=')
    {
        return (&arg[..eq], Some(&arg[eq + 1..]));
    }
    (arg, None)
}

fn next_opt_val(
    flag: &str,
    inline: Option<&str>,
    args: &[String],
    idx: &mut usize,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    if *idx < args.len() {
        let v = args[*idx].clone();
        *idx += 1;
        return Ok(v);
    }
    Err(format!("Option '{flag}' requires a value"))
}

fn try_parse_common_flag(
    flag: &str,
    inline: Option<&str>,
    args: &[String],
    idx: &mut usize,
    cfg: &mut EngineConfig,
) -> Result<bool, String> {
    match flag {
        "--device" => {
            cfg.device = Some(next_opt_val(flag, inline, args, idx)?);
            Ok(true)
        }
        "--data-root" => {
            cfg.data_root = Some(next_opt_val(flag, inline, args, idx)?);
            Ok(true)
        }
        "--ax-cmd" => {
            cfg.ax_cmd = Some(next_opt_val(flag, inline, args, idx)?);
            Ok(true)
        }
        "--simhid-sock" => {
            cfg.simhid_sock = Some(next_opt_val(flag, inline, args, idx)?);
            Ok(true)
        }
        "--display-ctl-sock" => {
            cfg.display_ctl_sock = Some(next_opt_val(flag, inline, args, idx)?);
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn load_elements_file(path: &str) -> Result<Vec<Value>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("Failed to read '{path}': {e}"))?;
    let data: Value =
        serde_json::from_str(&text).map_err(|e| format!("Invalid JSON in '{path}': {e}"))?;
    if let Some(elems) = data.get("elements").and_then(Value::as_array) {
        let already_normalized = elems.is_empty()
            || (elems[0].get("id").is_some() && elems[0].get("frame").is_some());
        if already_normalized {
            return Ok(elems.clone());
        }
    }
    let (elements, _) = normalize_ax_tree(&data);
    Ok(elements)
}

fn parse_i64_opt(flag: &str, raw: &str) -> Result<i64, String> {
    raw.parse::<i64>()
        .map_err(|_| format!("Invalid integer value '{raw}' for {flag}"))
}

fn parse_f64_opt(flag: &str, raw: &str) -> Result<f64, String> {
    raw.parse::<f64>()
        .map_err(|_| format!("Invalid float value '{raw}' for {flag}"))
}

fn print_pretty(val: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string())
    );
}

fn print_cli_error(command: &str, msg: &str) -> i32 {
    let err = json!({
        "ok": false,
        "command": command,
        "error": msg,
    });
    eprintln!(
        "{}",
        serde_json::to_string_pretty(&err).unwrap_or_else(|_| err.to_string())
    );
    1
}

pub fn run_cli(raw_args: &[String]) -> i32 {
    let mut global_cfg = EngineConfig::default();
    let mut idx = 0usize;
    let mut subcommand: Option<String> = None;

    while idx < raw_args.len() {
        let cur = &raw_args[idx];
        let (flag, inline) = split_opt(cur);
        match flag {
            "-h" | "--help" => {
                print_root_help();
                return 0;
            }
            "--version" => {
                println!("{SERVER_NAME} {VERSION}");
                return 0;
            }
            _ if flag.starts_with("--") => {
                idx += 1;
                match try_parse_common_flag(flag, inline, raw_args, &mut idx, &mut global_cfg) {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!("error: unrecognized argument: {cur}");
                        return 2;
                    }
                    Err(e) => {
                        eprintln!("error: {e}");
                        return 2;
                    }
                }
            }
            _ => {
                subcommand = Some(cur.clone());
                idx += 1;
                break;
            }
        }
    }

    let Some(cmd) = subcommand else {
        print_root_help();
        return 2;
    };

    let sub_args = &raw_args[idx..];
    for a in sub_args {
        if a == "--" {
            break;
        }
        if a == "-h" || a == "--help" {
            print_subcommand_help(&cmd);
            return 0;
        }
    }

    let mut sub_cfg = EngineConfig::default();
    let merged_cfg = |g: EngineConfig, s: EngineConfig| EngineConfig {
        device: s.device.or(g.device),
        data_root: s.data_root.or(g.data_root),
        ax_cmd: s.ax_cmd.or(g.ax_cmd),
        simhid_sock: s.simhid_sock.or(g.simhid_sock),
        display_ctl_sock: s.display_ctl_sock.or(g.display_ctl_sock),
    };

    match cmd.as_str() {
        "serve" => {
            let mut i = 0;
            while i < sub_args.len() {
                let cur = &sub_args[i];
                let (flag, inline) = split_opt(cur);
                i += 1;
                match try_parse_common_flag(flag, inline, sub_args, &mut i, &mut sub_cfg) {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!("error: unrecognized argument: {cur}");
                        return 2;
                    }
                    Err(e) => {
                        eprintln!("error: {e}");
                        return 2;
                    }
                }
            }
            let engine = OnixIosMcpEngine::new(merged_cfg(global_cfg, sub_cfg));
            let mut server = McpStdioServer::new(engine);
            server.serve_stdio()
        }

        "tree" => {
            let mut interactive_only = false;
            let mut max_depth: Option<i64> = None;
            let mut pretty = false;
            let mut i = 0;
            while i < sub_args.len() {
                let cur = &sub_args[i];
                let (flag, inline) = split_opt(cur);
                i += 1;
                match flag {
                    "--interactive-only" => interactive_only = true,
                    "--pretty" => pretty = true,
                    "--max-depth" => {
                        let v = match next_opt_val(flag, inline, sub_args, &mut i)
                            .and_then(|s| parse_i64_opt(flag, &s))
                        {
                            Ok(v) => v,
                            Err(e) => return print_cli_error("tree", &e),
                        };
                        max_depth = Some(v);
                    }
                    _ => match try_parse_common_flag(flag, inline, sub_args, &mut i, &mut sub_cfg) {
                        Ok(true) => {}
                        Ok(false) => {
                            eprintln!("error: unrecognized argument: {cur}");
                            return 2;
                        }
                        Err(e) => {
                            eprintln!("error: {e}");
                            return 2;
                        }
                    },
                }
            }
            let mut engine = OnixIosMcpEngine::new(merged_cfg(global_cfg, sub_cfg));
            let mut args = Map::new();
            args.insert("interactive_only".to_string(), Value::Bool(interactive_only));
            if let Some(md) = max_depth {
                args.insert("max_depth".to_string(), json!(md));
            }
            args.insert("refresh".to_string(), Value::Bool(true));
            match engine.tool_read_tree(&args) {
                Ok(res) => {
                    if pretty {
                        print_pretty(&res);
                    } else {
                        println!("{}", serde_json::to_string(&res).unwrap_or_default());
                    }
                    0
                }
                Err(e) => print_cli_error("tree", &e),
            }
        }

        "find" => {
            let mut args = Map::new();
            args.insert("refresh".to_string(), Value::Bool(true));
            let mut i = 0;
            while i < sub_args.len() {
                let cur = &sub_args[i];
                let (flag, inline) = split_opt(cur);
                i += 1;
                match flag {
                    "--role" | "--label" | "--label-contains" | "--identifier"
                    | "--value-contains" => {
                        let key = flag.trim_start_matches("--").replace('-', "_");
                        let v = match next_opt_val(flag, inline, sub_args, &mut i) {
                            Ok(v) => v,
                            Err(e) => return print_cli_error("find", &e),
                        };
                        args.insert(key, Value::String(v));
                    }
                    "--interactive-only" => {
                        args.insert("interactive_only".to_string(), Value::Bool(true));
                    }
                    "--case-sensitive" => {
                        args.insert("case_sensitive".to_string(), Value::Bool(true));
                    }
                    "--limit" => {
                        let v = match next_opt_val(flag, inline, sub_args, &mut i)
                            .and_then(|s| parse_i64_opt(flag, &s))
                        {
                            Ok(v) => v,
                            Err(e) => return print_cli_error("find", &e),
                        };
                        args.insert("limit".to_string(), json!(v));
                    }
                    _ => match try_parse_common_flag(flag, inline, sub_args, &mut i, &mut sub_cfg) {
                        Ok(true) => {}
                        Ok(false) => {
                            eprintln!("error: unrecognized argument: {cur}");
                            return 2;
                        }
                        Err(e) => {
                            eprintln!("error: {e}");
                            return 2;
                        }
                    },
                }
            }
            let mut engine = OnixIosMcpEngine::new(merged_cfg(global_cfg, sub_cfg));
            match engine.tool_find_elements(&args) {
                Ok(res) => {
                    print_pretty(&res);
                    0
                }
                Err(e) => print_cli_error("find", &e),
            }
        }

        "click" => {
            let mut args = Map::new();
            args.insert("refresh".to_string(), Value::Bool(true));
            let mut target: Option<String> = None;
            let mut positional_only = false;
            let mut i = 0;
            while i < sub_args.len() {
                let cur = &sub_args[i];
                if !positional_only && cur == "--" {
                    positional_only = true;
                    i += 1;
                    continue;
                }
                let (flag, inline) = split_opt(cur);
                i += 1;
                if !positional_only && flag.starts_with("--") {
                    match flag {
                        "--id" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i) {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("click", &e),
                            };
                            args.insert("element_id".to_string(), Value::String(v));
                        }
                        "--role" | "--label" | "--label-contains" | "--identifier"
                        | "--value-contains" => {
                            let key = flag.trim_start_matches("--").replace('-', "_");
                            let v = match next_opt_val(flag, inline, sub_args, &mut i) {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("click", &e),
                            };
                            args.insert(key, Value::String(v));
                        }
                        "--mode" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i) {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("click", &e),
                            };
                            if v != "pointer" && v != "touch" {
                                eprintln!("error: invalid choice '{v}' for --mode");
                                return 2;
                            }
                            args.insert("mode".to_string(), Value::String(v));
                        }
                        "--display-id" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i)
                                .and_then(|s| parse_i64_opt(flag, &s))
                            {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("click", &e),
                            };
                            args.insert("display_id".to_string(), json!(v));
                        }
                        "--dry-run" => {
                            args.insert("dry_run".to_string(), Value::Bool(true));
                        }
                        _ => {
                            match try_parse_common_flag(flag, inline, sub_args, &mut i, &mut sub_cfg)
                            {
                                Ok(true) => {}
                                Ok(false) => {
                                    eprintln!("error: unrecognized argument: {cur}");
                                    return 2;
                                }
                                Err(e) => {
                                    eprintln!("error: {e}");
                                    return 2;
                                }
                            }
                        }
                    }
                } else if target.is_none() {
                    target = Some(cur.clone());
                } else {
                    eprintln!("error: unrecognized argument: {cur}");
                    return 2;
                }
            }

            if let Some(t) = target
                && !args.contains_key("element_id")
                && !args.contains_key("label")
                && !args.contains_key("identifier")
                && !args.contains_key("label_contains")
            {
                if let Some(rest) = t.strip_prefix('e')
                    && !rest.is_empty()
                    && rest.chars().all(|c| c.is_ascii_digit())
                {
                    args.insert("element_id".to_string(), Value::String(t));
                } else {
                    args.insert("label".to_string(), Value::String(t));
                }
            }

            let mut engine = OnixIosMcpEngine::new(merged_cfg(global_cfg, sub_cfg));
            match engine.tool_click_element(&args) {
                Ok(res) => {
                    print_pretty(&res);
                    0
                }
                Err(e) => print_cli_error("click", &e),
            }
        }

        "type" => {
            let mut args = Map::new();
            args.insert("refresh".to_string(), Value::Bool(true));
            let mut text_pos: Option<String> = None;
            let mut positional_only = false;
            let mut i = 0;
            while i < sub_args.len() {
                let cur = &sub_args[i];
                if !positional_only && cur == "--" {
                    positional_only = true;
                    i += 1;
                    continue;
                }
                let (flag, inline) = split_opt(cur);
                i += 1;
                if !positional_only && flag.starts_with("--") {
                    match flag {
                        "--id" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i) {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("type", &e),
                            };
                            args.insert("element_id".to_string(), Value::String(v));
                        }
                        "--role" | "--label" | "--label-contains" | "--identifier" => {
                            let key = flag.trim_start_matches("--").replace('-', "_");
                            let v = match next_opt_val(flag, inline, sub_args, &mut i) {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("type", &e),
                            };
                            args.insert(key, Value::String(v));
                        }
                        "--display-id" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i)
                                .and_then(|s| parse_i64_opt(flag, &s))
                            {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("type", &e),
                            };
                            args.insert("display_id".to_string(), json!(v));
                        }
                        "--clear-first" => {
                            args.insert("clear_first".to_string(), Value::Bool(true));
                        }
                        "--submit" => {
                            args.insert("submit".to_string(), Value::Bool(true));
                        }
                        "--dry-run" => {
                            args.insert("dry_run".to_string(), Value::Bool(true));
                        }
                        _ => {
                            match try_parse_common_flag(flag, inline, sub_args, &mut i, &mut sub_cfg)
                            {
                                Ok(true) => {}
                                Ok(false) => {
                                    eprintln!("error: unrecognized argument: {cur}");
                                    return 2;
                                }
                                Err(e) => {
                                    eprintln!("error: {e}");
                                    return 2;
                                }
                            }
                        }
                    }
                } else if text_pos.is_none() {
                    text_pos = Some(cur.clone());
                } else {
                    eprintln!("error: unrecognized argument: {cur}");
                    return 2;
                }
            }
            let Some(text) = text_pos else {
                eprintln!("error: the following arguments are required: text");
                return 2;
            };
            args.insert("text".to_string(), Value::String(text));

            let mut engine = OnixIosMcpEngine::new(merged_cfg(global_cfg, sub_cfg));
            match engine.tool_type_into(&args) {
                Ok(res) => {
                    print_pretty(&res);
                    0
                }
                Err(e) => print_cli_error("type", &e),
            }
        }

        "wait" => {
            let mut args = Map::new();
            let mut i = 0;
            while i < sub_args.len() {
                let cur = &sub_args[i];
                let (flag, inline) = split_opt(cur);
                i += 1;
                match flag {
                    "--role" | "--label" | "--label-contains" | "--identifier"
                    | "--value-contains" => {
                        let key = flag.trim_start_matches("--").replace('-', "_");
                        let v = match next_opt_val(flag, inline, sub_args, &mut i) {
                            Ok(v) => v,
                            Err(e) => return print_cli_error("wait", &e),
                        };
                        args.insert(key, Value::String(v));
                    }
                    "--interactive-only" => {
                        args.insert("interactive_only".to_string(), Value::Bool(true));
                    }
                    "--state" => {
                        let v = match next_opt_val(flag, inline, sub_args, &mut i) {
                            Ok(v) => v,
                            Err(e) => return print_cli_error("wait", &e),
                        };
                        if v != "present" && v != "absent" {
                            eprintln!("error: invalid choice '{v}' for --state");
                            return 2;
                        }
                        args.insert("state".to_string(), Value::String(v));
                    }
                    "--timeout-ms" => {
                        let v = match next_opt_val(flag, inline, sub_args, &mut i)
                            .and_then(|s| parse_i64_opt(flag, &s))
                        {
                            Ok(v) => v,
                            Err(e) => return print_cli_error("wait", &e),
                        };
                        args.insert("timeout_ms".to_string(), json!(v));
                    }
                    "--interval-ms" => {
                        let v = match next_opt_val(flag, inline, sub_args, &mut i)
                            .and_then(|s| parse_i64_opt(flag, &s))
                        {
                            Ok(v) => v,
                            Err(e) => return print_cli_error("wait", &e),
                        };
                        args.insert("interval_ms".to_string(), json!(v));
                    }
                    _ => match try_parse_common_flag(flag, inline, sub_args, &mut i, &mut sub_cfg) {
                        Ok(true) => {}
                        Ok(false) => {
                            eprintln!("error: unrecognized argument: {cur}");
                            return 2;
                        }
                        Err(e) => {
                            eprintln!("error: {e}");
                            return 2;
                        }
                    },
                }
            }
            let mut engine = OnixIosMcpEngine::new(merged_cfg(global_cfg, sub_cfg));
            match engine.tool_wait_for_element(&args) {
                Ok(res) => {
                    print_pretty(&res);
                    if res.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                        0
                    } else {
                        1
                    }
                }
                Err(e) => print_cli_error("wait", &e),
            }
        }

        "diff" => {
            let mut before: Option<String> = None;
            let mut after: Option<String> = None;
            let mut delay_ms: i64 = 0;
            let mut i = 0;
            while i < sub_args.len() {
                let cur = &sub_args[i];
                let (flag, inline) = split_opt(cur);
                i += 1;
                match flag {
                    "--before" => {
                        before = match next_opt_val(flag, inline, sub_args, &mut i) {
                            Ok(v) => Some(v),
                            Err(e) => return print_cli_error("diff", &e),
                        };
                    }
                    "--after" => {
                        after = match next_opt_val(flag, inline, sub_args, &mut i) {
                            Ok(v) => Some(v),
                            Err(e) => return print_cli_error("diff", &e),
                        };
                    }
                    "--delay-ms" => {
                        delay_ms = match next_opt_val(flag, inline, sub_args, &mut i)
                            .and_then(|s| parse_i64_opt(flag, &s))
                        {
                            Ok(v) => v,
                            Err(e) => return print_cli_error("diff", &e),
                        };
                    }
                    _ => match try_parse_common_flag(flag, inline, sub_args, &mut i, &mut sub_cfg) {
                        Ok(true) => {}
                        Ok(false) => {
                            eprintln!("error: unrecognized argument: {cur}");
                            return 2;
                        }
                        Err(e) => {
                            eprintln!("error: {e}");
                            return 2;
                        }
                    },
                }
            }
            let mut engine = OnixIosMcpEngine::new(merged_cfg(global_cfg, sub_cfg));
            let res = match (before, after) {
                (Some(b_path), Some(a_path)) => load_elements_file(&b_path).and_then(|be| {
                    load_elements_file(&a_path).and_then(|ae| {
                        let mut m = Map::new();
                        m.insert("before_elements".to_string(), Value::Array(be));
                        m.insert("after_elements".to_string(), Value::Array(ae));
                        engine.tool_diff_tree(&m)
                    })
                }),
                (Some(b_path), None) => load_elements_file(&b_path).and_then(|be| {
                    let snap_b = engine.ensure_snapshot(true, None)?;
                    let mut m = Map::new();
                    m.insert("before_elements".to_string(), Value::Array(be));
                    m.insert("after_elements".to_string(), Value::Array(snap_b.elements));
                    engine.tool_diff_tree(&m)
                }),
                (None, _) => engine.ensure_snapshot(true, None).and_then(|snap_a| {
                    if delay_ms > 0 {
                        thread::sleep(Duration::from_millis(delay_ms as u64));
                    }
                    let snap_b = engine.ensure_snapshot(true, None)?;
                    let mut m = Map::new();
                    m.insert(
                        "from_snapshot_id".to_string(),
                        Value::String(snap_a.snapshot_id),
                    );
                    m.insert(
                        "to_snapshot_id".to_string(),
                        Value::String(snap_b.snapshot_id),
                    );
                    engine.tool_diff_tree(&m)
                }),
            };
            match res {
                Ok(v) => {
                    print_pretty(&v);
                    0
                }
                Err(e) => print_cli_error("diff", &e),
            }
        }

        "status" => {
            let mut probe_ax = false;
            let mut i = 0;
            while i < sub_args.len() {
                let cur = &sub_args[i];
                let (flag, inline) = split_opt(cur);
                i += 1;
                match flag {
                    "--probe-ax" => probe_ax = true,
                    _ => match try_parse_common_flag(flag, inline, sub_args, &mut i, &mut sub_cfg) {
                        Ok(true) => {}
                        Ok(false) => {
                            eprintln!("error: unrecognized argument: {cur}");
                            return 2;
                        }
                        Err(e) => {
                            eprintln!("error: {e}");
                            return 2;
                        }
                    },
                }
            }
            let mut engine = OnixIosMcpEngine::new(merged_cfg(global_cfg, sub_cfg));
            let mut args = Map::new();
            args.insert("probe_ax".to_string(), Value::Bool(probe_ax));
            match engine.tool_status(&args) {
                Ok(res) => {
                    print_pretty(&res);
                    0
                }
                Err(e) => print_cli_error("status", &e),
            }
        }

        "hinge" => {
            let mut args = Map::new();
            let mut pose_pos: Option<String> = None;
            let mut i = 0;
            while i < sub_args.len() {
                let cur = &sub_args[i];
                let (flag, inline) = split_opt(cur);
                i += 1;
                if flag.starts_with("--") {
                    match flag {
                        "--degrees" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i)
                                .and_then(|s| parse_f64_opt(flag, &s))
                            {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("hinge", &e),
                            };
                            args.insert("degrees".to_string(), json!(v));
                        }
                        "--duration-ms" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i)
                                .and_then(|s| parse_i64_opt(flag, &s))
                            {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("hinge", &e),
                            };
                            args.insert("duration_ms".to_string(), json!(v));
                        }
                        "--dry-run" => {
                            args.insert("dry_run".to_string(), Value::Bool(true));
                        }
                        _ => {
                            match try_parse_common_flag(flag, inline, sub_args, &mut i, &mut sub_cfg)
                            {
                                Ok(true) => {}
                                Ok(false) => {
                                    eprintln!("error: unrecognized argument: {cur}");
                                    return 2;
                                }
                                Err(e) => {
                                    eprintln!("error: {e}");
                                    return 2;
                                }
                            }
                        }
                    }
                } else if pose_pos.is_none() {
                    pose_pos = Some(cur.clone());
                } else {
                    eprintln!("error: unrecognized argument: {cur}");
                    return 2;
                }
            }
            let Some(pose) = pose_pos else {
                eprintln!("error: the following arguments are required: pose");
                return 2;
            };
            if !matches!(pose.as_str(), "fold" | "unfold" | "angle") {
                eprintln!("error: invalid choice '{pose}' (choose from 'fold', 'unfold', 'angle')");
                return 2;
            }
            args.insert("pose".to_string(), Value::String(pose));
            let engine = OnixIosMcpEngine::new(merged_cfg(global_cfg, sub_cfg));
            match engine.tool_set_hinge(&args) {
                Ok(res) => {
                    print_pretty(&res);
                    0
                }
                Err(e) => print_cli_error("hinge", &e),
            }
        }

        "display-out" => {
            let mut args = Map::new();
            let mut action_pos: Option<String> = None;
            let mut i = 0;
            while i < sub_args.len() {
                let cur = &sub_args[i];
                let (flag, inline) = split_opt(cur);
                i += 1;
                if flag.starts_with("--") {
                    match flag {
                        "--size" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i) {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("display-out", &e),
                            };
                            args.insert("size".to_string(), Value::String(v));
                        }
                        "--scale" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i)
                                .and_then(|s| parse_f64_opt(flag, &s))
                            {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("display-out", &e),
                            };
                            args.insert("scale".to_string(), json!(v));
                        }
                        "--mode" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i) {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("display-out", &e),
                            };
                            if v != "external" && v != "integrated" {
                                eprintln!("error: invalid choice '{v}' for --mode");
                                return 2;
                            }
                            args.insert("mode".to_string(), Value::String(v));
                        }
                        "--display-id" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i)
                                .and_then(|s| parse_i64_opt(flag, &s))
                            {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("display-out", &e),
                            };
                            args.insert("display_id".to_string(), json!(v));
                        }
                        "--wayland-native" => {
                            args.insert("wayland_native".to_string(), Value::Bool(true));
                        }
                        "--capabilities" => {
                            let v = match next_opt_val(flag, inline, sub_args, &mut i) {
                                Ok(v) => v,
                                Err(e) => return print_cli_error("display-out", &e),
                            };
                            args.insert("capabilities_path".to_string(), Value::String(v));
                        }
                        "--dry-run" => {
                            args.insert("dry_run".to_string(), Value::Bool(true));
                        }
                        _ => {
                            match try_parse_common_flag(flag, inline, sub_args, &mut i, &mut sub_cfg)
                            {
                                Ok(true) => {}
                                Ok(false) => {
                                    eprintln!("error: unrecognized argument: {cur}");
                                    return 2;
                                }
                                Err(e) => {
                                    eprintln!("error: {e}");
                                    return 2;
                                }
                            }
                        }
                    }
                } else if action_pos.is_none() {
                    action_pos = Some(cur.clone());
                } else {
                    eprintln!("error: unrecognized argument: {cur}");
                    return 2;
                }
            }
            let action = action_pos.unwrap_or_else(|| "status".to_string());
            if !matches!(action.as_str(), "enable" | "disable" | "open" | "status") {
                eprintln!(
                    "error: invalid choice '{action}' (choose from 'enable', 'disable', 'open', 'status')"
                );
                return 2;
            }
            args.insert("action".to_string(), Value::String(action));
            let engine = OnixIosMcpEngine::new(merged_cfg(global_cfg, sub_cfg));
            match engine.tool_display_out(&args) {
                Ok(res) => {
                    print_pretty(&res);
                    0
                }
                Err(e) => print_cli_error("display-out", &e),
            }
        }

        other => {
            eprintln!("error: invalid subcommand '{other}'");
            2
        }
    }
}
