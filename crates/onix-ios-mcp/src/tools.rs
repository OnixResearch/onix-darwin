// SPDX-License-Identifier: Apache-2.0

//! Device, media, snapshot, display, hinge, and Display Out MCP tool implementations
//! (`ios_launch_app`, `ios_screenshot`, `ios_snapshot`, `ios_resize_display`,
//! `ios_status`, `ios_set_hinge`, `ios_display_out`).

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde_json::{Map, Value, json};

use crate::engine::{
    OnixIosMcpEngine, arg_bool, arg_f64, arg_i64, arg_str, non_empty_env, now_unix_secs_f64,
};
use crate::hid::{
    expand_tilde, fmt_coord, is_unix_socket, parse_display_size, probe_unix_socket,
    resolve_runtime_dir, run_command_with_timeout, which,
};
use crate::schema::{MCP_PROTOCOL_VERSION, SERVER_NAME, VERSION};
use crate::sfbr_png::{capture_sfbr_ring_as_png, parse_png_dimensions};

fn plist_to_json(val: &plist::Value) -> Value {
    match val {
        plist::Value::Array(items) => Value::Array(items.iter().map(plist_to_json).collect()),
        plist::Value::Dictionary(dict) => {
            let mut m = Map::new();
            for (k, v) in dict {
                m.insert(k.clone(), plist_to_json(v));
            }
            Value::Object(m)
        }
        plist::Value::Boolean(b) => Value::Bool(*b),
        plist::Value::Data(bytes) => Value::String(BASE64_STANDARD.encode(bytes)),
        plist::Value::Date(d) => Value::String(d.to_xml_format()),
        plist::Value::Real(f) => json!(*f),
        plist::Value::Integer(i) => {
            if let Some(s) = i.as_signed() {
                json!(s)
            } else if let Some(u) = i.as_unsigned() {
                json!(u)
            } else {
                Value::Null
            }
        }
        plist::Value::String(s) => Value::String(s.clone()),
        plist::Value::Uid(u) => json!(u.get()),
        _ => Value::Null,
    }
}

fn plist_screen_id(entry: &plist::Value) -> Option<i64> {
    entry
        .as_dictionary()?
        .get("screenID")
        .and_then(plist::Value::as_signed_integer)
}

impl OnixIosMcpEngine {
    pub fn tool_launch_app(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let app = arg_str(args, "app").unwrap_or("").trim();
        if app.is_empty() {
            return Err("Missing required parameter 'app' (bundle ID or human name)".to_string());
        }

        let dev = self.device_slug(arg_str(args, "device"));
        let dry_run = arg_bool(args, "dry_run", false);
        let wayland_native = arg_bool(args, "wayland_native", false);

        let onix_ios = self.resolve_tool("ONIX_IOS_BIN", "onix-ios");
        let cmd: Vec<String> = if let Some(ref bin) = onix_ios {
            let mut c = vec![
                bin.clone(),
                "open".to_string(),
                app.to_string(),
                "--device".to_string(),
                dev.clone(),
            ];
            if wayland_native {
                c.push("--wayland-native".to_string());
            }
            if dry_run {
                c.push("--dry-run".to_string());
            }
            c
        } else if let Some(x86sim) = which("x86sim") {
            vec![
                x86sim,
                "x86sim".to_string(),
                "--phone".to_string(),
                dev.clone(),
                "launch".to_string(),
                app.to_string(),
            ]
        } else if dry_run {
            let mut c = vec![
                "onix-ios".to_string(),
                "open".to_string(),
                app.to_string(),
                "--device".to_string(),
                dev.clone(),
            ];
            if wayland_native {
                c.push("--wayland-native".to_string());
            }
            c.push("--dry-run".to_string());
            c
        } else {
            return Err("Neither onix-ios nor x86sim is available on PATH".to_string());
        };

        if dry_run && onix_ios.is_none() {
            return Ok(json!({
                "ok": true,
                "app": app,
                "device": dev,
                "command": cmd,
                "dry_run": true,
            }));
        }

        let proc = run_command_with_timeout(&cmd[0], &cmd[1..], &[], Duration::from_secs(30))?;
        let parsed_out: Value = if proc.stdout.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&proc.stdout)
                .unwrap_or_else(|_| Value::String(proc.stdout.trim().to_string()))
        };
        if proc.exit_code != 0 {
            let detail = if !proc.stderr.trim().is_empty() {
                proc.stderr.trim()
            } else {
                proc.stdout.trim()
            };
            return Err(format!(
                "Launch command failed (rc={}): {detail}",
                proc.exit_code
            ));
        }

        Ok(json!({
            "ok": true,
            "app": app,
            "device": dev,
            "command": cmd,
            "output": parsed_out,
            "dry_run": dry_run,
        }))
    }

    pub fn tool_screenshot(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let dev = self.device_slug(arg_str(args, "device"));
        let include_base64 = arg_bool(args, "include_base64", false);
        let trim_chrome = arg_bool(args, "trim_chrome", false);
        let dry_run = arg_bool(args, "dry_run", false);

        let output_path = match arg_str(args, "output_path").filter(|s| !s.is_empty()) {
            Some(p) => expand_tilde(p),
            None => {
                let out_dir = PathBuf::from(resolve_runtime_dir()).join("onix-ios-mcp");
                fs::create_dir_all(&out_dir).map_err(|e| {
                    format!(
                        "Failed to create screenshot directory {}: {e}",
                        out_dir.display()
                    )
                })?;
                let ms = (now_unix_secs_f64() * 1000.0) as u64;
                out_dir
                    .join(format!("screenshot-{dev}-{ms}.png"))
                    .to_string_lossy()
                    .into_owned()
            }
        };

        let onix_ios = self.resolve_tool("ONIX_IOS_BIN", "onix-ios");
        let cmd: Vec<String> = if let Some(ref bin) = onix_ios {
            let mut c = vec![
                bin.clone(),
                "screenshot".to_string(),
                "--device".to_string(),
                dev.clone(),
                "--output".to_string(),
                output_path.clone(),
            ];
            if trim_chrome {
                c.push("--trim-chrome".to_string());
            }
            if dry_run {
                c.push("--dry-run".to_string());
            }
            c
        } else if dry_run {
            let c = vec![
                "onix-ios".to_string(),
                "screenshot".to_string(),
                "--device".to_string(),
                dev.clone(),
                "--output".to_string(),
                output_path.clone(),
                "--dry-run".to_string(),
            ];
            return Ok(json!({
                "ok": true,
                "device": dev,
                "path": output_path,
                "width": Value::Null,
                "height": Value::Null,
                "command": c,
                "dry_run": true,
            }));
        } else if let Some(x86sim) = which("x86sim") {
            vec![
                x86sim,
                "x86sim".to_string(),
                "--phone".to_string(),
                dev.clone(),
                "screenshot".to_string(),
                output_path.clone(),
            ]
        } else {
            let ring_path = PathBuf::from(resolve_runtime_dir())
                .join(format!("x86sim-a64-{dev}-simfb.ring"));
            if ring_path.is_file() {
                let (w, h, size_bytes) =
                    capture_sfbr_ring_as_png(&ring_path, Path::new(&output_path), trim_chrome)?;
                let mut res = Map::new();
                res.insert("ok".to_string(), Value::Bool(true));
                res.insert("device".to_string(), Value::String(dev));
                res.insert("path".to_string(), Value::String(output_path.clone()));
                res.insert("width".to_string(), json!(w));
                res.insert("height".to_string(), json!(h));
                res.insert("size_bytes".to_string(), json!(size_bytes));
                res.insert(
                    "command".to_string(),
                    json!(["sfbr-direct", ring_path.to_string_lossy()]),
                );
                res.insert("dry_run".to_string(), Value::Bool(false));
                if include_base64 && let Ok(bytes) = fs::read(&output_path) {
                    res.insert(
                        "base64".to_string(),
                        Value::String(BASE64_STANDARD.encode(&bytes)),
                    );
                    res.insert(
                        "mime_type".to_string(),
                        Value::String("image/png".to_string()),
                    );
                }
                return Ok(Value::Object(res));
            }
            return Err(
                "Neither onix-ios nor x86sim is available for screenshot capture".to_string(),
            );
        };

        let proc = run_command_with_timeout(&cmd[0], &cmd[1..], &[], Duration::from_secs(30))?;
        if proc.exit_code != 0 {
            let detail = if !proc.stderr.trim().is_empty() {
                proc.stderr.trim()
            } else {
                proc.stdout.trim()
            };
            return Err(format!(
                "Screenshot command failed (rc={}): {detail}",
                proc.exit_code
            ));
        }

        let mut width: Option<u32> = None;
        let mut height: Option<u32> = None;
        let mut size_bytes: Option<u64> = None;
        let mut b64_data: Option<String> = None;

        let out_p = Path::new(&output_path);
        if !dry_run && out_p.is_file() {
            if let Some((w, h)) = parse_png_dimensions(out_p) {
                width = Some(w);
                height = Some(h);
            }
            if let Ok(meta) = fs::metadata(out_p) {
                size_bytes = Some(meta.len());
            }
            if include_base64 && let Ok(bytes) = fs::read(out_p) {
                b64_data = Some(BASE64_STANDARD.encode(&bytes));
            }
        }

        let mut res = Map::new();
        res.insert("ok".to_string(), Value::Bool(true));
        res.insert("device".to_string(), Value::String(dev));
        res.insert("path".to_string(), Value::String(output_path));
        res.insert("width".to_string(), json!(width));
        res.insert("height".to_string(), json!(height));
        res.insert("size_bytes".to_string(), json!(size_bytes));
        res.insert("command".to_string(), json!(cmd));
        res.insert("dry_run".to_string(), Value::Bool(dry_run));
        if include_base64 && let Some(b64) = b64_data {
            res.insert("base64".to_string(), Value::String(b64));
            res.insert(
                "mime_type".to_string(),
                Value::String("image/png".to_string()),
            );
        }
        Ok(Value::Object(res))
    }

    pub fn tool_snapshot(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let action = arg_str(args, "action")
            .unwrap_or("list")
            .trim()
            .to_lowercase();
        if !matches!(
            action.as_str(),
            "save" | "restore" | "list" | "diff" | "delete"
        ) {
            return Err(format!(
                "Invalid snapshot action '{action}' (expected save, restore, list, diff, or delete)"
            ));
        }

        let dev = self.device_slug(arg_str(args, "device"));
        let name = arg_str(args, "name").filter(|s| !s.is_empty());
        let snap_b = arg_str(args, "snap_b").filter(|s| !s.is_empty());
        let app = arg_str(args, "app").filter(|s| !s.is_empty());
        let note = arg_str(args, "note").filter(|s| !s.is_empty());
        let force = arg_bool(args, "force", false);
        let dry_run = arg_bool(args, "dry_run", false);

        let snap_bin = self.resolve_tool("ONIX_IOS_SNAPSHOT_BIN", "onix-ios-snapshot");
        let bin_argv = snap_bin
            .clone()
            .unwrap_or_else(|| "onix-ios-snapshot".to_string());
        let mut cmd = vec![
            bin_argv,
            action.clone(),
            "--data-root".to_string(),
            self.data_root.clone(),
            "--json".to_string(),
        ];

        match action.as_str() {
            "save" => {
                let Some(n) = name else {
                    return Err("snapshot action 'save' requires 'name'".to_string());
                };
                cmd.push(n.to_string());
                cmd.push("--device".to_string());
                cmd.push(dev.clone());
                if let Some(a) = app {
                    cmd.push("--app".to_string());
                    cmd.push(a.to_string());
                }
                if let Some(nt) = note {
                    cmd.push("--note".to_string());
                    cmd.push(nt.to_string());
                }
                if force {
                    cmd.push("--force".to_string());
                }
            }
            "restore" => {
                let Some(n) = name else {
                    return Err("snapshot action 'restore' requires 'name'".to_string());
                };
                cmd.push(n.to_string());
                cmd.push("--device".to_string());
                cmd.push(dev.clone());
                if let Some(a) = app {
                    cmd.push("--app".to_string());
                    cmd.push(a.to_string());
                }
            }
            "list" => {
                if arg_str(args, "device").is_some_and(|s| !s.is_empty()) {
                    cmd.push("--device".to_string());
                    cmd.push(dev.clone());
                }
                if let Some(a) = app {
                    cmd.push("--app".to_string());
                    cmd.push(a.to_string());
                }
            }
            "diff" => {
                let (Some(n), Some(b)) = (name, snap_b) else {
                    return Err("snapshot action 'diff' requires 'name' and 'snap_b'".to_string());
                };
                cmd.push(n.to_string());
                cmd.push(b.to_string());
            }
            "delete" => {
                let Some(n) = name else {
                    return Err("snapshot action 'delete' requires 'name'".to_string());
                };
                cmd.push(n.to_string());
            }
            _ => {}
        }

        if dry_run {
            return Ok(json!({
                "ok": true,
                "action": action,
                "device": dev,
                "command": cmd,
                "dry_run": true,
            }));
        }

        if snap_bin.is_none() {
            return Err(
                "onix-ios-snapshot is not available on PATH or ONIX_IOS_SNAPSHOT_BIN".to_string(),
            );
        }

        let proc = run_command_with_timeout(&cmd[0], &cmd[1..], &[], Duration::from_secs(60))?;
        if proc.exit_code != 0 {
            let detail = if !proc.stderr.trim().is_empty() {
                proc.stderr.trim()
            } else {
                proc.stdout.trim()
            };
            return Err(format!(
                "onix-ios-snapshot {action} failed (rc={}): {detail}",
                proc.exit_code
            ));
        }

        let trimmed = proc.stdout.trim();
        let parsed: Value = if trimmed.is_empty() {
            Value::String(String::new())
        } else {
            serde_json::from_str(trimmed).unwrap_or_else(|_| Value::String(trimmed.to_string()))
        };

        Ok(json!({
            "ok": true,
            "action": action,
            "device": dev,
            "command": cmd,
            "result": parsed,
            "dry_run": false,
        }))
    }

    pub fn tool_resize_display(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let Some(width) = arg_i64(args, "width")? else {
            return Err("ios_resize_display requires integer 'width' and 'height'".to_string());
        };
        let Some(height) = arg_i64(args, "height")? else {
            return Err("ios_resize_display requires integer 'width' and 'height'".to_string());
        };
        if width <= 0 || height <= 0 {
            return Err("width and height must be positive integers".to_string());
        }

        let display_id = arg_i64(args, "display_id")?.unwrap_or(0);
        let scale = arg_f64(args, "scale")?;
        let dry_run = arg_bool(args, "dry_run", false);
        let ctrl_sock = self.resolve_display_ctl_sock(arg_str(args, "ctrl_sock"));

        let disp_bin = self.resolve_tool("ONIX_IOS_DISPLAY_CTL_BIN", "onix-ios-display-ctl");
        let mut cmd = vec![
            disp_bin
                .clone()
                .unwrap_or_else(|| "onix-ios-display-ctl".to_string()),
            "client".to_string(),
            "--ctrl-sock".to_string(),
            ctrl_sock.clone(),
            "resize".to_string(),
            "--display-id".to_string(),
            display_id.to_string(),
            "--width".to_string(),
            width.to_string(),
            "--height".to_string(),
            height.to_string(),
        ];
        if let Some(sc) = scale {
            cmd.push("--scale".to_string());
            cmd.push(format!("{sc}"));
        }

        if dry_run {
            return Ok(json!({
                "ok": true,
                "display_id": display_id,
                "width": width,
                "height": height,
                "scale": scale,
                "ctrl_sock": ctrl_sock,
                "command": cmd,
                "dry_run": true,
            }));
        }

        if disp_bin.is_some() {
            let proc = run_command_with_timeout(&cmd[0], &cmd[1..], &[], Duration::from_secs(15))?;
            if proc.exit_code != 0 {
                let detail = if !proc.stderr.trim().is_empty() {
                    proc.stderr.trim()
                } else {
                    proc.stdout.trim()
                };
                return Err(format!(
                    "onix-ios-display-ctl resize failed (rc={}): {detail}",
                    proc.exit_code
                ));
            }
            let trimmed = proc.stdout.trim();
            let parsed: Value = if trimmed.is_empty() {
                Value::String(String::new())
            } else {
                serde_json::from_str(trimmed)
                    .unwrap_or_else(|_| Value::String(trimmed.to_string()))
            };
            return Ok(json!({
                "ok": true,
                "display_id": display_id,
                "width": width,
                "height": height,
                "scale": scale,
                "ctrl_sock": ctrl_sock,
                "result": parsed,
                "dry_run": false,
            }));
        }

        if is_unix_socket(&ctrl_sock) {
            let mut req = Map::new();
            req.insert("cmd".to_string(), Value::String("resize".to_string()));
            req.insert("display_id".to_string(), json!(display_id));
            req.insert("width".to_string(), json!(width));
            req.insert("height".to_string(), json!(height));
            if let Some(sc) = scale {
                req.insert("scale".to_string(), json!(sc));
            }

            let mut stream = UnixStream::connect(&ctrl_sock)
                .map_err(|e| format!("Failed to connect to {ctrl_sock}: {e}"))?;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let payload = format!("{}\n", Value::Object(req));
            stream
                .write_all(payload.as_bytes())
                .map_err(|e| format!("Failed writing to {ctrl_sock}: {e}"))?;
            let _ = stream.flush();

            let mut buf = vec![0u8; 65536];
            let n = stream
                .read(&mut buf)
                .map_err(|e| format!("Failed reading response from {ctrl_sock}: {e}"))?;
            let resp_raw = String::from_utf8_lossy(&buf[..n]).trim().to_string();
            let (ok, resp) = if resp_raw.is_empty() {
                (
                    false,
                    json!({
                        "ok": false,
                        "error": "empty response / EOF from display-ctl socket",
                    }),
                )
            } else {
                let parsed: Value = serde_json::from_str(&resp_raw)
                    .map_err(|e| format!("Invalid JSON response from display-ctl: {e}"))?;
                let ok = parsed.get("ok").and_then(Value::as_bool).unwrap_or(false);
                (ok, parsed)
            };
            return Ok(json!({
                "ok": ok,
                "display_id": display_id,
                "width": width,
                "height": height,
                "scale": scale,
                "ctrl_sock": ctrl_sock,
                "result": resp,
                "dry_run": false,
            }));
        }

        Err(format!(
            "onix-ios-display-ctl not found on PATH and control socket not present at {ctrl_sock}"
        ))
    }

    pub fn tool_status(&mut self, args: &Map<String, Value>) -> Result<Value, String> {
        let dev = self.device_slug(arg_str(args, "device"));
        let (ax_cmd, ax_source) = self.resolve_ax_command(Some(&dev));
        let simhid_sock = self.resolve_simhid_sock(Some(&dev));
        let simhid_exists = is_unix_socket(&simhid_sock);
        let simhid_reachable = if simhid_exists {
            probe_unix_socket(&simhid_sock, Duration::from_millis(500))
        } else {
            false
        };

        let mut frontmost_app = self
            .latest_snapshot()
            .and_then(|s| s.meta.get("app").cloned());
        let mut bundle_id = self
            .latest_snapshot()
            .and_then(|s| s.meta.get("bundle_id").cloned());

        if frontmost_app.is_none()
            && ax_cmd.is_some()
            && arg_bool(args, "probe_ax", false)
            && let Ok(snap) = self.ensure_snapshot(true, Some(&dev))
        {
            frontmost_app = snap.meta.get("app").cloned();
            bundle_id = snap.meta.get("bundle_id").cloned();
        }

        let latest_id = self.latest_snapshot().map(|s| s.snapshot_id.clone());

        Ok(json!({
            "ok": true,
            "server": SERVER_NAME,
            "version": VERSION,
            "protocol_version": MCP_PROTOCOL_VERSION,
            "device": dev,
            "data_root": self.data_root,
            "frontmost_app": frontmost_app,
            "bundle_id": bundle_id,
            "ax_backend": {
                "available": ax_cmd.is_some(),
                "source": ax_source,
                "command": ax_cmd,
            },
            "simhid": {
                "path": simhid_sock,
                "exists": simhid_exists,
                "reachable": simhid_reachable,
            },
            "tools": {
                "onix_ios": self.resolve_tool("ONIX_IOS_BIN", "onix-ios"),
                "onix_ios_snapshot": self.resolve_tool("ONIX_IOS_SNAPSHOT_BIN", "onix-ios-snapshot"),
                "onix_ios_display_ctl": self.resolve_tool("ONIX_IOS_DISPLAY_CTL_BIN", "onix-ios-display-ctl"),
            },
            "snapshots": {
                "cached_count": self.cached_snapshot_count(),
                "latest_id": latest_id,
            },
        }))
    }

    pub fn tool_set_hinge(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let pose_raw = arg_str(args, "pose");
        let degrees_raw = arg_f64(args, "degrees")?;
        let duration_raw = arg_i64(args, "duration_ms")?;
        let dry_run = arg_bool(args, "dry_run", false);
        let device = arg_str(args, "device");

        let pose = match pose_raw {
            None => {
                if degrees_raw.is_some() {
                    "angle".to_string()
                } else {
                    "unfold".to_string()
                }
            }
            Some(p) => p.trim().to_lowercase(),
        };

        if !matches!(pose.as_str(), "fold" | "unfold" | "angle") {
            return Err(format!(
                "Invalid hinge pose '{pose}' (expected 'fold', 'unfold', or 'angle')"
            ));
        }

        let duration_ms = match duration_raw {
            Some(d) if d < 0 => return Err("duration_ms must be a non-negative integer".to_string()),
            other => other,
        };

        let (cmd_line, degrees) = match pose.as_str() {
            "fold" => ("fold".to_string(), 0.0f64),
            "unfold" => ("unfold".to_string(), 180.0f64),
            _ => {
                let Some(deg) = degrees_raw else {
                    return Err("pose='angle' requires 'degrees' in [0, 180]".to_string());
                };
                if !(0.0..=180.0).contains(&deg) {
                    return Err(format!("degrees must be between 0 and 180 (got {deg})"));
                }
                let deg_s = fmt_coord(deg);
                let line = match duration_ms {
                    Some(ms) => format!("hinge {deg_s} {ms}"),
                    None => format!("hinge {deg_s}"),
                };
                (line, deg)
            }
        };

        let mut sock_path = self.resolve_simhid_sock(device);
        let commands = vec![cmd_line];
        if !dry_run {
            sock_path = self
                .send_simhid_lines(&commands, device, Duration::from_secs(3))
                .map_err(|exc| format!("Failed sending hinge command to {sock_path}: {exc}"))?;
        }

        Ok(json!({
            "ok": true,
            "device": self.device_slug(device),
            "pose": pose,
            "degrees": degrees,
            "duration_ms": duration_ms,
            "commands_sent": commands,
            "simhid_sock": sock_path,
            "dry_run": dry_run,
        }))
    }

    fn resolve_capabilities_plist(&self, dev: &str, explicit: Option<&str>) -> String {
        if let Some(exp) = explicit
            && !exp.is_empty()
        {
            return expand_tilde(exp);
        }
        if let Some(env_cap) = non_empty_env("SIMULATOR_CAPABILITIES") {
            return expand_tilde(&env_cap);
        }
        let dev_dir = Path::new(&self.data_root)
            .join("var")
            .join(format!("device-a64-{dev}"));
        let cand_data = dev_dir
            .join("data")
            .join("Library")
            .join("CoreSimulator")
            .join("capabilities.plist");
        if cand_data.is_file() {
            return cand_data.to_string_lossy().into_owned();
        }
        dev_dir
            .join("capabilities.plist")
            .to_string_lossy()
            .into_owned()
    }

    fn resolve_secondary_ring_path(&self, dev: &str, display_id: i64) -> String {
        let base = PathBuf::from(resolve_runtime_dir()).join(format!("x86sim-a64-{dev}-simfb"));
        format!("{}-{display_id}.ring", base.to_string_lossy())
    }

    pub fn tool_display_out(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let action = arg_str(args, "action")
            .unwrap_or("status")
            .trim()
            .to_lowercase();
        if !matches!(action.as_str(), "enable" | "disable" | "open" | "status") {
            return Err(format!(
                "Invalid display-out action '{action}' (expected enable, disable, open, or status)"
            ));
        }

        let dev = self.device_slug(arg_str(args, "device"));
        let display_id = arg_i64(args, "display_id")?.unwrap_or(2);
        if !(2..=4).contains(&display_id) {
            return Err(format!(
                "display_id must be between 2 and 4 (got {display_id})"
            ));
        }

        let mode = arg_str(args, "mode")
            .unwrap_or("external")
            .trim()
            .to_lowercase();
        if mode != "external" && mode != "integrated" {
            return Err(format!(
                "Invalid display-out mode '{mode}' (expected external or integrated)"
            ));
        }

        let size_str = arg_str(args, "size").unwrap_or("2560x1440");
        let (width, height) = parse_display_size(size_str)?;
        let scale = arg_f64(args, "scale")?.unwrap_or(2.0);
        if scale <= 0.0 || scale > 4.0 {
            return Err(format!("Invalid scale '{scale}' (expected in (0, 4])"));
        }

        let wayland_native = arg_bool(args, "wayland_native", false);
        let dry_run = arg_bool(args, "dry_run", false);
        let cap_path = self.resolve_capabilities_plist(&dev, arg_str(args, "capabilities_path"));
        let ring_path = self.resolve_secondary_ring_path(&dev, display_id);
        let simhid_sock = self.resolve_simhid_sock(Some(&dev));

        if action == "open" {
            let onix_ios = self.resolve_tool("ONIX_IOS_BIN", "onix-ios");
            let mut cmd = vec![
                onix_ios.clone().unwrap_or_else(|| "onix-ios".to_string()),
                "display-out".to_string(),
                "open".to_string(),
                "--device".to_string(),
                dev.clone(),
                "--display-id".to_string(),
                display_id.to_string(),
            ];
            if wayland_native {
                cmd.push("--wayland-native".to_string());
            }
            if dry_run {
                cmd.push("--dry-run".to_string());
                if onix_ios.is_none() {
                    return Ok(json!({
                        "ok": true,
                        "action": "open",
                        "device": dev,
                        "display_id": display_id,
                        "ring_path": ring_path,
                        "simhid_sock": simhid_sock,
                        "wayland_native": wayland_native,
                        "command": cmd,
                        "dry_run": true,
                    }));
                }
            }
            if onix_ios.is_none() {
                return Err(
                    "onix-ios is not available on PATH to open secondary display window"
                        .to_string(),
                );
            }
            let proc = run_command_with_timeout(&cmd[0], &cmd[1..], &[], Duration::from_secs(30))?;
            if proc.exit_code != 0 {
                let detail = if !proc.stderr.trim().is_empty() {
                    proc.stderr.trim()
                } else {
                    proc.stdout.trim()
                };
                return Err(format!(
                    "onix-ios display-out open failed (rc={}): {detail}",
                    proc.exit_code
                ));
            }
            let trimmed = proc.stdout.trim();
            let parsed: Value = if trimmed.is_empty() {
                Value::String(String::new())
            } else {
                serde_json::from_str(trimmed)
                    .unwrap_or_else(|_| Value::String(trimmed.to_string()))
            };
            return Ok(json!({
                "ok": true,
                "action": "open",
                "device": dev,
                "display_id": display_id,
                "ring_path": ring_path,
                "wayland_native": wayland_native,
                "result": parsed,
                "dry_run": dry_run,
            }));
        }

        let cap_p = Path::new(&cap_path);
        let cap_exists = cap_p.is_file();
        let mut plist_dict = plist::Dictionary::new();
        if cap_exists {
            let loaded = plist::Value::from_file(cap_p)
                .map_err(|e| format!("Failed to read capabilities.plist at {cap_path}: {e}"))?;
            if let Some(d) = loaded.into_dictionary() {
                plist_dict = d;
            }
        }

        let displays: Vec<plist::Value> = plist_dict
            .get("Displays")
            .and_then(plist::Value::as_array)
            .cloned()
            .unwrap_or_default();

        if action == "status" {
            let matched = displays
                .iter()
                .find(|d| plist_screen_id(d) == Some(display_id));
            let enabled = matched.is_some_and(|d| {
                d.as_dictionary()
                    .and_then(|m| m.get("enabled"))
                    .and_then(plist::Value::as_boolean)
                    .unwrap_or(true)
            });
            let display_config = matched.map(plist_to_json).unwrap_or(Value::Null);
            return Ok(json!({
                "ok": true,
                "action": "status",
                "device": dev,
                "display_id": display_id,
                "capabilities_plist": cap_path,
                "capabilities_exists": cap_exists,
                "enabled": enabled,
                "display_config": display_config,
                "ring_path": ring_path,
                "ring_exists": Path::new(&ring_path).exists(),
                "simhid_sock": simhid_sock,
                "simhid_prefix": format!("@{display_id} "),
            }));
        }

        if action == "enable" {
            let display_name = if mode == "external" {
                format!("external-{}", display_id - 2)
            } else {
                format!("LCD-{}", display_id - 1)
            };
            let display_class = if mode == "external" { "TVOut" } else { "LCD" };

            let mut entry_dict = plist::Dictionary::new();
            entry_dict.insert(
                "screenID".to_string(),
                plist::Value::Integer(display_id.into()),
            );
            entry_dict.insert(
                "name".to_string(),
                plist::Value::String(display_name.clone()),
            );
            entry_dict.insert(
                "displayClass".to_string(),
                plist::Value::String(display_class.to_string()),
            );
            entry_dict.insert("mode".to_string(), plist::Value::String(mode.clone()));
            entry_dict.insert(
                "width".to_string(),
                plist::Value::Integer(i64::from(width).into()),
            );
            entry_dict.insert(
                "height".to_string(),
                plist::Value::Integer(i64::from(height).into()),
            );
            entry_dict.insert("scale".to_string(), plist::Value::Real(scale));
            entry_dict.insert("enabled".to_string(), plist::Value::Boolean(true));

            let mut new_displays: Vec<plist::Value> = displays
                .into_iter()
                .filter(|d| plist_screen_id(d) != Some(display_id))
                .collect();
            new_displays.push(plist::Value::Dictionary(entry_dict));

            if !dry_run {
                plist_dict.insert("Displays".to_string(), plist::Value::Array(new_displays));
                if let Some(parent) = cap_p.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent).map_err(|e| {
                        format!("Failed creating directory {}: {e}", parent.display())
                    })?;
                }
                let tmp_path = format!("{cap_path}.tmp.{}", std::process::id());
                plist::to_file_xml(&tmp_path, &plist::Value::Dictionary(plist_dict))
                    .map_err(|e| format!("Failed writing capabilities plist: {e}"))?;
                fs::rename(&tmp_path, cap_p)
                    .map_err(|e| format!("Failed installing capabilities plist: {e}"))?;
            }

            let entry_json = json!({
                "screenID": display_id,
                "name": display_name,
                "displayClass": display_class,
                "mode": mode,
                "width": width,
                "height": height,
                "scale": scale,
                "enabled": true,
            });
            return Ok(json!({
                "ok": true,
                "action": "enable",
                "device": dev,
                "display_id": display_id,
                "mode": mode,
                "width": width,
                "height": height,
                "scale": scale,
                "capabilities_plist": cap_path,
                "ring_path": ring_path,
                "display_config": entry_json,
                "dry_run": dry_run,
            }));
        }

        let orig_len = displays.len();
        let remaining: Vec<plist::Value> = displays
            .into_iter()
            .filter(|d| plist_screen_id(d) != Some(display_id))
            .collect();
        let removed = remaining.len() != orig_len;

        if !dry_run && cap_exists {
            plist_dict.insert("Displays".to_string(), plist::Value::Array(remaining));
            let tmp_path = format!("{cap_path}.tmp.{}", std::process::id());
            plist::to_file_xml(&tmp_path, &plist::Value::Dictionary(plist_dict))
                .map_err(|e| format!("Failed writing capabilities plist: {e}"))?;
            fs::rename(&tmp_path, cap_p)
                .map_err(|e| format!("Failed installing capabilities plist: {e}"))?;
        }

        Ok(json!({
            "ok": true,
            "action": "disable",
            "device": dev,
            "display_id": display_id,
            "removed": removed,
            "capabilities_plist": cap_path,
            "dry_run": dry_run,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineConfig;
    use std::env;
    use std::io::BufRead;
    use std::os::unix::net::UnixListener;
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_tmp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "onix-ios-mcp-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    #[test]
    fn display_out_plist_enable_status_disable_roundtrip() {
        let tmp = unique_tmp_dir("plist");
        let cap_path = tmp.join("capabilities.plist");
        let cap_str = cap_path.to_string_lossy().into_owned();
        let engine = OnixIosMcpEngine::new(EngineConfig {
            device: Some("test-ipad".to_string()),
            data_root: Some(tmp.to_string_lossy().into_owned()),
            ..Default::default()
        });

        let mut en_args = Map::new();
        en_args.insert("action".to_string(), json!("enable"));
        en_args.insert("size".to_string(), json!("2560x1440"));
        en_args.insert("scale".to_string(), json!(2));
        en_args.insert("display_id".to_string(), json!(2));
        en_args.insert("capabilities_path".to_string(), json!(cap_str));
        let en = engine.tool_display_out(&en_args).expect("enable");
        assert_eq!(en["ok"], json!(true));
        assert_eq!(en["width"], json!(2560));
        assert_eq!(en["height"], json!(1440));
        assert_eq!(en["display_config"]["displayClass"], json!("TVOut"));

        let mut st_args = Map::new();
        st_args.insert("action".to_string(), json!("status"));
        st_args.insert("display_id".to_string(), json!(2));
        st_args.insert("capabilities_path".to_string(), json!(cap_str));
        let st = engine.tool_display_out(&st_args).expect("status");
        assert_eq!(st["enabled"], json!(true));
        assert_eq!(st["display_config"]["screenID"], json!(2));
        assert_eq!(st["display_config"]["width"], json!(2560));

        let mut dis_args = Map::new();
        dis_args.insert("action".to_string(), json!("disable"));
        dis_args.insert("display_id".to_string(), json!(2));
        dis_args.insert("capabilities_path".to_string(), json!(cap_str));
        let dis = engine.tool_display_out(&dis_args).expect("disable");
        assert_eq!(dis["removed"], json!(true));

        let st2 = engine.tool_display_out(&st_args).expect("status2");
        assert_eq!(st2["enabled"], json!(false));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn set_hinge_validation_and_dry_run_commands() {
        let engine = OnixIosMcpEngine::new(EngineConfig::default());

        let mut fold_args = Map::new();
        fold_args.insert("pose".to_string(), json!("fold"));
        fold_args.insert("dry_run".to_string(), json!(true));
        let fold = engine.tool_set_hinge(&fold_args).expect("fold");
        assert_eq!(fold["commands_sent"], json!(["fold"]));
        assert_eq!(fold["degrees"], json!(0.0));

        let mut angle_args = Map::new();
        angle_args.insert("pose".to_string(), json!("angle"));
        angle_args.insert("degrees".to_string(), json!(110));
        angle_args.insert("duration_ms".to_string(), json!(250));
        angle_args.insert("dry_run".to_string(), json!(true));
        let angle = engine.tool_set_hinge(&angle_args).expect("angle");
        assert_eq!(angle["commands_sent"], json!(["hinge 110 250"]));

        let mut bad_args = Map::new();
        bad_args.insert("pose".to_string(), json!("angle"));
        bad_args.insert("degrees".to_string(), json!(200));
        assert!(engine.tool_set_hinge(&bad_args).is_err());
    }

    #[test]
    fn type_into_dry_run_encodes_hid_shift_clear_and_submit() {
        let mut engine = OnixIosMcpEngine::new(EngineConfig::default());
        let mut args = Map::new();
        args.insert("text".to_string(), json!("Wi"));
        args.insert("clear_first".to_string(), json!(true));
        args.insert("submit".to_string(), json!(true));
        args.insert("display_id".to_string(), json!(2));
        args.insert("dry_run".to_string(), json!(true));

        let res = engine.tool_type_into(&args).expect("type_into");
        assert_eq!(res["characters_sent"], json!(2));
        let cmds: Vec<String> = res["commands_sent"]
            .as_array()
            .expect("cmds")
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        assert!(cmds.iter().all(|c| c.starts_with("@2 ")));
        assert!(cmds.contains(&"@2 key down 227".to_string()));
        assert!(cmds.contains(&"@2 key down 225".to_string()));
        assert!(cmds.contains(&"@2 key down 26".to_string()));
        assert!(cmds.contains(&"@2 key down 40".to_string()));
    }

    #[test]
    fn resize_display_dry_run_and_direct_socket_fallback() {
        let tmp = unique_tmp_dir("resize");
        let sock_path = tmp.join("display-ctl.sock");
        let sock_str = sock_path.to_string_lossy().into_owned();

        let listener = UnixListener::bind(&sock_path).expect("bind");
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = std::io::BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let mut writer = stream;
            let _ = writer.write_all(b"{\"ok\":true,\"applied\":true}\n");
            line
        });

        let engine = OnixIosMcpEngine::new(EngineConfig {
            display_ctl_sock: Some(sock_str.clone()),
            ..Default::default()
        });

        let mut dry_args = Map::new();
        dry_args.insert("width".to_string(), json!(1280));
        dry_args.insert("height".to_string(), json!(720));
        dry_args.insert("scale".to_string(), json!(2.0));
        dry_args.insert("dry_run".to_string(), json!(true));
        let dry = engine.tool_resize_display(&dry_args).expect("dry");
        assert_eq!(dry["ok"], json!(true));
        assert_eq!(dry["dry_run"], json!(true));

        if engine
            .resolve_tool("ONIX_IOS_DISPLAY_CTL_BIN", "onix-ios-display-ctl")
            .is_none()
        {
            let mut live_args = dry_args;
            live_args.insert("dry_run".to_string(), json!(false));
            let live = engine.tool_resize_display(&live_args).expect("live");
            assert_eq!(live["ok"], json!(true));
            let received = handle.join().expect("join");
            let req_json: Value = serde_json::from_str(received.trim()).expect("req json");
            assert_eq!(req_json["cmd"], json!("resize"));
            assert_eq!(req_json["width"], json!(1280));
            assert_eq!(req_json["height"], json!(720));
        } else {
            let _ = UnixStream::connect(&sock_path);
            let _ = handle.join();
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn snapshot_and_launch_dry_run() {
        let engine = OnixIosMcpEngine::new(EngineConfig {
            device: Some("onix-ipad".to_string()),
            ..Default::default()
        });

        let mut snap_args = Map::new();
        snap_args.insert("action".to_string(), json!("save"));
        snap_args.insert("name".to_string(), json!("clean-boot"));
        snap_args.insert("dry_run".to_string(), json!(true));
        let snap = engine.tool_snapshot(&snap_args).expect("snapshot");
        assert_eq!(snap["ok"], json!(true));
        assert_eq!(snap["action"], json!("save"));
        assert_eq!(snap["dry_run"], json!(true));

        let mut bad_snap = Map::new();
        bad_snap.insert("action".to_string(), json!("save"));
        assert!(engine.tool_snapshot(&bad_snap).is_err());

        let mut launch_args = Map::new();
        launch_args.insert("app".to_string(), json!("com.apple.Preferences"));
        launch_args.insert("dry_run".to_string(), json!(true));
        if engine.resolve_tool("ONIX_IOS_BIN", "onix-ios").is_none() {
            let l = engine.tool_launch_app(&launch_args).expect("launch");
            assert_eq!(l["ok"], json!(true));
            assert_eq!(l["app"], json!("com.apple.Preferences"));
        }
    }

    #[test]
    fn arg_f64_rejects_non_finite_and_arg_bool_parses_false_strings() {
        let mut m = Map::new();
        m.insert("nan".to_string(), json!("NaN"));
        m.insert("inf".to_string(), json!("inf"));
        m.insert("ninf".to_string(), json!("-infinity"));
        m.insert("ok".to_string(), json!("2.5"));
        assert!(arg_f64(&m, "nan").is_err());
        assert!(arg_f64(&m, "inf").is_err());
        assert!(arg_f64(&m, "ninf").is_err());
        assert_eq!(arg_f64(&m, "ok").expect("ok"), Some(2.5));

        let mut b = Map::new();
        b.insert("f1".to_string(), json!("false"));
        b.insert("f2".to_string(), json!("0"));
        b.insert("f3".to_string(), json!("no"));
        b.insert("f4".to_string(), json!("FALSE"));
        b.insert("t1".to_string(), json!("true"));
        b.insert("t2".to_string(), json!("1"));
        assert!(!arg_bool(&b, "f1", true));
        assert!(!arg_bool(&b, "f2", true));
        assert!(!arg_bool(&b, "f3", true));
        assert!(!arg_bool(&b, "f4", true));
        assert!(arg_bool(&b, "t1", false));
        assert!(arg_bool(&b, "t2", false));
    }

    #[test]
    fn resize_display_eof_returns_ok_false() {
        let tmp = unique_tmp_dir("resize-eof");
        let sock_path = tmp.join("display-ctl.sock");
        let sock_str = sock_path.to_string_lossy().into_owned();
        let listener = UnixListener::bind(&sock_path).expect("bind");
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            // Read the incoming request first, then close without sending any response (EOF).
            let mut rdr = std::io::BufReader::new(stream);
            let mut req_line = String::new();
            let _ = std::io::BufRead::read_line(&mut rdr, &mut req_line);
            drop(rdr);
        });

        let engine = OnixIosMcpEngine::new(EngineConfig {
            display_ctl_sock: Some(sock_str),
            ..Default::default()
        });
        if engine
            .resolve_tool("ONIX_IOS_DISPLAY_CTL_BIN", "onix-ios-display-ctl")
            .is_none()
        {
            let mut args = Map::new();
            args.insert("width".to_string(), json!(800));
            args.insert("height".to_string(), json!(600));
            let res = engine.tool_resize_display(&args).expect("eof handled");
            assert_eq!(res["ok"], json!(false));
        } else {
            let _ = UnixStream::connect(&sock_path);
        }
        let _ = handle.join();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ensure_snapshot_respects_device_switch() {
        let tmp = unique_tmp_dir("snap-dev");
        let script = tmp.join("mock-ax.sh");
        fs::write(
            &script,
            "#!/bin/sh\nprintf '{\"role\":\"AXApplication\",\"label\":\"%s\",\"children\":[]}\\n' \"$ONIX_IOS_DEVICE\"\n",
        )
        .expect("write script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&script).expect("meta").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&script, perms).expect("chmod");
        }

        let mut engine = OnixIosMcpEngine::new(EngineConfig {
            device: Some("dev-a".to_string()),
            ax_cmd: Some(script.to_string_lossy().into_owned()),
            ..Default::default()
        });
        let s1 = engine.ensure_snapshot(false, Some("dev-a")).expect("s1");
        assert_eq!(s1.device, "dev-a");
        // Switching to dev-b with refresh=false must fetch a new snapshot, not reuse dev-a!
        let s2 = engine.ensure_snapshot(false, Some("dev-b")).expect("s2");
        assert_eq!(s2.device, "dev-b");
        assert_ne!(s1.snapshot_id, s2.snapshot_id);
        let _ = fs::remove_dir_all(&tmp);
    }
}
