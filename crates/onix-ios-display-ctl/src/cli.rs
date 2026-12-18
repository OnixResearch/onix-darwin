// SPDX-License-Identifier: Apache-2.0

//! CLI argument parser and command dispatch for `onix-ios-display-ctl`.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::ipc::send_unix_ndjson;
use crate::server::{DaemonConfig, DisplayControlDaemon, install_signal_handlers};
use crate::simfb_builder::{BuildSimfbArgs, run_build_simfb};
use crate::types::{
    PROTOCOL_VERSION, VERSION, compute_reflow_geometry, find_preset, parse_logical_size,
    preset_entries_json, preset_names_csv, print_json,
};

#[derive(Debug, Clone)]
pub enum CliCommand {
    Version,
    Help(String),
    ListPresets { as_json: bool, pretty: bool },
    Serve(DaemonConfig),
    Reflow(ReflowArgs),
    Preset(PresetArgs),
    Client(ClientArgs),
    BuildSimfb(BuildSimfbArgs),
}

#[derive(Debug, Clone)]
pub struct ReflowArgs {
    pub sock: Option<String>,
    pub display: i64,
    pub logical_size: Option<String>,
    pub logical_width: Option<f64>,
    pub logical_height: Option<f64>,
    pub scale: f64,
    pub timeout: f64,
    pub dry_run: bool,
    pub pretty: bool,
}

#[derive(Debug, Clone)]
pub struct PresetArgs {
    pub preset_name: Option<String>,
    pub sock: Option<String>,
    pub display: i64,
    pub scale: Option<f64>,
    pub list_presets: bool,
    pub as_json: bool,
    pub timeout: f64,
    pub dry_run: bool,
    pub pretty: bool,
}

#[derive(Debug, Clone)]
pub struct ClientArgs {
    pub ctrl_sock: String,
    pub timeout: f64,
    pub pretty: bool,
    pub action: ClientAction,
}

#[derive(Debug, Clone)]
pub enum ClientAction {
    Resize {
        display_id: i64,
        width: i64,
        height: i64,
        scale: Option<f64>,
        replug: Option<bool>,
    },
    Reflow {
        display_id: i64,
        logical_size: String,
        scale: f64,
    },
    Preset {
        preset_name: String,
        display_id: i64,
        scale: Option<f64>,
    },
    Add {
        display_id: Option<i64>,
        width: i64,
        height: i64,
        scale: f64,
        ring_path: Option<String>,
    },
    Remove {
        display_id: i64,
    },
    List,
    Status,
    Shutdown,
}

const TOP_HELP: &str = "\
usage: onix-ios-display-ctl [-h] [--version] [--list-presets] [--json] [--pretty]
                            {serve,reflow,preset,client,build-simfb} ...

OnixOS iPadOS/iOS Dynamic Display, Responsive Reflow & Multi-Display Control Plane (onix-simfb-ctrl-v1)

subcommands:
  serve         Run the AF_UNIX NDJSON display control daemon
  reflow        Compute zero-letterbox even physical pixels & UIKit size classes and reflow a virtual display
  preset        Apply a named responsive reflow preset or list built-in presets
  client        Send a command to a running onix-ios-display-ctl daemon
  build-simfb   Cross-compile patched arm64 SimFramebuffer.framework/SimFramebuffer purely on Linux";

fn take_opt_value(
    args: &[String],
    idx: &mut usize,
    inline: Option<&str>,
    flag: &str,
) -> Result<String, String> {
    if let Some(val) = inline {
        return Ok(val.to_string());
    }
    if *idx + 1 >= args.len() {
        return Err(format!("option {flag} requires a value"));
    }
    *idx += 1;
    Ok(args[*idx].clone())
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    if arg.starts_with("--")
        && let Some((k, v)) = arg.split_once('=')
    {
        return (k, Some(v));
    }
    (arg, None)
}

fn parse_i64(val: &str, flag: &str) -> Result<i64, String> {
    val.parse::<i64>()
        .map_err(|_| format!("invalid integer value for {flag}: '{val}'"))
}

fn parse_f64(val: &str, flag: &str) -> Result<f64, String> {
    val.parse::<f64>()
        .map_err(|_| format!("invalid float value for {flag}: '{val}'"))
}

pub fn parse_args(args: &[String]) -> Result<CliCommand, String> {
    let mut list_presets = false;
    let mut as_json = false;
    let mut pretty = false;
    let mut i = 0;

    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--version" => return Ok(CliCommand::Version),
            "-h" | "--help" => return Ok(CliCommand::Help(TOP_HELP.to_string())),
            "--list-presets" => {
                list_presets = true;
                i += 1;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            "--pretty" => {
                pretty = true;
                i += 1;
            }
            "serve" => return parse_serve(&args[i + 1..]),
            "reflow" => return parse_reflow(&args[i + 1..], pretty),
            "preset" => return parse_preset(&args[i + 1..], as_json, pretty),
            "client" => return parse_client(&args[i + 1..], pretty),
            "build-simfb" => return parse_build_simfb(&args[i + 1..], pretty),
            other if other.starts_with('-') => {
                return Err(format!("unrecognized argument: {other}"));
            }
            other => {
                return Err(format!(
                    "unknown subcommand '{other}' (expected serve, reflow, preset, client, or build-simfb)"
                ));
            }
        }
    }

    if list_presets {
        return Ok(CliCommand::ListPresets { as_json, pretty });
    }
    Err(TOP_HELP.to_string())
}

fn parse_serve(args: &[String]) -> Result<CliCommand, String> {
    let mut ctrl_sock: Option<String> = None;
    let mut simfb_backend_sock: Option<String> = None;
    let mut hid_sock: Option<String> = None;
    let mut auto_orientation: Option<bool> = None;
    let mut scene_ctrl_sock: Option<String> = None;
    let mut scene_id: Option<String> = None;
    let mut ring_path: Option<String> = None;
    let mut synthetic_sfbr: Option<String> = None;
    let mut width: i64 = 1179;
    let mut height: i64 = 2556;
    let mut scale: f64 = 2.0;
    let mut fps: f64 = 30.0;
    let mut ready_file: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                return Ok(CliCommand::Help(
                    "usage: onix-ios-display-ctl serve --ctrl-sock PATH [options]".to_string(),
                ));
            }
            "--ctrl-sock" => ctrl_sock = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--simfb-backend-sock" => {
                simfb_backend_sock = Some(take_opt_value(args, &mut i, inline, flag)?);
            }
            "--hid-sock" => hid_sock = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--auto-orientation" => auto_orientation = Some(true),
            "--no-auto-orientation" => auto_orientation = Some(false),
            "--scene-ctrl-sock" => {
                scene_ctrl_sock = Some(take_opt_value(args, &mut i, inline, flag)?);
            }
            "--scene-id" => scene_id = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--ring" => ring_path = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--synthetic-sfbr" => {
                synthetic_sfbr = Some(take_opt_value(args, &mut i, inline, flag)?);
            }
            "--width" => width = parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?,
            "--height" => height = parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?,
            "--scale" => scale = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?,
            "--fps" => fps = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?,
            "--ready-file" => ready_file = Some(take_opt_value(args, &mut i, inline, flag)?),
            other => return Err(format!("serve: unrecognized argument: {other}")),
        }
        i += 1;
    }

    let ctrl_sock = ctrl_sock.ok_or_else(|| "serve: --ctrl-sock is required".to_string())?;
    Ok(CliCommand::Serve(DaemonConfig {
        ctrl_sock,
        width,
        height,
        scale,
        simfb_backend_sock,
        hid_sock,
        auto_orientation,
        scene_ctrl_sock,
        scene_id,
        ring_path,
        synthetic_sfbr,
        fps,
        ready_file,
    }))
}

fn parse_reflow(args: &[String], inherit_pretty: bool) -> Result<CliCommand, String> {
    let mut sock: Option<String> = None;
    let mut display: i64 = 0;
    let mut logical_size: Option<String> = None;
    let mut logical_width: Option<f64> = None;
    let mut logical_height: Option<f64> = None;
    let mut scale: f64 = 2.0;
    let mut timeout: f64 = 5.0;
    let mut dry_run = false;
    let mut pretty = inherit_pretty;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                return Ok(CliCommand::Help(
                    "usage: onix-ios-display-ctl reflow [--sock PATH] [--display ID] --logical-size WxH [--scale S]".to_string(),
                ));
            }
            "--sock" | "--ctrl-sock" => sock = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--display" | "--display-id" => {
                display = parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            "--logical-size" => logical_size = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--logical-width" => {
                logical_width = Some(parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?);
            }
            "--logical-height" => {
                logical_height = Some(parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?);
            }
            "--scale" => scale = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?,
            "--timeout" => timeout = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?,
            "--dry-run" => dry_run = true,
            "--pretty" => pretty = true,
            other => return Err(format!("reflow: unrecognized argument: {other}")),
        }
        i += 1;
    }

    Ok(CliCommand::Reflow(ReflowArgs {
        sock,
        display,
        logical_size,
        logical_width,
        logical_height,
        scale,
        timeout,
        dry_run,
        pretty,
    }))
}

fn parse_preset(
    args: &[String],
    inherit_json: bool,
    inherit_pretty: bool,
) -> Result<CliCommand, String> {
    let mut preset_name: Option<String> = None;
    let mut sock: Option<String> = None;
    let mut display: i64 = 0;
    let mut scale: Option<f64> = None;
    let mut list_presets = false;
    let mut as_json = inherit_json;
    let mut timeout: f64 = 5.0;
    let mut dry_run = false;
    let mut pretty = inherit_pretty;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                return Ok(CliCommand::Help(
                    "usage: onix-ios-display-ctl preset [NAME] [--sock PATH] [--display ID] [--list-presets [--json]]".to_string(),
                ));
            }
            "--sock" | "--ctrl-sock" => sock = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--display" | "--display-id" => {
                display = parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            "--scale" => {
                scale = Some(parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?);
            }
            "--list-presets" => list_presets = true,
            "--json" => as_json = true,
            "--timeout" => timeout = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?,
            "--dry-run" => dry_run = true,
            "--pretty" => pretty = true,
            other if other.starts_with('-') => {
                return Err(format!("preset: unrecognized argument: {other}"));
            }
            pos => {
                if preset_name.is_some() {
                    return Err(format!("preset: unexpected positional argument: {pos}"));
                }
                preset_name = Some(pos.to_string());
            }
        }
        i += 1;
    }

    Ok(CliCommand::Preset(PresetArgs {
        preset_name,
        sock,
        display,
        scale,
        list_presets,
        as_json,
        timeout,
        dry_run,
        pretty,
    }))
}

fn parse_client(args: &[String], inherit_pretty: bool) -> Result<CliCommand, String> {
    let mut ctrl_sock: Option<String> = None;
    let mut timeout: f64 = 5.0;
    let mut pretty = inherit_pretty;
    let mut action_name: Option<String> = None;
    let mut action_start: usize = args.len();

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                return Ok(CliCommand::Help(
                    "usage: onix-ios-display-ctl client --ctrl-sock PATH {resize,reflow,preset,add,remove,list,status,shutdown} ...".to_string(),
                ));
            }
            "--ctrl-sock" => ctrl_sock = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--timeout" => timeout = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?,
            "--pretty" => pretty = true,
            other if other.starts_with('-') => {
                return Err(format!("client: unrecognized argument: {other}"));
            }
            act => {
                action_name = Some(act.to_string());
                action_start = i + 1;
                break;
            }
        }
        i += 1;
    }

    let ctrl_sock = ctrl_sock.ok_or_else(|| "client: --ctrl-sock is required".to_string())?;
    let action_name =
        action_name.ok_or_else(|| "client: action is required (resize|reflow|preset|add|remove|list|status|shutdown)".to_string())?;
    let rest = &args[action_start..];

    let action = match action_name.as_str() {
        "resize" => parse_client_resize(rest, &mut pretty, &mut timeout)?,
        "reflow" => parse_client_reflow(rest, &mut pretty, &mut timeout)?,
        "preset" => parse_client_preset(rest, &mut pretty, &mut timeout)?,
        "add" => parse_client_add(rest, &mut pretty, &mut timeout)?,
        "remove" => parse_client_remove(rest, &mut pretty, &mut timeout)?,
        "list" => {
            parse_client_noargs("list", rest, &mut pretty, &mut timeout)?;
            ClientAction::List
        }
        "status" => {
            parse_client_noargs("status", rest, &mut pretty, &mut timeout)?;
            ClientAction::Status
        }
        "shutdown" => {
            parse_client_noargs("shutdown", rest, &mut pretty, &mut timeout)?;
            ClientAction::Shutdown
        }
        other => return Err(format!("client: unknown action '{other}'")),
    };

    Ok(CliCommand::Client(ClientArgs {
        ctrl_sock,
        timeout,
        pretty,
        action,
    }))
}

fn parse_client_noargs(
    name: &str,
    args: &[String],
    pretty: &mut bool,
    timeout: &mut f64,
) -> Result<(), String> {
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--pretty" => *pretty = true,
            "--timeout" => {
                *timeout = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            other => return Err(format!("client {name}: unrecognized argument: {other}")),
        }
        i += 1;
    }
    Ok(())
}

fn parse_client_resize(
    args: &[String],
    pretty: &mut bool,
    timeout: &mut f64,
) -> Result<ClientAction, String> {
    let mut display_id: i64 = 0;
    let mut width: Option<i64> = None;
    let mut height: Option<i64> = None;
    let mut scale: Option<f64> = None;
    let mut replug: Option<bool> = None;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--display-id" | "--display" => {
                display_id = parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            "--width" => {
                width = Some(parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?);
            }
            "--height" => {
                height = Some(parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?);
            }
            "--scale" => {
                scale = Some(parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?);
            }
            "--replug" => replug = Some(true),
            "--no-replug" => replug = Some(false),
            "--pretty" => *pretty = true,
            "--timeout" => {
                *timeout = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            other => return Err(format!("client resize: unrecognized argument: {other}")),
        }
        i += 1;
    }
    let width = width.ok_or_else(|| "client resize: --width is required".to_string())?;
    let height = height.ok_or_else(|| "client resize: --height is required".to_string())?;
    Ok(ClientAction::Resize {
        display_id,
        width,
        height,
        scale,
        replug,
    })
}

fn parse_client_reflow(
    args: &[String],
    pretty: &mut bool,
    timeout: &mut f64,
) -> Result<ClientAction, String> {
    let mut display_id: i64 = 0;
    let mut logical_size: Option<String> = None;
    let mut scale: f64 = 2.0;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--display-id" | "--display" => {
                display_id = parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            "--logical-size" => logical_size = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--scale" => scale = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?,
            "--pretty" => *pretty = true,
            "--timeout" => {
                *timeout = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            other => return Err(format!("client reflow: unrecognized argument: {other}")),
        }
        i += 1;
    }
    let logical_size =
        logical_size.ok_or_else(|| "client reflow: --logical-size is required".to_string())?;
    Ok(ClientAction::Reflow {
        display_id,
        logical_size,
        scale,
    })
}

fn parse_client_preset(
    args: &[String],
    pretty: &mut bool,
    timeout: &mut f64,
) -> Result<ClientAction, String> {
    let mut preset_name: Option<String> = None;
    let mut display_id: i64 = 0;
    let mut scale: Option<f64> = None;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--display-id" | "--display" => {
                display_id = parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            "--scale" => {
                scale = Some(parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?);
            }
            "--pretty" => *pretty = true,
            "--timeout" => {
                *timeout = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            other if other.starts_with('-') => {
                return Err(format!("client preset: unrecognized argument: {other}"));
            }
            pos => {
                if preset_name.is_some() {
                    return Err(format!(
                        "client preset: unexpected positional argument: {pos}"
                    ));
                }
                preset_name = Some(pos.to_string());
            }
        }
        i += 1;
    }
    let preset_name =
        preset_name.ok_or_else(|| "client preset: preset_name is required".to_string())?;
    Ok(ClientAction::Preset {
        preset_name,
        display_id,
        scale,
    })
}

fn parse_client_add(
    args: &[String],
    pretty: &mut bool,
    timeout: &mut f64,
) -> Result<ClientAction, String> {
    let mut display_id: Option<i64> = None;
    let mut width: Option<i64> = None;
    let mut height: Option<i64> = None;
    let mut scale: f64 = 2.0;
    let mut ring_path: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--display-id" | "--display" => {
                display_id = Some(parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?);
            }
            "--width" => {
                width = Some(parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?);
            }
            "--height" => {
                height = Some(parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?);
            }
            "--scale" => scale = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?,
            "--ring-path" => ring_path = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--pretty" => *pretty = true,
            "--timeout" => {
                *timeout = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            other => return Err(format!("client add: unrecognized argument: {other}")),
        }
        i += 1;
    }
    let width = width.ok_or_else(|| "client add: --width is required".to_string())?;
    let height = height.ok_or_else(|| "client add: --height is required".to_string())?;
    Ok(ClientAction::Add {
        display_id,
        width,
        height,
        scale,
        ring_path,
    })
}

fn parse_client_remove(
    args: &[String],
    pretty: &mut bool,
    timeout: &mut f64,
) -> Result<ClientAction, String> {
    let mut display_id: Option<i64> = None;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--display-id" | "--display" => {
                display_id = Some(parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?);
            }
            "--pretty" => *pretty = true,
            "--timeout" => {
                *timeout = parse_f64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            other => return Err(format!("client remove: unrecognized argument: {other}")),
        }
        i += 1;
    }
    let display_id =
        display_id.ok_or_else(|| "client remove: --display-id is required".to_string())?;
    Ok(ClientAction::Remove { display_id })
}

fn parse_build_simfb(args: &[String], inherit_pretty: bool) -> Result<CliCommand, String> {
    let mut out = BuildSimfbArgs {
        pretty: inherit_pretty,
        ..BuildSimfbArgs::default()
    };

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                return Ok(CliCommand::Help(
                    "usage: onix-ios-display-ctl build-simfb [--simfb-c PATH] [--output PATH] [--dry-run] [--install] [--restore]".to_string(),
                ));
            }
            "--simfb-c" => out.simfb_c = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--x86sim-data" => out.x86sim_data = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--patch" => out.patch = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--no-patch" => out.no_patch = true,
            "--output" | "-o" => out.output = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--install" => out.install = true,
            "--install-target" => {
                out.install_target = Some(take_opt_value(args, &mut i, inline, flag)?);
            }
            "--restore" => out.restore = true,
            "--clang" => out.clang = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--lld" => out.lld = Some(take_opt_value(args, &mut i, inline, flag)?),
            "--width0" => {
                out.width0 = parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            "--height0" => {
                out.height0 = parse_i64(&take_opt_value(args, &mut i, inline, flag)?, flag)?;
            }
            "--dry-run" => out.dry_run = true,
            "--pretty" => out.pretty = true,
            other => return Err(format!("build-simfb: unrecognized argument: {other}")),
        }
        i += 1;
    }

    Ok(CliCommand::BuildSimfb(out))
}

pub fn run_command(cmd: CliCommand) -> i32 {
    match cmd {
        CliCommand::Version => {
            println!("onix-ios-display-ctl {VERSION}");
            0
        }
        CliCommand::Help(text) => {
            println!("{text}");
            0
        }
        CliCommand::ListPresets { as_json, pretty } => cmd_list_presets(as_json, pretty),
        CliCommand::Serve(cfg) => cmd_serve(cfg),
        CliCommand::Reflow(args) => cmd_reflow(&args),
        CliCommand::Preset(args) => cmd_preset(&args),
        CliCommand::Client(args) => cmd_client(&args),
        CliCommand::BuildSimfb(args) => run_build_simfb(&args),
    }
}

fn cmd_serve(cfg: DaemonConfig) -> i32 {
    let daemon = match DisplayControlDaemon::new(cfg) {
        Ok(d) => Arc::new(d),
        Err(err) => {
            eprintln!("onix-ios-display-ctl serve: {err}");
            return 1;
        }
    };
    install_signal_handlers();
    match daemon.serve_forever() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("onix-ios-display-ctl serve: {err}");
            1
        }
    }
}

pub fn cmd_list_presets(as_json: bool, pretty: bool) -> i32 {
    let entries = preset_entries_json();
    if as_json {
        let mut presets_map = Map::new();
        for e in &entries {
            if let Some(name) = e.get("name").and_then(Value::as_str) {
                presets_map.insert(name.to_string(), e.clone());
            }
        }
        let payload = json!({
            "ok": true,
            "protocol": PROTOCOL_VERSION,
            "version": VERSION,
            "presets": Value::Object(presets_map),
            "preset_list": entries,
        });
        print_json(&payload, pretty);
        return 0;
    }
    for e in &entries {
        let name = e.get("name").and_then(Value::as_str).unwrap_or("");
        let spec = e.get("spec").and_then(Value::as_str).unwrap_or("");
        let pw = e.get("physical_width").and_then(Value::as_u64).unwrap_or(0);
        let ph = e.get("physical_height").and_then(Value::as_u64).unwrap_or(0);
        let sc = e.get("uikit_scale").and_then(Value::as_u64).unwrap_or(1);
        let hcls = e
            .get("horizontal_size_class")
            .and_then(Value::as_str)
            .unwrap_or("");
        let vcls = e
            .get("vertical_size_class")
            .and_then(Value::as_str)
            .unwrap_or("");
        let desc = e.get("description").and_then(Value::as_str).unwrap_or("");
        println!("{name:16} {spec:13} -> {pw}x{ph}@{sc}x [{hcls}/{vcls}]  {desc}");
    }
    0
}

fn cmd_reflow(args: &ReflowArgs) -> i32 {
    let parsed = (|| -> Result<(f64, f64, crate::types::ReflowGeometry), String> {
        let (lw, lh) = if let Some(ref spec) = args.logical_size {
            parse_logical_size(spec)?
        } else if let (Some(w), Some(h)) = (args.logical_width, args.logical_height) {
            (w, h)
        } else {
            return Err(
                "reflow requires --logical-size WxH (or --logical-width and --logical-height)"
                    .to_string(),
            );
        };
        let geom = compute_reflow_geometry(lw, lh, args.scale)?;
        Ok((lw, lh, geom))
    })();

    let (lw, lh, geom) = match parsed {
        Ok(v) => v,
        Err(err) => {
            print_json(
                &json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-reflow",
                    "error": err,
                }),
                false,
            );
            return 1;
        }
    };

    if args.dry_run {
        print_json(
            &json!({
                "ok": true,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-reflow",
                "dry_run": true,
                "display_id": args.display,
                "reflow": geom.to_json(),
            }),
            args.pretty,
        );
        return 0;
    }

    let Some(ref sock) = args.sock else {
        print_json(
            &json!({
                "ok": false,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-reflow",
                "error": "--sock (or --ctrl-sock) is required unless --dry-run is set",
            }),
            false,
        );
        return 1;
    };

    let payload = json!({
        "cmd": "display-reflow",
        "display_id": args.display,
        "logical_width": lw,
        "logical_height": lh,
        "scale": args.scale,
    });
    match send_unix_ndjson(sock, &payload, args.timeout, true) {
        Ok(Some(reply)) => {
            print_json(&reply, args.pretty);
            if reply.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            }
        }
        Ok(None) => {
            print_json(
                &json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-reflow",
                    "error": "connection failed",
                }),
                false,
            );
            1
        }
        Err(err) => {
            print_json(
                &json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-reflow",
                    "error": err,
                }),
                false,
            );
            1
        }
    }
}

fn cmd_preset(args: &PresetArgs) -> i32 {
    if args.list_presets {
        return cmd_list_presets(args.as_json, args.pretty);
    }

    let Some(ref name) = args.preset_name else {
        print_json(
            &json!({
                "ok": false,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-preset",
                "error": format!(
                    "missing preset name (available: {}); or pass --list-presets",
                    preset_names_csv()
                ),
            }),
            false,
        );
        return 1;
    };

    let Some(cfg) = find_preset(name) else {
        print_json(
            &json!({
                "ok": false,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-preset",
                "error": format!(
                    "unknown preset '{name}'; expected one of {}",
                    preset_names_csv()
                ),
            }),
            false,
        );
        return 1;
    };

    let use_scale = args.scale.unwrap_or(cfg.scale);
    let geom = match compute_reflow_geometry(cfg.logical_width, cfg.logical_height, use_scale) {
        Ok(g) => g,
        Err(err) => {
            print_json(
                &json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-preset",
                    "error": err,
                }),
                false,
            );
            return 1;
        }
    };

    if args.dry_run {
        print_json(
            &json!({
                "ok": true,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-preset",
                "dry_run": true,
                "preset": cfg.name,
                "spec": cfg.spec,
                "display_id": args.display,
                "reflow": geom.to_json(),
            }),
            args.pretty,
        );
        return 0;
    }

    let Some(ref sock) = args.sock else {
        print_json(
            &json!({
                "ok": false,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-preset",
                "error": "--sock (or --ctrl-sock) is required unless --dry-run or --list-presets is set",
            }),
            false,
        );
        return 1;
    };

    let payload = json!({
        "cmd": "display-preset",
        "preset": cfg.name,
        "display_id": args.display,
        "scale": use_scale,
    });
    match send_unix_ndjson(sock, &payload, args.timeout, true) {
        Ok(Some(reply)) => {
            print_json(&reply, args.pretty);
            if reply.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            }
        }
        Ok(None) => {
            print_json(
                &json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-preset",
                    "error": "connection failed",
                }),
                false,
            );
            1
        }
        Err(err) => {
            print_json(
                &json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-preset",
                    "error": err,
                }),
                false,
            );
            1
        }
    }
}

fn cmd_client(args: &ClientArgs) -> i32 {
    let payload: Value = match &args.action {
        ClientAction::Resize {
            display_id,
            width,
            height,
            scale,
            replug,
        } => {
            let mut m = Map::new();
            m.insert("cmd".to_string(), json!("display-resize"));
            m.insert("display_id".to_string(), json!(display_id));
            m.insert("width".to_string(), json!(width));
            m.insert("height".to_string(), json!(height));
            if let Some(s) = scale {
                m.insert("scale".to_string(), json!(s));
            }
            if let Some(r) = replug {
                m.insert("replug".to_string(), json!(r));
            }
            Value::Object(m)
        }
        ClientAction::Reflow {
            display_id,
            logical_size,
            scale,
        } => {
            let (lw, lh) = match parse_logical_size(logical_size) {
                Ok(dims) => dims,
                Err(err) => {
                    print_json(
                        &json!({
                            "ok": false,
                            "protocol": PROTOCOL_VERSION,
                            "cmd": "display-reflow",
                            "error": err,
                        }),
                        false,
                    );
                    return 1;
                }
            };
            json!({
                "cmd": "display-reflow",
                "display_id": display_id,
                "logical_width": lw,
                "logical_height": lh,
                "scale": scale,
            })
        }
        ClientAction::Preset {
            preset_name,
            display_id,
            scale,
        } => {
            let mut m = Map::new();
            m.insert("cmd".to_string(), json!("display-preset"));
            m.insert("preset".to_string(), json!(preset_name));
            m.insert("display_id".to_string(), json!(display_id));
            if let Some(s) = scale {
                m.insert("scale".to_string(), json!(s));
            }
            Value::Object(m)
        }
        ClientAction::Add {
            display_id,
            width,
            height,
            scale,
            ring_path,
        } => {
            let mut m = Map::new();
            m.insert("cmd".to_string(), json!("display-add"));
            m.insert("width".to_string(), json!(width));
            m.insert("height".to_string(), json!(height));
            m.insert("scale".to_string(), json!(scale));
            if let Some(did) = display_id {
                m.insert("display_id".to_string(), json!(did));
            }
            if let Some(rp) = ring_path {
                m.insert("ring_path".to_string(), json!(rp));
            }
            Value::Object(m)
        }
        ClientAction::Remove { display_id } => json!({
            "cmd": "display-remove",
            "display_id": display_id,
        }),
        ClientAction::List => json!({ "cmd": "display-list" }),
        ClientAction::Status => json!({ "cmd": "status" }),
        ClientAction::Shutdown => json!({ "cmd": "shutdown" }),
    };

    match send_unix_ndjson(&args.ctrl_sock, &payload, args.timeout, true) {
        Ok(Some(reply)) => {
            print_json(&reply, args.pretty);
            if reply.get("ok").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            }
        }
        Ok(None) => {
            print_json(
                &json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "error": "connection failed",
                }),
                false,
            );
            1
        }
        Err(err) => {
            print_json(
                &json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "error": err,
                }),
                false,
            );
            1
        }
    }
}
