// SPDX-License-Identifier: GPL-3.0-or-later

//! `onix-iosd`: Native Linux desktop session daemon for x86Sim iPadOS/iOS apps.

mod core;
mod daemon;
mod rpc;
mod rpc_outbox;
mod watchers;

use std::env;
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::core::{
    DEFAULT_DEVICE, DEFAULT_LINUX_DIRS, DEFAULT_MODEL, DEFAULT_PRESET, MEDIA_HID_ACTIONS,
    VALID_BIOMETRIC_ACTIONS, VALID_CONTRASTS, VALID_PRESETS, VALID_THEMES, normalize_dev_slug,
    parse_linux_dirs_str,
};
use crate::daemon::{
    DaemonConfig, OnixIosDaemon, default_ring_idle_ms, default_shared_dir, default_socket_path,
    expand_tilde, resolve_in_path, send_socket_request,
};

fn env_or(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn default_x86sim_bin() -> String {
    if let Ok(v) = env::var("ONIX_IOSD_DEFAULT_X86SIM_BIN")
        && !v.is_empty()
    {
        return v;
    }
    resolve_in_path("x86sim").unwrap_or_else(|| "x86sim".to_string())
}

fn looks_like_negative_number(s: &str) -> bool {
    s.starts_with('-') && s.len() > 1 && s.parse::<f64>().is_ok()
}

/// Split `--flag=value` into `("--flag", Some("value"))` or `("--flag", None)`.
fn split_opt(arg: &str) -> (&str, Option<&str>) {
    if let Some((k, v)) = arg.split_once('=') {
        (k, Some(v))
    } else {
        (arg, None)
    }
}

fn take_val(
    flag: &str,
    inline: Option<&str>,
    args: &[String],
    idx: &mut usize,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("argument {flag}: expected one argument"))
}

fn validate_choice(flag: &str, val: &str, choices: &[&str]) -> Result<(), String> {
    if choices.contains(&val) {
        Ok(())
    } else {
        let joined = choices.join(", ");
        Err(format!(
            "argument {flag}: invalid choice: '{val}' (choose from {joined})"
        ))
    }
}

fn print_top_help() {
    println!(
        "usage: onix-iosd [-h] {{serve,client}} ...\n\
\n\
Native Linux desktop session daemon for x86Sim iPadOS/iOS apps.\n\
\n\
subcommands:\n\
  serve     Run the onix-iosd control daemon\n\
  client    Send a JSON RPC command to running onix-iosd\n"
    );
}

fn print_serve_help() {
    println!(
        "usage: onix-iosd serve [options]\n\
\n\
Run the onix-iosd control daemon.\n\
\n\
options:\n\
  --socket PATH                AF_UNIX control socket path\n\
  --device NAME                Primary warm simulator device name (default: {DEFAULT_DEVICE})\n\
  --model MODEL                Simulator device model (default: {DEFAULT_MODEL})\n\
  --preset {{full,lean,minimal}} Device feature preset (default: {DEFAULT_PRESET})\n\
  --shared-dir DIR             Shared Linux host folder exposed inside iPadOS\n\
  --linux-dirs DIRS            Comma-separated Linux user folders symlinked into File Provider Storage\n\
  --ring-idle-ms MS            SIMFB_RING_IDLE_MS idle ring throttle in milliseconds\n\
  --pool-size N                Pre-warmed CoW overlay isolated slot count (default: 0)\n\
  --theme-sync / --no-theme-sync\n\
  --clipboard-sync / --no-clipboard-sync\n\
  --notifications / --no-notifications\n\
  --outbox-watch / --no-outbox-watch\n\
  --auto-open-outbox / --no-auto-open-outbox\n\
  --frontmost-poll / --no-frontmost-poll\n\
  --x86sim-bin PATH            Path to x86sim binary\n\
  --notify-bin PATH            Path to notify-send binary\n\
  --gdbus-bin PATH             Path to gdbus binary\n\
  --portal-cmd CMD             Optional custom command used to query portal color-scheme\n\
  --xdg-open-bin PATH          Path to xdg-open binary for Share Sheet outbox routing\n\
  --wl-paste-bin PATH          Path to wl-paste binary\n\
  --wl-copy-bin PATH           Path to wl-copy binary\n\
  --theme-interval SECS        Background theme poll interval in seconds\n\
  --clipboard-interval SECS    Clipboard poll interval in seconds\n\
  --notify-interval SECS       Notification log tail poll interval in seconds\n\
  --outbox-interval SECS       Outbox watcher poll interval in seconds\n\
  --frontmost-interval SECS    Frontmost app poll interval in seconds\n"
    );
}

fn print_client_help() {
    println!(
        "usage: onix-iosd client [--socket PATH] <subcommand> [args...]\n\
\n\
Send a JSON RPC command to running onix-iosd.\n\
\n\
subcommands:\n\
  status               Query daemon status\n\
  frontmost            Query live frontmost app bundle ID and App-Only Curtain state\n\
  set-frontmost        Atomically update frontmost app bundle ID and .frontmost file\n\
  acquire              Acquire warm or CoW-isolated device\n\
  release              Release an acquired device slot\n\
  sync-theme           Sync iOS appearance + contrast + accent from desktop portal\n\
  sync-shared-dir      Ensure Linux shared folder and standard user dir symlinks exist\n\
  notify               Dispatch a native desktop notification\n\
  biometric            Trigger Face ID biometric action via simhid.sock\n\
  location             Set or clear simulated GPS location via x86sim\n\
  push                 Deliver simulated APNs push notification via x86sim\n\
  profiles             List device-a64-profile-* and active pool devices\n\
  scan-outbox          Scan shared folder & Downloads for newly exported files\n\
  outbox-route         Route an exported iPadOS Share Sheet file to xdg-open\n\
  mark-inbound         Record a file path as inbound from Linux\n\
  register-window      Register an active iOS app window PID for click-to-focus\n\
  unregister-window    Unregister an iOS app window\n\
  focus-window         Activate tracked live app window via xdg-activation + SIGUSR1\n\
  list-windows         Prune dead PIDs and list active registered app windows\n\
  media                Send USB Consumer Page 0x0c / volume media key command\n\
  shutdown             Gracefully shut down onix-iosd\n"
    );
}

fn print_client_subcmd_help(subcmd: &str) -> bool {
    let text = match subcmd {
        "status" => "usage: onix-iosd client status\nQuery daemon status.\n",
        "frontmost" => {
            "usage: onix-iosd client frontmost [--device DEVICE]\n\
             Query live frontmost app bundle ID and App-Only Curtain state.\n"
        }
        "set-frontmost" => {
            "usage: onix-iosd client set-frontmost [BUNDLE_ID] [--bundle-id ID] [--app ID] [--device DEVICE]\n\
             Atomically update frontmost app bundle ID and .frontmost file.\n"
        }
        "acquire" => {
            "usage: onix-iosd client acquire [APP] [--app APP] [--isolated]\n\
             Acquire warm or CoW-isolated device.\n"
        }
        "release" => {
            "usage: onix-iosd client release [DEVICE] [--device DEVICE]\n\
             Release an acquired device slot.\n"
        }
        "sync-theme" => {
            "usage: onix-iosd client sync-theme [dark|light|auto] [--theme dark|light|auto] [--contrast normal|high|auto]\n\
             Sync iOS appearance + contrast + accent from desktop portal or explicit theme.\n"
        }
        "sync-shared-dir" => {
            "usage: onix-iosd client sync-shared-dir [--device DEVICE] [--shared-dir DIR] [--linux-dirs DIRS]\n\
             Ensure Linux shared folder and standard user dir symlinks exist inside device.\n"
        }
        "notify" => {
            "usage: onix-iosd client notify [APP] [TITLE] [BODY] [--app APP] [--title TITLE] [--body BODY] [--activation-token TOK]\n\
             Dispatch a native desktop notification.\n"
        }
        "biometric" => {
            "usage: onix-iosd client biometric [match|nomatch|enroll|unenroll] [--action ACTION] [--device DEVICE]\n\
             Trigger Face ID biometric action via simhid.sock.\n"
        }
        "location" => {
            "usage: onix-iosd client location [clear | LAT LON] [--lat LAT] [--lon LON] [--clear] [--device DEVICE]\n\
             Set or clear simulated GPS location via x86sim.\n"
        }
        "push" => {
            "usage: onix-iosd client push [APP] [TITLE] [BODY] [--app APP] [--title TITLE] [--body BODY] [--badge N] [--device DEVICE]\n\
             Deliver simulated APNs push notification via x86sim.\n"
        }
        "profiles" => {
            "usage: onix-iosd client profiles\n\
             List device-a64-profile-* and active pool devices with running status.\n"
        }
        "scan-outbox" => {
            "usage: onix-iosd client scan-outbox [--device DEVICE] [--shared-dir DIR] [--auto-open]\n\
             Scan shared folder & Downloads for newly exported files from iPadOS.\n"
        }
        "outbox-route" => {
            "usage: onix-iosd client outbox-route [PATH] [--path PATH]\n\
             Route an exported iPadOS Share Sheet file (.url/.webloc/.txt/file) to xdg-open.\n"
        }
        "mark-inbound" => {
            "usage: onix-iosd client mark-inbound [PATH] [--path PATH]\n\
             Record a file path as inbound from Linux so outbox watcher skips it.\n"
        }
        "register-window" => {
            "usage: onix-iosd client register-window [APP] [PID] [--app APP] [--app-id ID] [--pid PID] [--device DEVICE] [--title TITLE] [--activation-token TOK] [--frontmost-file PATH]\n\
             Register an active iOS app window PID for click-to-focus.\n"
        }
        "unregister-window" => {
            "usage: onix-iosd client unregister-window [APP] [--app APP] [--pid PID]\n\
             Unregister an iOS app window.\n"
        }
        "focus-window" => {
            "usage: onix-iosd client focus-window [APP] [--app APP] [--activation-token TOK]\n\
             Activate tracked live app window via xdg-activation token + SIGUSR1.\n"
        }
        "list-windows" => {
            "usage: onix-iosd client list-windows\n\
             Prune dead PIDs and list active registered app windows.\n"
        }
        "media" => {
            "usage: onix-iosd client media [play-pause|next|prev|volup|voldown|mute] [--action ACTION] [--device DEVICE]\n\
             Send USB Consumer Page 0x0c / volume media key command via simhid.sock.\n"
        }
        "shutdown" => "usage: onix-iosd client shutdown\nGracefully shut down onix-iosd.\n",
        _ => return false,
    };
    print!("{text}");
    true
}

fn parse_serve_args(args: &[String]) -> Result<Option<DaemonConfig>, String> {
    let mut socket_path = default_socket_path();
    let mut device = DEFAULT_DEVICE.to_string();
    let mut model = DEFAULT_MODEL.to_string();
    let mut preset = DEFAULT_PRESET.to_string();
    let mut shared_dir = default_shared_dir();
    let mut linux_dirs_raw = DEFAULT_LINUX_DIRS.join(",");
    let mut ring_idle_ms = default_ring_idle_ms();
    let mut pool_size: usize = 0;
    let mut theme_sync = true;
    let mut clipboard_sync = true;
    let mut notifications = true;
    let mut outbox_watch = true;
    let mut auto_open_outbox = false;
    let mut frontmost_poll = true;
    let mut x86sim_bin = default_x86sim_bin();
    let mut notify_bin = "notify-send".to_string();
    let mut gdbus_bin = env_or("ONIX_IOSD_GDBUS_BIN", "gdbus");
    let mut portal_cmd: Option<String> = None;
    let mut xdg_open_bin = env_or("ONIX_IOSD_XDG_OPEN_BIN", "xdg-open");
    let mut wl_paste_bin = env_or("ONIX_IOSD_WL_PASTE_BIN", "wl-paste");
    let mut wl_copy_bin = env_or("ONIX_IOSD_WL_COPY_BIN", "wl-copy");
    let mut theme_interval: f64 = 5.0;
    let mut clipboard_interval: f64 = 0.75;
    let mut notify_interval: f64 = 0.5;
    let mut outbox_interval: f64 = 1.0;
    let mut frontmost_interval: f64 = 0.75;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "-h" || arg == "--help" {
            print_serve_help();
            return Ok(None);
        }
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => socket_path = take_val(flag, inline, args, &mut i)?,
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            "--model" => model = take_val(flag, inline, args, &mut i)?,
            "--preset" => {
                let v = take_val(flag, inline, args, &mut i)?;
                validate_choice(flag, &v, VALID_PRESETS)?;
                preset = v;
            }
            "--shared-dir" => shared_dir = take_val(flag, inline, args, &mut i)?,
            "--linux-dirs" => linux_dirs_raw = take_val(flag, inline, args, &mut i)?,
            "--ring-idle-ms" => {
                let v = take_val(flag, inline, args, &mut i)?;
                let parsed: i64 = v
                    .parse()
                    .map_err(|_| format!("invalid --ring-idle-ms value: '{v}'"))?;
                ring_idle_ms = parsed.max(0) as u64;
            }
            "--pool-size" => {
                let v = take_val(flag, inline, args, &mut i)?;
                let parsed: i64 = v
                    .parse()
                    .map_err(|_| format!("invalid --pool-size value: '{v}'"))?;
                pool_size = parsed.max(0) as usize;
            }
            "--theme-sync" => theme_sync = true,
            "--no-theme-sync" => theme_sync = false,
            "--clipboard-sync" => clipboard_sync = true,
            "--no-clipboard-sync" => clipboard_sync = false,
            "--notifications" => notifications = true,
            "--no-notifications" => notifications = false,
            "--outbox-watch" => outbox_watch = true,
            "--no-outbox-watch" => outbox_watch = false,
            "--auto-open-outbox" => auto_open_outbox = true,
            "--no-auto-open-outbox" => auto_open_outbox = false,
            "--frontmost-poll" => frontmost_poll = true,
            "--no-frontmost-poll" => frontmost_poll = false,
            "--x86sim-bin" => x86sim_bin = take_val(flag, inline, args, &mut i)?,
            "--notify-bin" => notify_bin = take_val(flag, inline, args, &mut i)?,
            "--gdbus-bin" => gdbus_bin = take_val(flag, inline, args, &mut i)?,
            "--portal-cmd" => portal_cmd = Some(take_val(flag, inline, args, &mut i)?),
            "--xdg-open-bin" => xdg_open_bin = take_val(flag, inline, args, &mut i)?,
            "--wl-paste-bin" => wl_paste_bin = take_val(flag, inline, args, &mut i)?,
            "--wl-copy-bin" => wl_copy_bin = take_val(flag, inline, args, &mut i)?,
            "--theme-interval" => {
                let v = take_val(flag, inline, args, &mut i)?;
                theme_interval = v
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --theme-interval: '{v}'"))?
                    .max(0.2);
            }
            "--clipboard-interval" => {
                let v = take_val(flag, inline, args, &mut i)?;
                clipboard_interval = v
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --clipboard-interval: '{v}'"))?
                    .max(0.2);
            }
            "--notify-interval" => {
                let v = take_val(flag, inline, args, &mut i)?;
                notify_interval = v
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --notify-interval: '{v}'"))?
                    .max(0.1);
            }
            "--outbox-interval" => {
                let v = take_val(flag, inline, args, &mut i)?;
                outbox_interval = v
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --outbox-interval: '{v}'"))?
                    .max(0.1);
            }
            "--frontmost-interval" => {
                let v = take_val(flag, inline, args, &mut i)?;
                frontmost_interval = v
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --frontmost-interval: '{v}'"))?
                    .max(0.1);
            }
            other => return Err(format!("unrecognized argument: {other}")),
        }
        i += 1;
    }

    Ok(Some(DaemonConfig {
        socket_path: expand_tilde(&socket_path),
        dev_slug: normalize_dev_slug(&device),
        model,
        preset,
        shared_dir: expand_tilde(&shared_dir),
        linux_dirs: parse_linux_dirs_str(Some(&linux_dirs_raw)),
        ring_idle_ms,
        pool_size,
        theme_sync_enabled: theme_sync,
        clipboard_sync_enabled: clipboard_sync,
        notifications_enabled: notifications,
        outbox_watch_enabled: outbox_watch,
        auto_open_outbox,
        frontmost_poll_enabled: frontmost_poll,
        x86sim_bin,
        notify_bin,
        gdbus_bin,
        portal_cmd,
        xdg_open_bin,
        wl_paste_bin,
        wl_copy_bin,
        theme_interval,
        clipboard_interval,
        notify_interval,
        outbox_interval,
        frontmost_interval,
    }))
}

enum ClientParseOutcome {
    Help,
    Request { socket: String, req: Value },
    JsonError { code: u8, payload: Value },
}

fn parse_client_args(args: &[String]) -> Result<ClientParseOutcome, String> {
    let mut socket_path = default_socket_path();
    let mut i = 0;

    while i < args.len() {
        let arg = &args[i];
        if arg == "-h" || arg == "--help" {
            print_client_help();
            return Ok(ClientParseOutcome::Help);
        }
        let (flag, inline) = split_opt(arg);
        if flag == "--socket" {
            socket_path = take_val(flag, inline, args, &mut i)?;
            i += 1;
            continue;
        }
        break;
    }

    let Some(subcmd) = args.get(i).cloned() else {
        return Err("client requires a subcommand".to_string());
    };
    let rest = &args[i + 1..];

    if rest.iter().any(|a| a == "-h" || a == "--help") {
        if print_client_subcmd_help(&subcmd) {
            return Ok(ClientParseOutcome::Help);
        }
        return Err(format!("unknown client command: {subcmd}"));
    }

    let req = match subcmd.as_str() {
        "status" => {
            parse_no_args(rest, &mut socket_path)?;
            json!({"cmd": "status"})
        }
        "profiles" => {
            parse_no_args(rest, &mut socket_path)?;
            json!({"cmd": "profiles"})
        }
        "list-windows" => {
            parse_no_args(rest, &mut socket_path)?;
            json!({"cmd": "list-windows"})
        }
        "shutdown" => {
            parse_no_args(rest, &mut socket_path)?;
            json!({"cmd": "shutdown"})
        }
        "frontmost" => parse_client_frontmost(rest, &mut socket_path)?,
        "set-frontmost" => parse_client_set_frontmost(rest, &mut socket_path)?,
        "acquire" => parse_client_acquire(rest, &mut socket_path)?,
        "release" => parse_client_release(rest, &mut socket_path)?,
        "sync-theme" => parse_client_sync_theme(rest, &mut socket_path)?,
        "sync-shared-dir" => parse_client_sync_shared_dir(rest, &mut socket_path)?,
        "notify" => parse_client_notify(rest, &mut socket_path)?,
        "biometric" => parse_client_biometric(rest, &mut socket_path)?,
        "location" => match parse_client_location(rest, &mut socket_path)? {
            LocationParse::Ok(v) => v,
            LocationParse::JsonErr(payload) => {
                return Ok(ClientParseOutcome::JsonError { code: 2, payload });
            }
        },
        "push" => parse_client_push(rest, &mut socket_path)?,
        "scan-outbox" => parse_client_scan_outbox(rest, &mut socket_path)?,
        "outbox-route" => parse_client_path_cmd("outbox-route", rest, &mut socket_path)?,
        "mark-inbound" => parse_client_path_cmd("mark-inbound", rest, &mut socket_path)?,
        "register-window" => match parse_client_register_window(rest, &mut socket_path)? {
            RegisterParse::Ok(v) => v,
            RegisterParse::JsonErr(payload) => {
                return Ok(ClientParseOutcome::JsonError { code: 2, payload });
            }
        },
        "unregister-window" => parse_client_unregister_window(rest, &mut socket_path)?,
        "focus-window" => parse_client_focus_window(rest, &mut socket_path)?,
        "media" => parse_client_media(rest, &mut socket_path)?,
        other => return Err(format!("unknown client command: {other}")),
    };

    Ok(ClientParseOutcome::Request {
        socket: socket_path,
        req,
    })
}

fn parse_no_args(args: &[String], socket_path: &mut String) -> Result<(), String> {
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(&args[i]);
        if flag == "--socket" {
            *socket_path = take_val(flag, inline, args, &mut i)?;
        } else {
            return Err(format!("unrecognized argument: {}", args[i]));
        }
        i += 1;
    }
    Ok(())
}

fn parse_client_frontmost(args: &[String], socket_path: &mut String) -> Result<Value, String> {
    let mut device = String::new();
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(&args[i]);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            other => return Err(format!("unrecognized argument: {other}")),
        }
        i += 1;
    }
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("frontmost"));
    if !device.is_empty() {
        req.insert("device".to_string(), json!(device));
    }
    Ok(Value::Object(req))
}

fn parse_client_set_frontmost(args: &[String], socket_path: &mut String) -> Result<Value, String> {
    let mut bundle_pos: Option<String> = None;
    let mut bundle_id: Option<String> = None;
    let mut app: Option<String> = None;
    let mut device = String::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--bundle-id" => bundle_id = Some(take_val(flag, inline, args, &mut i)?),
            "--app" => app = Some(take_val(flag, inline, args, &mut i)?),
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => {
                if bundle_pos.is_some() {
                    return Err(format!("unrecognized argument: {arg}"));
                }
                bundle_pos = Some(arg.clone());
            }
        }
        i += 1;
    }
    let bid = bundle_id.or(app).or(bundle_pos).unwrap_or_default();
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("set-frontmost"));
    req.insert("bundle_id".to_string(), json!(bid));
    if !device.is_empty() {
        req.insert("device".to_string(), json!(device));
    }
    Ok(Value::Object(req))
}

fn parse_client_acquire(args: &[String], socket_path: &mut String) -> Result<Value, String> {
    let mut app_pos = String::new();
    let mut app = String::new();
    let mut isolated = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--app" => app = take_val(flag, inline, args, &mut i)?,
            "--isolated" => isolated = true,
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => {
                if !app_pos.is_empty() {
                    return Err(format!("unrecognized argument: {arg}"));
                }
                app_pos = arg.clone();
            }
        }
        i += 1;
    }
    let eff_app = if !app.is_empty() { app } else { app_pos };
    Ok(json!({
        "cmd": "acquire",
        "app": eff_app,
        "isolated": isolated,
    }))
}

fn parse_client_release(args: &[String], socket_path: &mut String) -> Result<Value, String> {
    let mut device_pos = String::new();
    let mut device = String::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => {
                if !device_pos.is_empty() {
                    return Err(format!("unrecognized argument: {arg}"));
                }
                device_pos = arg.clone();
            }
        }
        i += 1;
    }
    let eff_dev = if !device.is_empty() {
        device
    } else {
        device_pos
    };
    Ok(json!({
        "cmd": "release",
        "device": eff_dev,
    }))
}

fn parse_client_sync_theme(args: &[String], socket_path: &mut String) -> Result<Value, String> {
    let mut theme_pos: Option<String> = None;
    let mut theme: Option<String> = None;
    let mut contrast: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--theme" => {
                let v = take_val(flag, inline, args, &mut i)?;
                validate_choice(flag, &v, VALID_THEMES)?;
                theme = Some(v);
            }
            "--contrast" => {
                let v = take_val(flag, inline, args, &mut i)?;
                validate_choice(flag, &v, VALID_CONTRASTS)?;
                contrast = Some(v);
            }
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => {
                if theme_pos.is_some() {
                    return Err(format!("unrecognized argument: {arg}"));
                }
                validate_choice("theme", arg, VALID_THEMES)?;
                theme_pos = Some(arg.clone());
            }
        }
        i += 1;
    }
    let eff_theme = theme.or(theme_pos).unwrap_or_else(|| "auto".to_string());
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("sync-theme"));
    req.insert("theme".to_string(), json!(eff_theme));
    if let Some(c) = contrast {
        req.insert("contrast".to_string(), json!(c));
    }
    Ok(Value::Object(req))
}

fn parse_client_sync_shared_dir(
    args: &[String],
    socket_path: &mut String,
) -> Result<Value, String> {
    let mut device = String::new();
    let mut shared_dir = String::new();
    let mut linux_dirs: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(&args[i]);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            "--shared-dir" => shared_dir = take_val(flag, inline, args, &mut i)?,
            "--linux-dirs" => linux_dirs = Some(take_val(flag, inline, args, &mut i)?),
            other => return Err(format!("unrecognized argument: {other}")),
        }
        i += 1;
    }
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("sync-shared-dir"));
    if !device.is_empty() {
        req.insert("device".to_string(), json!(device));
    }
    if !shared_dir.is_empty() {
        req.insert("shared_dir".to_string(), json!(shared_dir));
    }
    if let Some(ld) = linux_dirs {
        req.insert("linux_dirs".to_string(), json!(ld));
    }
    Ok(Value::Object(req))
}

fn parse_client_notify(args: &[String], socket_path: &mut String) -> Result<Value, String> {
    let mut pos: Vec<String> = Vec::new();
    let mut app = String::new();
    let mut title = String::new();
    let mut body = String::new();
    let mut activation_token = String::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--app" => app = take_val(flag, inline, args, &mut i)?,
            "--title" => title = take_val(flag, inline, args, &mut i)?,
            "--body" => body = take_val(flag, inline, args, &mut i)?,
            "--activation-token" => activation_token = take_val(flag, inline, args, &mut i)?,
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => pos.push(arg.clone()),
        }
        i += 1;
    }
    let eff_app = if !app.is_empty() {
        app
    } else if !pos.is_empty() {
        pos[0].clone()
    } else {
        "onix-ios".to_string()
    };
    let eff_title = if !title.is_empty() {
        title
    } else if pos.len() >= 2 {
        pos[1].clone()
    } else {
        String::new()
    };
    let eff_body = if !body.is_empty() {
        body
    } else if pos.len() >= 3 {
        pos[2].clone()
    } else {
        String::new()
    };
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("notify"));
    req.insert("app".to_string(), json!(eff_app));
    req.insert("title".to_string(), json!(eff_title));
    req.insert("body".to_string(), json!(eff_body));
    if !activation_token.is_empty() {
        req.insert("activation_token".to_string(), json!(activation_token));
    }
    Ok(Value::Object(req))
}

fn parse_client_biometric(args: &[String], socket_path: &mut String) -> Result<Value, String> {
    let mut action_pos: Option<String> = None;
    let mut action: Option<String> = None;
    let mut device = String::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--action" => {
                let v = take_val(flag, inline, args, &mut i)?;
                validate_choice(flag, &v, VALID_BIOMETRIC_ACTIONS)?;
                action = Some(v);
            }
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => {
                if action_pos.is_some() {
                    return Err(format!("unrecognized argument: {arg}"));
                }
                validate_choice("action", arg, VALID_BIOMETRIC_ACTIONS)?;
                action_pos = Some(arg.clone());
            }
        }
        i += 1;
    }
    let eff_action = action.or(action_pos).unwrap_or_else(|| "match".to_string());
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("biometric"));
    req.insert("action".to_string(), json!(eff_action));
    if !device.is_empty() {
        req.insert("device".to_string(), json!(device));
    }
    Ok(Value::Object(req))
}

enum LocationParse {
    Ok(Value),
    JsonErr(Value),
}

fn parse_client_location(
    args: &[String],
    socket_path: &mut String,
) -> Result<LocationParse, String> {
    let mut pos: Vec<String> = Vec::new();
    let mut lat: Option<f64> = None;
    let mut lon: Option<f64> = None;
    let mut clear = false;
    let mut device = String::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if looks_like_negative_number(arg) {
            pos.push(arg.clone());
            i += 1;
            continue;
        }
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--lat" => {
                let v = take_val(flag, inline, args, &mut i)?;
                lat = Some(
                    v.parse::<f64>()
                        .map_err(|_| format!("invalid --lat value: '{v}'"))?,
                );
            }
            "--lon" => {
                let v = take_val(flag, inline, args, &mut i)?;
                lon = Some(
                    v.parse::<f64>()
                        .map_err(|_| format!("invalid --lon value: '{v}'"))?,
                );
            }
            "--clear" => clear = true,
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => pos.push(arg.clone()),
        }
        i += 1;
    }

    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("location"));
    if !device.is_empty() {
        req.insert("device".to_string(), json!(device));
    }
    if clear || (pos.len() == 1 && pos[0].trim().eq_ignore_ascii_case("clear")) {
        req.insert("clear".to_string(), json!(true));
    } else {
        if lat.is_none() && !pos.is_empty() {
            match pos[0].parse::<f64>() {
                Ok(v) => lat = Some(v),
                Err(_) => {
                    return Ok(LocationParse::JsonErr(
                        json!({"ok": false, "error": format!("invalid latitude: '{}'", pos[0])}),
                    ));
                }
            }
        }
        if lon.is_none() && pos.len() >= 2 {
            match pos[1].parse::<f64>() {
                Ok(v) => lon = Some(v),
                Err(_) => {
                    return Ok(LocationParse::JsonErr(
                        json!({"ok": false, "error": format!("invalid longitude: '{}'", pos[1])}),
                    ));
                }
            }
        }
        if let Some(v) = lat {
            req.insert("lat".to_string(), json!(v));
        }
        if let Some(v) = lon {
            req.insert("lon".to_string(), json!(v));
        }
    }
    Ok(LocationParse::Ok(Value::Object(req)))
}

fn parse_client_push(args: &[String], socket_path: &mut String) -> Result<Value, String> {
    let mut pos: Vec<String> = Vec::new();
    let mut app = String::new();
    let mut title = String::new();
    let mut body = String::new();
    let mut badge: Option<i64> = None;
    let mut device = String::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--app" => app = take_val(flag, inline, args, &mut i)?,
            "--title" => title = take_val(flag, inline, args, &mut i)?,
            "--body" => body = take_val(flag, inline, args, &mut i)?,
            "--badge" => {
                let v = take_val(flag, inline, args, &mut i)?;
                badge = Some(
                    v.parse::<i64>()
                        .map_err(|_| format!("invalid --badge value: '{v}'"))?,
                );
            }
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => pos.push(arg.clone()),
        }
        i += 1;
    }
    let eff_app = if !app.is_empty() {
        app
    } else if !pos.is_empty() {
        pos[0].clone()
    } else {
        String::new()
    };
    let eff_title = if !title.is_empty() {
        title
    } else if pos.len() >= 2 {
        pos[1].clone()
    } else {
        String::new()
    };
    let eff_body = if !body.is_empty() {
        body
    } else if pos.len() >= 3 {
        pos[2].clone()
    } else {
        String::new()
    };
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("push"));
    req.insert("app".to_string(), json!(eff_app));
    req.insert("title".to_string(), json!(eff_title));
    req.insert("body".to_string(), json!(eff_body));
    if let Some(b) = badge {
        req.insert("badge".to_string(), json!(b));
    }
    if !device.is_empty() {
        req.insert("device".to_string(), json!(device));
    }
    Ok(Value::Object(req))
}

fn parse_client_scan_outbox(args: &[String], socket_path: &mut String) -> Result<Value, String> {
    let mut device = String::new();
    let mut shared_dir = String::new();
    let mut auto_open: Option<bool> = None;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_opt(&args[i]);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            "--shared-dir" => shared_dir = take_val(flag, inline, args, &mut i)?,
            "--auto-open" => auto_open = Some(true),
            other => return Err(format!("unrecognized argument: {other}")),
        }
        i += 1;
    }
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("scan-outbox"));
    if !device.is_empty() {
        req.insert("device".to_string(), json!(device));
    }
    if !shared_dir.is_empty() {
        req.insert("shared_dir".to_string(), json!(shared_dir));
    }
    if let Some(ao) = auto_open {
        req.insert("auto_open".to_string(), json!(ao));
    }
    Ok(Value::Object(req))
}

fn parse_client_path_cmd(
    cmd_name: &str,
    args: &[String],
    socket_path: &mut String,
) -> Result<Value, String> {
    let mut path_pos = String::new();
    let mut path_opt = String::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--path" => path_opt = take_val(flag, inline, args, &mut i)?,
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => {
                if !path_pos.is_empty() {
                    return Err(format!("unrecognized argument: {arg}"));
                }
                path_pos = arg.clone();
            }
        }
        i += 1;
    }
    let path_val = if !path_opt.is_empty() {
        path_opt
    } else {
        path_pos
    };
    Ok(json!({
        "cmd": cmd_name,
        "path": path_val,
    }))
}

enum RegisterParse {
    Ok(Value),
    JsonErr(Value),
}

fn parse_client_register_window(
    args: &[String],
    socket_path: &mut String,
) -> Result<RegisterParse, String> {
    let mut pos: Vec<String> = Vec::new();
    let mut app = String::new();
    let mut app_id = String::new();
    let mut pid: Option<i32> = None;
    let mut device = String::new();
    let mut title = String::new();
    let mut activation_token = String::new();
    let mut frontmost_file = String::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--app" => app = take_val(flag, inline, args, &mut i)?,
            "--app-id" => app_id = take_val(flag, inline, args, &mut i)?,
            "--pid" => {
                let v = take_val(flag, inline, args, &mut i)?;
                pid = Some(
                    v.parse::<i32>()
                        .map_err(|_| format!("invalid --pid value: '{v}'"))?,
                );
            }
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            "--title" => title = take_val(flag, inline, args, &mut i)?,
            "--activation-token" => activation_token = take_val(flag, inline, args, &mut i)?,
            "--frontmost-file" => frontmost_file = take_val(flag, inline, args, &mut i)?,
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => pos.push(arg.clone()),
        }
        i += 1;
    }
    let eff_app = if !app.is_empty() {
        app
    } else if !pos.is_empty() {
        pos[0].clone()
    } else {
        String::new()
    };
    if pid.is_none() && pos.len() >= 2 {
        match pos[1].parse::<i32>() {
            Ok(p) => pid = Some(p),
            Err(_) => {
                return Ok(RegisterParse::JsonErr(
                    json!({"ok": false, "error": format!("invalid pid: '{}'", pos[1])}),
                ));
            }
        }
    }
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("register-window"));
    req.insert("app".to_string(), json!(eff_app));
    if let Some(p) = pid {
        req.insert("pid".to_string(), json!(p));
    }
    if !app_id.is_empty() {
        req.insert("app_id".to_string(), json!(app_id));
    }
    if !device.is_empty() {
        req.insert("device".to_string(), json!(device));
    }
    if !title.is_empty() {
        req.insert("title".to_string(), json!(title));
    }
    if !activation_token.is_empty() {
        req.insert("activation_token".to_string(), json!(activation_token));
    }
    if !frontmost_file.is_empty() {
        req.insert("frontmost_file".to_string(), json!(frontmost_file));
    }
    Ok(RegisterParse::Ok(Value::Object(req)))
}

fn parse_client_unregister_window(
    args: &[String],
    socket_path: &mut String,
) -> Result<Value, String> {
    let mut app_pos = String::new();
    let mut app = String::new();
    let mut pid: Option<i32> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--app" => app = take_val(flag, inline, args, &mut i)?,
            "--pid" => {
                let v = take_val(flag, inline, args, &mut i)?;
                pid = Some(
                    v.parse::<i32>()
                        .map_err(|_| format!("invalid --pid value: '{v}'"))?,
                );
            }
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => {
                if !app_pos.is_empty() {
                    return Err(format!("unrecognized argument: {arg}"));
                }
                app_pos = arg.clone();
            }
        }
        i += 1;
    }
    let eff_app = if !app.is_empty() { app } else { app_pos };
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("unregister-window"));
    if !eff_app.is_empty() {
        req.insert("app".to_string(), json!(eff_app));
    }
    if let Some(p) = pid {
        req.insert("pid".to_string(), json!(p));
    }
    Ok(Value::Object(req))
}

fn parse_client_focus_window(args: &[String], socket_path: &mut String) -> Result<Value, String> {
    let mut app_pos = String::new();
    let mut app = String::new();
    let mut activation_token = String::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--app" => app = take_val(flag, inline, args, &mut i)?,
            "--activation-token" => activation_token = take_val(flag, inline, args, &mut i)?,
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => {
                if !app_pos.is_empty() {
                    return Err(format!("unrecognized argument: {arg}"));
                }
                app_pos = arg.clone();
            }
        }
        i += 1;
    }
    let eff_app = if !app.is_empty() { app } else { app_pos };
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("focus-window"));
    req.insert("app".to_string(), json!(eff_app));
    if !activation_token.is_empty() {
        req.insert("activation_token".to_string(), json!(activation_token));
    }
    Ok(Value::Object(req))
}

fn parse_client_media(args: &[String], socket_path: &mut String) -> Result<Value, String> {
    let mut action_pos = String::new();
    let mut action = String::new();
    let mut device = String::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = split_opt(arg);
        match flag {
            "--socket" => *socket_path = take_val(flag, inline, args, &mut i)?,
            "--action" => {
                let v = take_val(flag, inline, args, &mut i)?;
                validate_choice(flag, &v, MEDIA_HID_ACTIONS)?;
                action = v;
            }
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            other if other.starts_with('-') => return Err(format!("unrecognized argument: {other}")),
            _ => {
                if !action_pos.is_empty() {
                    return Err(format!("unrecognized argument: {arg}"));
                }
                validate_choice("action", arg, MEDIA_HID_ACTIONS)?;
                action_pos = arg.clone();
            }
        }
        i += 1;
    }
    let eff_action = if !action.is_empty() {
        action
    } else {
        action_pos
    };
    let mut req = Map::new();
    req.insert("cmd".to_string(), json!("media"));
    req.insert("action".to_string(), json!(eff_action));
    if !device.is_empty() {
        req.insert("device".to_string(), json!(device));
    }
    Ok(Value::Object(req))
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("onix-iosd: error: expected subcommand (serve|client)");
        return ExitCode::from(2);
    }
    match args[0].as_str() {
        "-h" | "--help" => {
            print_top_help();
            ExitCode::SUCCESS
        }
        "serve" => match parse_serve_args(&args[1..]) {
            Ok(None) => ExitCode::SUCCESS,
            Ok(Some(cfg)) => {
                let daemon = OnixIosDaemon::new(cfg);
                let rc = daemon.serve();
                ExitCode::from(u8::try_from(rc.clamp(0, 255)).unwrap_or(1))
            }
            Err(err) => {
                eprintln!("onix-iosd serve: error: {err}");
                ExitCode::from(2)
            }
        },
        "client" => match parse_client_args(&args[1..]) {
            Ok(ClientParseOutcome::Help) => ExitCode::SUCCESS,
            Ok(ClientParseOutcome::JsonError { code, payload }) => {
                println!("{payload}");
                ExitCode::from(code)
            }
            Ok(ClientParseOutcome::Request { socket, req }) => {
                match send_socket_request(&socket, &req, Duration::from_secs(30)) {
                    Ok(resp) => {
                        println!("{resp}");
                        if resp.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                            ExitCode::SUCCESS
                        } else {
                            ExitCode::from(1)
                        }
                    }
                    Err(exc) => {
                        println!("{}", json!({"ok": false, "error": exc, "socket": socket}));
                        ExitCode::from(1)
                    }
                }
            }
            Err(err) => {
                eprintln!("onix-iosd client: error: {err}");
                ExitCode::from(2)
            }
        },
        other => {
            eprintln!("onix-iosd: error: invalid subcommand '{other}' (expected serve|client)");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_string()).collect()
    }

    #[test]
    fn test_cli_parse_location_negative_coords() {
        let out = parse_client_args(&s(&[
            "--socket",
            "/tmp/test.sock",
            "location",
            "37.7749",
            "-122.4194",
            "--device",
            "profile-work",
        ]))
        .expect("parse location");
        let ClientParseOutcome::Request { socket, req } = out else {
            panic!("expected request");
        };
        assert_eq!(socket, "/tmp/test.sock");
        assert_eq!(req["cmd"], json!("location"));
        assert_eq!(req["lat"], json!(37.7749));
        assert_eq!(req["lon"], json!(-122.4194));
        assert_eq!(req["device"], json!("profile-work"));
    }

    #[test]
    fn test_cli_parse_serve_toggles_and_inline_opts() {
        let cfg = parse_serve_args(&s(&[
            "--device=device-a64-custom",
            "--preset=minimal",
            "--ring-idle-ms=250",
            "--pool-size",
            "2",
            "--auto-open-outbox",
            "--no-clipboard-sync",
            "--no-theme-sync",
        ]))
        .expect("parse serve")
        .expect("config");
        assert_eq!(cfg.dev_slug, "custom");
        assert_eq!(cfg.preset, "minimal");
        assert_eq!(cfg.ring_idle_ms, 250);
        assert_eq!(cfg.pool_size, 2);
        assert!(cfg.auto_open_outbox);
        assert!(!cfg.clipboard_sync_enabled);
        assert!(!cfg.theme_sync_enabled);
    }

    #[test]
    fn test_cli_parse_invalid_choices_rejected() {
        assert!(parse_serve_args(&s(&["--preset", "bogus"])).is_err());
        assert!(parse_client_args(&s(&["biometric", "bogus"])).is_err());
        assert!(parse_client_args(&s(&["media", "eject"])).is_err());
        assert!(parse_client_args(&s(&["sync-theme", "neon"])).is_err());
    }
}
