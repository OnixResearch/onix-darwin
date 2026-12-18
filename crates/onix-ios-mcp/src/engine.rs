// SPDX-License-Identifier: Apache-2.0

//! Core runtime backend discovery, AX snapshot cache, simhid IPC, and
//! Accessibility tree / interaction tool implementations.

use std::collections::{HashMap, VecDeque};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::ax_tree::{
    FilterCriteria, TreeSnapshot, diff_ax_elements, filter_elements, normalize_ax_tree,
    value_to_float,
};
use crate::hid::{
    HID_BACKSPACE, HID_LEFT_GUI, HID_LEFT_SHIFT, HID_RETURN, expand_tilde, fmt_coord,
    is_executable_file, is_unix_socket, normalize_device_slug, prefix_display_commands,
    resolve_data_root, resolve_runtime_dir, run_command_with_timeout, send_unix_lines, shlex_split,
    usb_hid_ascii, which,
};

const MAX_CACHED_SNAPSHOTS: usize = 32;

#[derive(Debug, Default, Clone)]
pub struct EngineConfig {
    pub device: Option<String>,
    pub data_root: Option<String>,
    pub ax_cmd: Option<String>,
    pub simhid_sock: Option<String>,
    pub display_ctl_sock: Option<String>,
}

pub struct OnixIosMcpEngine {
    pub device: String,
    pub data_root: String,
    pub explicit_ax_cmd: Option<String>,
    pub explicit_simhid_sock: Option<String>,
    pub explicit_display_ctl_sock: Option<String>,
    snapshots: VecDeque<TreeSnapshot>,
    snapshot_map: HashMap<String, TreeSnapshot>,
    snap_seq: usize,
}

pub(crate) fn non_empty_env(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn now_unix_secs_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub(crate) fn arg_bool(args: &Map<String, Value>, key: &str, default: bool) -> bool {
    match args.get(key) {
        None | Some(Value::Null) => default,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && f.is_finite()),
        Some(Value::String(s)) => {
            let trimmed = s.trim().to_ascii_lowercase();
            !matches!(trimmed.as_str(), "" | "0" | "false" | "no" | "off" | "n")
        }
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

pub(crate) fn arg_str<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

pub(crate) fn arg_i64(args: &Map<String, Value>, key: &str) -> Result<Option<i64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                Ok(Some(i))
            } else if let Some(f) = n.as_f64() {
                Ok(Some(f as i64))
            } else {
                Err(format!("Parameter '{key}' must be an integer"))
            }
        }
        Some(Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .map(Some)
            .map_err(|_| format!("Parameter '{key}' must be an integer")),
        _ => Err(format!("Parameter '{key}' must be an integer")),
    }
}

pub(crate) fn arg_f64(args: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    let val = match args.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(n)) => n
            .as_f64()
            .ok_or_else(|| format!("Parameter '{key}' must be a finite number"))?,
        Some(Value::String(s)) => s
            .trim()
            .parse::<f64>()
            .map_err(|_| format!("Parameter '{key}' must be a finite number"))?,
        _ => return Err(format!("Parameter '{key}' must be a finite number")),
    };
    if !val.is_finite() {
        return Err(format!("Parameter '{key}' must be a finite number"));
    }
    Ok(Some(val))
}

impl OnixIosMcpEngine {
    pub fn new(cfg: EngineConfig) -> Self {
        let device = normalize_device_slug(cfg.device.as_deref());
        let data_root = resolve_data_root(cfg.data_root.as_deref());
        let explicit_ax_cmd = cfg
            .ax_cmd
            .filter(|s| !s.trim().is_empty())
            .or_else(|| non_empty_env("ONIX_IOS_AX_CMD"));
        let explicit_simhid_sock = cfg
            .simhid_sock
            .filter(|s| !s.trim().is_empty())
            .or_else(|| non_empty_env("ONIX_IOS_SIMHID_SOCK"));
        let explicit_display_ctl_sock = cfg
            .display_ctl_sock
            .filter(|s| !s.trim().is_empty())
            .or_else(|| non_empty_env("ONIX_IOS_DISPLAY_CTL_SOCK"));

        Self {
            device,
            data_root,
            explicit_ax_cmd,
            explicit_simhid_sock,
            explicit_display_ctl_sock,
            snapshots: VecDeque::new(),
            snapshot_map: HashMap::new(),
            snap_seq: 0,
        }
    }

    pub fn device_slug(&self, device: Option<&str>) -> String {
        match device {
            Some(d) if !d.trim().is_empty() => normalize_device_slug(Some(d)),
            _ => self.device.clone(),
        }
    }

    pub fn resolve_ax_command(&self, device: Option<&str>) -> (Option<Vec<String>>, &'static str) {
        let dev = self.device_slug(device);
        if let Some(ref raw_cmd) = self.explicit_ax_cmd {
            let parts = shlex_split(raw_cmd).unwrap_or_default();
            return (
                if parts.is_empty() { None } else { Some(parts) },
                "explicit",
            );
        }

        if let Some(x86sim_ax) = which("x86sim-ax") {
            return (
                Some(vec![
                    x86sim_ax,
                    "--phone".to_string(),
                    dev,
                    "snapshot".to_string(),
                    "--json".to_string(),
                ]),
                "path:x86sim-ax",
            );
        }

        let app_root = Path::new(&self.data_root).join("app");
        if app_root.is_dir()
            && let Ok(entries) = fs::read_dir(&app_root)
        {
            let mut versions: Vec<String> = entries
                .filter_map(Result::ok)
                .filter_map(|e| e.file_name().into_string().ok())
                .collect();
            versions.sort();
            versions.reverse();
            for ver in versions {
                let cand = app_root
                    .join(&ver)
                    .join("tools")
                    .join("launcher")
                    .join("target")
                    .join("release")
                    .join("x86sim-ax");
                if is_executable_file(&cand) {
                    return (
                        Some(vec![
                            cand.to_string_lossy().into_owned(),
                            "--phone".to_string(),
                            dev,
                            "snapshot".to_string(),
                            "--json".to_string(),
                        ]),
                        "x86sim-data:x86sim-ax",
                    );
                }
            }
        }

        if let Some(x86sim) = which("x86sim") {
            return (
                Some(vec![
                    x86sim,
                    "x86sim".to_string(),
                    "--phone".to_string(),
                    dev,
                    "ax".to_string(),
                    "--json".to_string(),
                ]),
                "path:x86sim",
            );
        }

        (None, "unavailable")
    }

    pub fn resolve_simhid_sock(&self, device: Option<&str>) -> String {
        if let Some(ref explicit) = self.explicit_simhid_sock {
            return expand_tilde(explicit);
        }

        let dev = self.device_slug(device);
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(env_dev_dir) = non_empty_env("X86SIM_DEVICE") {
            let p = PathBuf::from(env_dev_dir);
            candidates.push(p.join("data").join("simhid.sock"));
            candidates.push(p.join("simhid.sock"));
        }

        let root = Path::new(&self.data_root);
        let var_dir = root.join("var").join(format!("device-a64-{dev}"));
        candidates.push(root.join("devices").join(&dev).join("simhid.sock"));
        candidates.push(var_dir.join("data").join("simhid.sock"));
        candidates.push(var_dir.join("simhid.sock"));
        candidates.push(
            PathBuf::from(resolve_runtime_dir())
                .join("onix-ios")
                .join(&dev)
                .join("simhid.sock"),
        );

        for cand in &candidates {
            let s = cand.to_string_lossy();
            if is_unix_socket(&s) {
                return s.into_owned();
            }
        }

        if var_dir.is_dir() {
            return var_dir
                .join("data")
                .join("simhid.sock")
                .to_string_lossy()
                .into_owned();
        }
        root.join("devices")
            .join(&dev)
            .join("simhid.sock")
            .to_string_lossy()
            .into_owned()
    }

    pub fn resolve_tool(&self, env_var: &str, binary_name: &str) -> Option<String> {
        if let Some(val) = non_empty_env(env_var)
            && is_executable_file(Path::new(&val))
        {
            return Some(val);
        }
        which(binary_name)
    }

    pub fn resolve_display_ctl_sock(&self, explicit: Option<&str>) -> String {
        if let Some(exp) = explicit
            && !exp.is_empty()
        {
            return expand_tilde(exp);
        }
        if let Some(ref exp) = self.explicit_display_ctl_sock {
            return expand_tilde(exp);
        }
        PathBuf::from(resolve_runtime_dir())
            .join("onix-ios-display-ctl.sock")
            .to_string_lossy()
            .into_owned()
    }

    pub fn send_simhid_lines(
        &self,
        lines: &[String],
        device: Option<&str>,
        timeout: Duration,
    ) -> Result<String, String> {
        let sock_path = self.resolve_simhid_sock(device);
        send_unix_lines(&sock_path, lines, timeout)?;
        Ok(sock_path)
    }

    pub fn fetch_raw_ax_tree(
        &self,
        device: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let (cmd_opt, source) = self.resolve_ax_command(device);
        let Some(cmd) = cmd_opt else {
            return Err(
                "No iOS Accessibility tree backend available (set --ax-cmd / $ONIX_IOS_AX_CMD or ensure x86sim-ax / x86sim is on PATH)".to_string(),
            );
        };

        let dev = self.device_slug(device);
        let mut envs: Vec<(&str, String)> = vec![
            ("ONIX_IOS_DEVICE", dev),
            ("X86SIM_DATA", self.data_root.clone()),
        ];
        if env::var_os("X86SIM_ROOT").is_none() {
            envs.push(("X86SIM_ROOT", self.data_root.clone()));
        }
        if source == "x86sim-data:x86sim-ax"
            && env::var_os("X86SIM_APP").is_none()
            && let Ok(rel) = Path::new(&cmd[0]).strip_prefix(&self.data_root)
        {
            let parts: Vec<_> = rel.components().collect();
            if parts.len() >= 2 && parts[0].as_os_str() == "app" {
                let app_path = Path::new(&self.data_root)
                    .join("app")
                    .join(parts[1].as_os_str());
                envs.push(("X86SIM_APP", app_path.to_string_lossy().into_owned()));
            }
        }
        let env_refs: Vec<(&str, &str)> = envs.iter().map(|(k, v)| (*k, v.as_str())).collect();

        let mut proc = run_command_with_timeout(&cmd[0], &cmd[1..], &env_refs, timeout)?;
        if proc.exit_code != 0 {
            if source == "path:x86sim" && cmd.len() > 2 {
                let fallback_args = vec!["ax".to_string()];
                let proc2 = run_command_with_timeout(&cmd[0], &fallback_args, &env_refs, timeout)?;
                if proc2.exit_code == 0 && !proc2.stdout.trim().is_empty() {
                    proc = proc2;
                } else {
                    let detail = if !proc.stderr.trim().is_empty() {
                        proc.stderr.trim()
                    } else {
                        proc.stdout.trim()
                    };
                    return Err(format!("AX command failed (rc={}): {detail}", proc.exit_code));
                }
            } else {
                let detail = if !proc.stderr.trim().is_empty() {
                    proc.stderr.trim()
                } else {
                    proc.stdout.trim()
                };
                return Err(format!("AX command failed (rc={}): {detail}", proc.exit_code));
            }
        }

        let raw_out = proc.stdout.trim();
        if raw_out.is_empty() {
            return Err("AX command returned empty output".to_string());
        }
        serde_json::from_str(raw_out)
            .map_err(|exc| format!("AX command returned invalid JSON: {exc}"))
    }

    fn record_snapshot(
        &mut self,
        elements: Vec<Value>,
        meta: Map<String, Value>,
        device: String,
    ) -> TreeSnapshot {
        self.snap_seq += 1;
        let snap = TreeSnapshot {
            snapshot_id: format!("snap-{}", self.snap_seq),
            timestamp: now_unix_secs_f64(),
            device,
            elements,
            meta,
        };
        self.snapshots.push_back(snap.clone());
        self.snapshot_map
            .insert(snap.snapshot_id.clone(), snap.clone());
        while self.snapshots.len() > MAX_CACHED_SNAPSHOTS {
            if let Some(dropped) = self.snapshots.pop_front() {
                self.snapshot_map.remove(&dropped.snapshot_id);
            }
        }
        snap
    }

    pub fn latest_snapshot(&self) -> Option<&TreeSnapshot> {
        self.snapshots.back()
    }

    pub(crate) fn cached_snapshot_count(&self) -> usize {
        self.snapshots.len()
    }

    pub fn ensure_snapshot(
        &mut self,
        refresh: bool,
        device: Option<&str>,
    ) -> Result<TreeSnapshot, String> {
        let dev = self.device_slug(device);
        if !refresh
            && let Some(last) = self.snapshots.back()
            && last.device == dev
        {
            return Ok(last.clone());
        }
        let raw = self.fetch_raw_ax_tree(Some(&dev), Duration::from_secs(15))?;
        let (elements, meta) = normalize_ax_tree(&raw);
        Ok(self.record_snapshot(elements, meta, dev))
    }

    fn resolve_target_element(
        &mut self,
        args: &Map<String, Value>,
    ) -> Result<(Value, TreeSnapshot), String> {
        let element_id = arg_str(args, "element_id");
        let role = arg_str(args, "role");
        let label = arg_str(args, "label");
        let label_contains = arg_str(args, "label_contains");
        let identifier = arg_str(args, "identifier");
        let value_contains = arg_str(args, "value_contains");
        let refresh = arg_bool(args, "refresh", false);
        let device = arg_str(args, "device");

        let has_selector = role.is_some()
            || label.is_some()
            || label_contains.is_some()
            || identifier.is_some()
            || value_contains.is_some();
        if element_id.is_none() && !has_selector {
            return Err(
                "Must provide element_id or at least one selector (label, label_contains, identifier, role, value_contains)".to_string(),
            );
        }

        let mut snap = self.ensure_snapshot(refresh, device)?;

        let find_in = |s: &TreeSnapshot| -> Option<Value> {
            if let Some(eid) = element_id {
                return s
                    .elements
                    .iter()
                    .find(|el| el.get("id").and_then(Value::as_str) == Some(eid))
                    .cloned();
            }
            let matches = filter_elements(
                &s.elements,
                &FilterCriteria {
                    role,
                    label,
                    label_contains,
                    identifier,
                    value_contains,
                    ..Default::default()
                },
            );
            if matches.is_empty() {
                return None;
            }
            if let Some(inter) = matches
                .iter()
                .find(|m| m.get("interactive").and_then(Value::as_bool).unwrap_or(false))
            {
                return Some(inter.clone());
            }
            matches.into_iter().next()
        };

        let mut target = find_in(&snap);
        if target.is_none() && !refresh {
            snap = self.ensure_snapshot(true, device)?;
            target = find_in(&snap);
        }

        let Some(found) = target else {
            let desc = if let Some(eid) = element_id {
                eid.to_string()
            } else {
                let mut d = Map::new();
                for (k, v) in [
                    ("role", role),
                    ("label", label),
                    ("label_contains", label_contains),
                    ("identifier", identifier),
                    ("value_contains", value_contains),
                ] {
                    if let Some(s) = v {
                        d.insert(k.to_string(), Value::String(s.to_string()));
                    }
                }
                Value::Object(d).to_string()
            };
            return Err(format!("No AX element matched selector: {desc}"));
        };

        Ok((found, snap))
    }

    pub fn dispatch_tool(
        &mut self,
        name: &str,
        args: &Map<String, Value>,
    ) -> Option<Result<Value, String>> {
        let res = match name {
            "ios_read_tree" => self.tool_read_tree(args),
            "ios_find_elements" => self.tool_find_elements(args),
            "ios_click_element" => self.tool_click_element(args),
            "ios_type_into" => self.tool_type_into(args),
            "ios_wait_for_element" => self.tool_wait_for_element(args),
            "ios_diff_tree" => self.tool_diff_tree(args),
            "ios_launch_app" => self.tool_launch_app(args),
            "ios_screenshot" => self.tool_screenshot(args),
            "ios_snapshot" => self.tool_snapshot(args),
            "ios_resize_display" => self.tool_resize_display(args),
            "ios_status" => self.tool_status(args),
            "ios_set_hinge" => self.tool_set_hinge(args),
            "ios_display_out" => self.tool_display_out(args),
            _ => return None,
        };
        Some(res)
    }

    pub fn tool_read_tree(&mut self, args: &Map<String, Value>) -> Result<Value, String> {
        let interactive_only = arg_bool(args, "interactive_only", false);
        let max_depth = arg_i64(args, "max_depth")?;
        let refresh = arg_bool(args, "refresh", true);
        let device = arg_str(args, "device");

        let snap = self.ensure_snapshot(refresh, device)?;
        let filtered = filter_elements(
            &snap.elements,
            &FilterCriteria {
                interactive_only,
                max_depth,
                ..Default::default()
            },
        );
        Ok(json!({
            "ok": true,
            "snapshot_id": snap.snapshot_id,
            "device": snap.device,
            "app": snap.meta.get("app").cloned().unwrap_or(Value::Null),
            "bundle_id": snap.meta.get("bundle_id").cloned().unwrap_or(Value::Null),
            "timestamp": snap.timestamp,
            "total_elements": snap.elements.len(),
            "returned_elements": filtered.len(),
            "interactive_only": interactive_only,
            "max_depth": max_depth,
            "elements": filtered,
        }))
    }

    pub fn tool_find_elements(&mut self, args: &Map<String, Value>) -> Result<Value, String> {
        let refresh = arg_bool(args, "refresh", false);
        let device = arg_str(args, "device");
        let snap = self.ensure_snapshot(refresh, device)?;

        let max_depth = arg_i64(args, "max_depth")?;
        let limit = arg_i64(args, "limit")?
            .and_then(|v| if v > 0 { Some(v as usize) } else { None });

        let matches = filter_elements(
            &snap.elements,
            &FilterCriteria {
                role: arg_str(args, "role"),
                label: arg_str(args, "label"),
                label_contains: arg_str(args, "label_contains"),
                identifier: arg_str(args, "identifier"),
                value_contains: arg_str(args, "value_contains"),
                interactive_only: arg_bool(args, "interactive_only", false),
                max_depth,
                case_sensitive: arg_bool(args, "case_sensitive", false),
                limit,
            },
        );

        Ok(json!({
            "ok": true,
            "snapshot_id": snap.snapshot_id,
            "device": snap.device,
            "count": matches.len(),
            "matches": matches,
        }))
    }

    pub fn tool_click_element(&mut self, args: &Map<String, Value>) -> Result<Value, String> {
        let mode = arg_str(args, "mode")
            .unwrap_or("pointer")
            .trim()
            .to_lowercase();
        if mode != "pointer" && mode != "touch" {
            return Err(format!(
                "Invalid click mode '{mode}' (expected 'pointer' or 'touch')"
            ));
        }
        let dry_run = arg_bool(args, "dry_run", false);
        let device = arg_str(args, "device");
        let display_id = arg_i64(args, "display_id")?;

        let (target, snap) = self.resolve_target_element(args)?;
        let empty = Map::new();
        let frame = target
            .get("frame")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let cx = if frame.contains_key("cx") {
            value_to_float(frame.get("cx"), 0.0)
        } else {
            value_to_float(frame.get("x"), 0.0) + value_to_float(frame.get("w"), 0.0) / 2.0
        };
        let cy = if frame.contains_key("cy") {
            value_to_float(frame.get("cy"), 0.0)
        } else {
            value_to_float(frame.get("y"), 0.0) + value_to_float(frame.get("h"), 0.0) / 2.0
        };
        let cx_s = fmt_coord(cx);
        let cy_s = fmt_coord(cy);

        let raw_commands = if mode == "pointer" {
            vec![format!("pointer click {cx_s} {cy_s}")]
        } else {
            vec![
                format!("touch down {cx_s} {cy_s}"),
                format!("touch up {cx_s} {cy_s}"),
            ]
        };
        let commands = prefix_display_commands(&raw_commands, display_id);

        let mut sock_path = self.resolve_simhid_sock(device);
        if !dry_run {
            sock_path = self
                .send_simhid_lines(&commands, device, Duration::from_secs(3))
                .map_err(|exc| format!("Failed sending {mode} click to {sock_path}: {exc}"))?;
        }

        Ok(json!({
            "ok": true,
            "snapshot_id": snap.snapshot_id,
            "device": snap.device,
            "display_id": display_id.unwrap_or(1),
            "element": target,
            "coordinates": { "cx": cx, "cy": cy },
            "mode": mode,
            "commands_sent": commands,
            "simhid_sock": sock_path,
            "dry_run": dry_run,
        }))
    }

    pub fn tool_type_into(&mut self, args: &Map<String, Value>) -> Result<Value, String> {
        let Some(text) = args.get("text").and_then(Value::as_str) else {
            return Err("Missing required string parameter 'text'".to_string());
        };

        let clear_first = arg_bool(args, "clear_first", false);
        let submit = arg_bool(args, "submit", false);
        let dry_run = arg_bool(args, "dry_run", false);
        let device = arg_str(args, "device");
        let display_id = arg_i64(args, "display_id")?;

        let has_target = [
            "element_id",
            "role",
            "label",
            "label_contains",
            "identifier",
            "value_contains",
        ]
        .iter()
        .any(|k| args.get(*k).is_some_and(|v| !v.is_null()));

        let mut clicked_element: Value = Value::Null;
        let mut commands: Vec<String> = Vec::new();

        if has_target {
            let mut click_args = Map::new();
            for k in [
                "element_id",
                "role",
                "label",
                "label_contains",
                "identifier",
                "value_contains",
                "mode",
                "display_id",
                "refresh",
                "device",
                "dry_run",
            ] {
                if let Some(v) = args.get(k) {
                    click_args.insert(k.to_string(), v.clone());
                }
            }
            let click_res = self.tool_click_element(&click_args)?;
            clicked_element = click_res.get("element").cloned().unwrap_or(Value::Null);
            if let Some(sent) = click_res.get("commands_sent").and_then(Value::as_array) {
                for item in sent {
                    if let Some(s) = item.as_str() {
                        commands.push(s.to_string());
                    }
                }
            }
        }

        let mut key_lines: Vec<String> = Vec::new();
        if clear_first {
            key_lines.push(format!("key down {HID_LEFT_GUI}"));
            key_lines.push("key down 4".to_string());
            key_lines.push("key up 4".to_string());
            key_lines.push(format!("key up {HID_LEFT_GUI}"));
            key_lines.push(format!("key down {HID_BACKSPACE}"));
            key_lines.push(format!("key up {HID_BACKSPACE}"));
        }

        for ch in text.chars() {
            if let Some((usage, need_shift)) = usb_hid_ascii(ch) {
                if need_shift {
                    key_lines.push(format!("key down {HID_LEFT_SHIFT}"));
                }
                key_lines.push(format!("key down {usage}"));
                key_lines.push(format!("key up {usage}"));
                if need_shift {
                    key_lines.push(format!("key up {HID_LEFT_SHIFT}"));
                }
            } else {
                key_lines.push(format!("text {ch}"));
            }
        }

        if submit {
            key_lines.push(format!("key down {HID_RETURN}"));
            key_lines.push(format!("key up {HID_RETURN}"));
        }
        let key_lines = prefix_display_commands(&key_lines, display_id);

        let sock_path = self.resolve_simhid_sock(device);
        let mut method = "simhid";
        if !dry_run {
            if is_unix_socket(&sock_path) {
                self.send_simhid_lines(&key_lines, device, Duration::from_secs(3))?;
            } else if let Some(x86sim) = which("x86sim") {
                method = "x86sim-type";
                let dev = self.device_slug(device);
                let proc = run_command_with_timeout(
                    &x86sim,
                    &[
                        "x86sim".to_string(),
                        "--phone".to_string(),
                        dev,
                        "type".to_string(),
                        text.to_string(),
                    ],
                    &[],
                    Duration::from_secs(15),
                )?;
                if proc.exit_code != 0 {
                    return Err(format!(
                        "x86sim type failed (rc={}): {}",
                        proc.exit_code,
                        proc.stderr.trim()
                    ));
                }
            } else {
                return Err(format!(
                    "simhid.sock not found at {sock_path} and x86sim type helper unavailable"
                ));
            }
        }

        commands.extend(key_lines);
        Ok(json!({
            "ok": true,
            "device": self.device_slug(device),
            "element": clicked_element,
            "text": text,
            "characters_sent": text.chars().count(),
            "clear_first": clear_first,
            "submit": submit,
            "method": method,
            "simhid_sock": sock_path,
            "commands_sent": commands,
            "dry_run": dry_run,
        }))
    }

    pub fn tool_wait_for_element(&mut self, args: &Map<String, Value>) -> Result<Value, String> {
        let state = arg_str(args, "state")
            .unwrap_or("present")
            .trim()
            .to_lowercase();
        if state != "present" && state != "absent" {
            return Err(format!(
                "Invalid state '{state}' (expected 'present' or 'absent')"
            ));
        }

        let timeout_ms = arg_i64(args, "timeout_ms")?.unwrap_or(5000).max(0) as u64;
        let interval_ms = arg_i64(args, "interval_ms")?.unwrap_or(200).max(10) as u64;
        let device = arg_str(args, "device");

        let start = Instant::now();
        let deadline = start + Duration::from_millis(timeout_ms);
        let mut attempts: u64 = 0;

        loop {
            attempts += 1;
            let last_snap = self.ensure_snapshot(true, device)?;
            let last_matches = filter_elements(
                &last_snap.elements,
                &FilterCriteria {
                    role: arg_str(args, "role"),
                    label: arg_str(args, "label"),
                    label_contains: arg_str(args, "label_contains"),
                    identifier: arg_str(args, "identifier"),
                    value_contains: arg_str(args, "value_contains"),
                    interactive_only: arg_bool(args, "interactive_only", false),
                    case_sensitive: arg_bool(args, "case_sensitive", false),
                    ..Default::default()
                },
            );

            let satisfied = if state == "present" {
                !last_matches.is_empty()
            } else {
                last_matches.is_empty()
            };
            let elapsed_ms = start.elapsed().as_millis() as u64;
            if satisfied {
                return Ok(json!({
                    "ok": true,
                    "matched": true,
                    "timed_out": false,
                    "state": state,
                    "attempts": attempts,
                    "elapsed_ms": elapsed_ms,
                    "snapshot_id": last_snap.snapshot_id,
                    "count": last_matches.len(),
                    "elements": last_matches,
                }));
            }

            let now = Instant::now();
            if now >= deadline {
                return Ok(json!({
                    "ok": false,
                    "matched": false,
                    "timed_out": true,
                    "state": state,
                    "attempts": attempts,
                    "elapsed_ms": elapsed_ms,
                    "snapshot_id": last_snap.snapshot_id,
                    "count": last_matches.len(),
                    "elements": last_matches,
                }));
            }
            let remaining = deadline.saturating_duration_since(now);
            let sleep_dur = remaining.min(Duration::from_millis(interval_ms));
            if !sleep_dur.is_zero() {
                thread::sleep(sleep_dur);
            }
        }
    }

    pub fn tool_diff_tree(&mut self, args: &Map<String, Value>) -> Result<Value, String> {
        let device = arg_str(args, "device");
        if let (Some(Value::Array(before_inline)), Some(Value::Array(after_inline))) =
            (args.get("before_elements"), args.get("after_elements"))
        {
            let mut out = diff_ax_elements(before_inline, after_inline);
            out.insert("ok".to_string(), Value::Bool(true));
            out.insert(
                "from_snapshot_id".to_string(),
                Value::String("inline-before".to_string()),
            );
            out.insert(
                "to_snapshot_id".to_string(),
                Value::String("inline-after".to_string()),
            );
            return Ok(Value::Object(out));
        }

        let from_id = arg_str(args, "from_snapshot_id");
        let to_id = arg_str(args, "to_snapshot_id");
        let refresh_arg = args.get("refresh").and_then(Value::as_bool);

        let snap_a = if let Some(fid) = from_id {
            self.snapshot_map
                .get(fid)
                .cloned()
                .ok_or_else(|| format!("Unknown from_snapshot_id '{fid}'"))?
        } else if self.snapshots.len() >= 2 && refresh_arg != Some(true) {
            self.snapshots[self.snapshots.len() - 2].clone()
        } else if let Some(last) = self.snapshots.back() {
            last.clone()
        } else {
            self.ensure_snapshot(true, device)?
        };

        let snap_b = if let Some(tid) = to_id {
            self.snapshot_map
                .get(tid)
                .cloned()
                .ok_or_else(|| format!("Unknown to_snapshot_id '{tid}'"))?
        } else {
            let need_refresh = match refresh_arg {
                Some(r) => r,
                None => self
                    .snapshots
                    .back()
                    .is_some_and(|last| last.snapshot_id == snap_a.snapshot_id),
            };
            if need_refresh {
                self.ensure_snapshot(true, device)?
            } else {
                self.snapshots
                    .back()
                    .cloned()
                    .ok_or_else(|| "No snapshot available".to_string())?
            }
        };

        let mut out = diff_ax_elements(&snap_a.elements, &snap_b.elements);
        out.insert("ok".to_string(), Value::Bool(true));
        out.insert(
            "from_snapshot_id".to_string(),
            Value::String(snap_a.snapshot_id),
        );
        out.insert(
            "to_snapshot_id".to_string(),
            Value::String(snap_b.snapshot_id),
        );
        Ok(Value::Object(out))
    }
}
