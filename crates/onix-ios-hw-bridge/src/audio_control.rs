// SPDX-License-Identifier: Apache-2.0

//! WirePlumber `wpctl` volume, mute, and status control helper (`audio-control`).

use std::process::{Command, Stdio};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::util::which;
use crate::{AUDIO_CONTROL_SCHEMA, VERSION};

fn round_digits(val: f64, digits: i32) -> f64 {
    let scale = 10f64.powi(digits);
    (val * scale).round() / scale
}

#[must_use]
pub fn parse_wpctl_volume_output(raw: &str) -> Value {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"Volume:\s*([0-9]+(?:\.[0-9]+)?)").expect("valid regex"));
    let text = raw.trim();
    let Some(caps) = re.captures(text) else {
        return json!({ "parsed": false, "raw": text });
    };
    let Ok(vol_linear) = caps[1].parse::<f64>() else {
        return json!({ "parsed": false, "raw": text });
    };
    let muted = text.to_ascii_uppercase().contains("[MUTED]");
    json!({
        "parsed": true,
        "volume_linear": round_digits(vol_linear, 4),
        "volume_pct": (vol_linear * 100.0).round() as i64,
        "muted": muted,
        "raw": text,
    })
}

#[must_use]
pub fn query_wpctl_target(target: &str) -> Value {
    let Some(wpctl) = which("wpctl") else {
        return json!({
            "available": false,
            "target": target,
            "wpctl": Value::Null,
            "reason": "wpctl not found on PATH",
        });
    };
    let output = match Command::new(&wpctl)
        .args(["get-volume", target])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            return json!({
                "available": false,
                "target": target,
                "wpctl": wpctl,
                "reason": e.to_string(),
            });
        }
    };

    let stdout_s = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr_s = String::from_utf8_lossy(&output.stderr).into_owned();
    let code = output.status.code().unwrap_or(-1);
    if !output.status.success() {
        let reason = if !stderr_s.trim().is_empty() {
            stderr_s.trim().to_string()
        } else if !stdout_s.trim().is_empty() {
            stdout_s.trim().to_string()
        } else {
            "wpctl get-volume failed".to_string()
        };
        return json!({
            "available": false,
            "target": target,
            "wpctl": wpctl,
            "returncode": code,
            "reason": reason,
        });
    }

    let mut parsed = parse_wpctl_volume_output(&stdout_s);
    if let Some(map) = parsed.as_object_mut() {
        let avail = map.get("parsed").and_then(Value::as_bool).unwrap_or(false);
        map.insert("available".to_string(), Value::Bool(avail));
        map.insert("target".to_string(), Value::String(target.to_string()));
        map.insert("wpctl".to_string(), Value::String(wpctl));
    }
    parsed
}

pub struct AudioControlArgs {
    pub target: String,
    pub volume: Option<i32>,
    pub mute: bool,
    pub unmute: bool,
    pub toggle_mute: bool,
    pub status: bool,
    pub dry_run: bool,
    pub emit_json: bool,
}

pub fn cmd_audio_control(args: &AudioControlArgs) -> i32 {
    if args.mute && args.unmute {
        let doc = json!({
            "ok": false,
            "schema": AUDIO_CONTROL_SCHEMA,
            "error": "cannot specify both --mute and --unmute",
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("serializable JSON")
        );
        return 2;
    }

    if let Some(vol) = args.volume
        && !(0..=150).contains(&vol)
    {
        let doc = json!({
            "ok": false,
            "schema": AUDIO_CONTROL_SCHEMA,
            "error": format!("--volume must be between 0 and 150 (got {vol})"),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("serializable JSON")
        );
        return 2;
    }

    let wpctl_bin = which("wpctl");
    let wpctl_exe = wpctl_bin.clone().unwrap_or_else(|| "wpctl".to_string());
    let target = &args.target;

    let mut commands: Vec<Vec<String>> = Vec::new();
    let mut actions: Vec<String> = Vec::new();
    if let Some(vol) = args.volume {
        let linear = f64::from(vol) / 100.0;
        commands.push(vec![
            wpctl_exe.clone(),
            "set-volume".to_string(),
            target.clone(),
            format!("{linear:.2}"),
            "-l".to_string(),
            "1.5".to_string(),
        ]);
        actions.push(format!("set-volume:{vol}%"));
    }
    if args.mute {
        commands.push(vec![
            wpctl_exe.clone(),
            "set-mute".to_string(),
            target.clone(),
            "1".to_string(),
        ]);
        actions.push("mute".to_string());
    } else if args.unmute {
        commands.push(vec![
            wpctl_exe.clone(),
            "set-mute".to_string(),
            target.clone(),
            "0".to_string(),
        ]);
        actions.push("unmute".to_string());
    } else if args.toggle_mute {
        commands.push(vec![
            wpctl_exe.clone(),
            "set-mute".to_string(),
            target.clone(),
            "toggle".to_string(),
        ]);
        actions.push("toggle-mute".to_string());
    }

    let want_status = args.status || commands.is_empty();
    if want_status {
        commands.push(vec![wpctl_exe, "get-volume".to_string(), target.clone()]);
        actions.push("status".to_string());
    }

    if args.dry_run {
        let doc = json!({
            "ok": true,
            "schema": AUDIO_CONTROL_SCHEMA,
            "version": VERSION,
            "dry_run": true,
            "target": target,
            "wpctl_available": wpctl_bin.is_some(),
            "actions": actions,
            "commands": commands,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("serializable JSON")
        );
        return 0;
    }

    if wpctl_bin.is_none() {
        let doc = json!({
            "ok": false,
            "schema": AUDIO_CONTROL_SCHEMA,
            "version": VERSION,
            "target": target,
            "wpctl_available": false,
            "error": "wpctl binary not found on PATH",
            "planned_commands": commands,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("serializable JSON")
        );
        return 1;
    }

    let mut executed: Vec<Value> = Vec::new();
    let mut status_info: Option<Value> = None;

    for cmd in &commands {
        let output = match Command::new(&cmd[0])
            .args(&cmd[1..])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
        {
            Ok(o) => o,
            Err(e) => {
                let doc = json!({
                    "ok": false,
                    "schema": AUDIO_CONTROL_SCHEMA,
                    "version": VERSION,
                    "target": target,
                    "actions": actions,
                    "executed": executed,
                    "error": e.to_string(),
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&doc).expect("serializable JSON")
                );
                return 1;
            }
        };

        let rc = output.status.code().unwrap_or(-1);
        let stdout_s = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr_s = String::from_utf8_lossy(&output.stderr).trim().to_string();
        executed.push(json!({
            "cmd": cmd,
            "returncode": rc,
            "stdout": stdout_s,
            "stderr": stderr_s,
        }));

        if !output.status.success() {
            let err_msg = if !stderr_s.is_empty() {
                stderr_s
            } else {
                format!("wpctl exited with code {rc}")
            };
            let doc = json!({
                "ok": false,
                "schema": AUDIO_CONTROL_SCHEMA,
                "version": VERSION,
                "target": target,
                "actions": actions,
                "executed": executed,
                "error": err_msg,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&doc).expect("serializable JSON")
            );
            return 1;
        }
        if cmd.len() >= 2 && cmd[1] == "get-volume" {
            status_info = Some(parse_wpctl_volume_output(&stdout_s));
        }
    }

    let mut out_map = Map::new();
    out_map.insert("ok".to_string(), Value::Bool(true));
    out_map.insert(
        "schema".to_string(),
        Value::String(AUDIO_CONTROL_SCHEMA.to_string()),
    );
    out_map.insert("version".to_string(), Value::String(VERSION.to_string()));
    out_map.insert("target".to_string(), Value::String(target.clone()));
    out_map.insert("actions".to_string(), json!(actions));
    out_map.insert("executed".to_string(), Value::Array(executed));
    if let Some(si) = status_info {
        out_map.insert("status".to_string(), si);
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&Value::Object(out_map)).expect("serializable JSON")
    );
    0
}
