// SPDX-License-Identifier: GPL-3.0-or-later

//! Unix socket NDJSON RPC handlers and dispatch for `onix-iosd`.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::core::{
    PoolAllocationAction, PoolSlot, PortalSettings, build_portal_cmd_for_key,
    classify_curtain_state, classify_device_dir_entry, compute_pool_allocation,
    default_app_id_for, normalize_dev_slug, normalize_theme_request, parse_linux_dirs_value,
    parse_portal_accent_color, parse_portal_color_scheme, parse_portal_contrast,
    plan_theme_transition, resolve_media_hid_commands, validate_biometric_action,
    validate_location_coords, validate_push_payload,
};
use crate::daemon::{
    OnixIosDaemon, WindowEntry, activation_token_file_for, device_dir_for, ensure_safe_symlink,
    expand_tilde, frontmost_file_for, home_dir, is_pid_alive, normalize_lexical,
    run_command_with_timeout, send_sigusr1, unix_now_secs, write_atomic_text,
};

pub(crate) fn req_str(req: &Map<String, Value>, key: &str) -> String {
    match req.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

pub(crate) fn req_opt_trimmed(req: &Map<String, Value>, key: &str) -> Option<String> {
    let s = req_str(req, key);
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn req_bool(req: &Map<String, Value>, key: &str, default: bool) -> bool {
    match req.get(key) {
        None | Some(Value::Null) => default,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().is_some_and(|v| v != 0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn parse_pid_value(val: &Value) -> Result<i32, String> {
    if val.is_boolean() || val.is_null() {
        return Err(format!("invalid pid: {val}"));
    }
    let parsed = match val {
        Value::Number(n) => n.as_i64().and_then(|v| i32::try_from(v).ok()),
        Value::String(s) => s.trim().parse::<i32>().ok(),
        _ => None,
    };
    parsed.ok_or_else(|| format!("invalid pid: {val}"))
}

impl OnixIosDaemon {
    pub fn cmd_status(&self) -> Value {
        let fm_path = frontmost_file_for(&self.cfg.dev_slug);
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let slots: Vec<PoolSlot> = st.pool_slots.values().cloned().collect();
        let mut stats_val = serde_json::to_value(&st.stats).unwrap_or_else(|_| json!({}));
        let uptime = ((unix_now_secs() - self.started_at) * 1000.0).round() / 1000.0;
        if let Some(obj) = stats_val.as_object_mut() {
            obj.insert("uptime_secs".to_string(), json!(uptime));
        }
        let fm_bundle = st
            .frontmost_state
            .get(&self.cfg.dev_slug)
            .map(|e| e.bundle_id.clone())
            .unwrap_or_else(|| "com.apple.springboard".to_string());
        let warm_ready =
            st.warm_ready || Path::new(&self.dev_dir).join("data/simhid.sock").exists();

        json!({
            "ok": true,
            "running": !self.is_stopping(),
            "pid": std::process::id(),
            "socket": self.cfg.socket_path,
            "device": self.cfg.dev_slug,
            "device_dir": self.dev_dir,
            "model": self.cfg.model,
            "preset": self.cfg.preset,
            "shared_dir": self.cfg.shared_dir,
            "linux_dirs": self.cfg.linux_dirs,
            "idle_throttle_ms": self.cfg.ring_idle_ms,
            "warm_ready": warm_ready,
            "frontmost_file": fm_path,
            "frontmost": fm_bundle,
            "theme": st.current_theme,
            "contrast": st.current_contrast,
            "accent_rgb": st.current_accent_rgb,
            "auto_open_outbox": self.cfg.auto_open_outbox,
            "features": {
                "theme_sync": self.cfg.theme_sync_enabled,
                "clipboard_sync": self.cfg.clipboard_sync_enabled,
                "notifications": self.cfg.notifications_enabled,
                "outbox_watch": self.cfg.outbox_watch_enabled,
                "auto_open_outbox": self.cfg.auto_open_outbox,
                "frontmost_poll": self.cfg.frontmost_poll_enabled,
            },
            "windows": st.windows.len(),
            "outbox_events_count": st.outbox_events.len(),
            "pool": {
                "size": self.cfg.pool_size,
                "slots": slots,
            },
            "stats": stats_val,
        })
    }

    pub fn cmd_frontmost(&self, req: &Map<String, Value>) -> Value {
        let dev_raw = req_opt_trimmed(req, "device").unwrap_or_else(|| self.cfg.dev_slug.clone());
        let dev = normalize_dev_slug(&dev_raw);
        let entry = self.ensure_frontmost_entry(&dev);
        let curtain = classify_curtain_state(Some(&entry.bundle_id));
        json!({
            "ok": true,
            "device": dev,
            "bundle_id": curtain.bundle_id,
            "is_springboard": curtain.is_springboard,
            "curtain_active": curtain.curtain_active,
            "frontmost_file": entry.frontmost_file,
            "updated_at": entry.updated_at,
        })
    }

    pub fn cmd_set_frontmost(&self, req: &Map<String, Value>) -> Value {
        let dev_raw = req_opt_trimmed(req, "device").unwrap_or_else(|| self.cfg.dev_slug.clone());
        let dev = normalize_dev_slug(&dev_raw);
        let bundle_id = if req.contains_key("bundle_id") {
            req_str(req, "bundle_id")
        } else if req.contains_key("app") {
            req_str(req, "app")
        } else if req.contains_key("bundle") {
            req_str(req, "bundle")
        } else {
            return json!({
                "ok": false,
                "error": "set-frontmost requires 'bundle_id'",
                "device": dev,
            });
        };
        match self.write_frontmost(&dev, &bundle_id, "rpc") {
            Ok(resp) => resp,
            Err(exc) => json!({
                "ok": false,
                "error": format!("failed writing frontmost file: {exc}"),
                "device": dev,
                "bundle_id": bundle_id,
            }),
        }
    }

    pub fn cmd_acquire(&self, req: &Map<String, Value>) -> Value {
        let app = req_str(req, "app").trim().to_string();
        let isolated = req_bool(req, "isolated", false);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.stats.acquires += 1;

        let plan = compute_pool_allocation(
            &self.cfg.dev_slug,
            &self.dev_dir,
            &st.pool_slots,
            &app,
            isolated,
        );

        match plan.action {
            PoolAllocationAction::ReusePrimary => json!({
                "ok": true,
                "device": plan.device,
                "device_dir": plan.device_dir,
                "isolated": false,
                "reflinked": false,
                "reused": true,
                "app": plan.app,
            }),
            PoolAllocationAction::ReusePooled => {
                let slot_dev = plan.device.clone();
                if let Some(info) = st.pool_slots.get_mut(&slot_dev) {
                    info.state = "in_use".to_string();
                    info.app = plan.app.clone();
                    info.acquired_at = Some(unix_now_secs());
                    return json!({
                        "ok": true,
                        "device": slot_dev,
                        "device_dir": info.device_dir,
                        "isolated": true,
                        "reflinked": false,
                        "pooled": true,
                        "reused": true,
                        "preset": info.preset,
                        "app": plan.app,
                    });
                }
                json!({
                    "ok": false,
                    "error": "pooled slot disappeared unexpectedly",
                    "device": slot_dev,
                })
            }
            PoolAllocationAction::CloneIsolated => {
                let slot_dev = plan.device;
                let preset = plan.preset.unwrap_or_else(|| "minimal".to_string());
                // Reserve the slot and drop `self.state` before running `cp -a --reflink=auto`
                // so concurrent RPC requests are never stalled on disk I/O.
                st.pool_slots.insert(
                    slot_dev.clone(),
                    PoolSlot {
                        device: slot_dev.clone(),
                        device_dir: String::new(),
                        state: "cloning".to_string(),
                        pooled: false,
                        isolated: true,
                        app: plan.app.clone(),
                        preset: preset.clone(),
                        reflinked: false,
                        acquired_at: Some(unix_now_secs()),
                        released_at: None,
                    },
                );
                drop(st);

                match self.clone_cow_device(&slot_dev, &preset) {
                    Ok((dst, reflinked)) => {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.pool_slots.insert(
                            slot_dev.clone(),
                            PoolSlot {
                                device: slot_dev.clone(),
                                device_dir: dst.clone(),
                                state: "in_use".to_string(),
                                pooled: false,
                                isolated: true,
                                app: plan.app.clone(),
                                preset: preset.clone(),
                                reflinked,
                                acquired_at: Some(unix_now_secs()),
                                released_at: None,
                            },
                        );
                        json!({
                            "ok": true,
                            "device": slot_dev,
                            "device_dir": dst,
                            "isolated": true,
                            "reflinked": reflinked,
                            "pooled": false,
                            "preset": preset,
                            "app": plan.app,
                        })
                    }
                    Err(exc) => {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.pool_slots.remove(&slot_dev);
                        json!({
                            "ok": false,
                            "error": exc,
                            "device": slot_dev,
                            "isolated": true,
                            "reflinked": false,
                        })
                    }
                }
            }
        }
    }

    pub fn cmd_release(&self, req: &Map<String, Value>) -> Value {
        let Some(raw_dev) = req_opt_trimmed(req, "device") else {
            return json!({"ok": false, "error": "release requires 'device'"});
        };
        let dev = normalize_dev_slug(&raw_dev);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.stats.releases += 1;
        if let Some(slot) = st.pool_slots.get_mut(&dev) {
            slot.state = "idle".to_string();
            slot.app = None;
            slot.released_at = Some(unix_now_secs());
            return json!({
                "ok": true,
                "device": dev,
                "state": "idle",
                "released": true,
            });
        }
        if dev == self.cfg.dev_slug {
            return json!({
                "ok": true,
                "device": dev,
                "state": "primary",
                "released": true,
            });
        }
        json!({
            "ok": true,
            "device": dev,
            "state": "untracked",
            "released": false,
        })
    }

    fn run_portal_key(&self, key: &str) -> (bool, String) {
        let Some(cmd) =
            build_portal_cmd_for_key(self.cfg.portal_cmd.as_deref(), &self.cfg.gdbus_bin, key)
        else {
            return (false, String::new());
        };
        let Some((prog, args)) = cmd.split_first() else {
            return (false, String::new());
        };
        match run_command_with_timeout(prog, args, None, None, Duration::from_secs(5)) {
            Ok(out) if out.status_code == 0 => (true, out.stdout_lossy().trim().to_string()),
            Ok(out) => {
                let err = out.stderr_lossy();
                let msg = if !err.trim().is_empty() {
                    err.trim().to_string()
                } else {
                    out.stdout_lossy().trim().to_string()
                };
                (false, msg)
            }
            Err(e) => (false, e),
        }
    }

    pub fn query_portal_settings(&self) -> PortalSettings {
        let (ok_t, raw_t) = self.run_portal_key("color-scheme");
        let theme = if ok_t {
            parse_portal_color_scheme(&raw_t)
        } else {
            None
        };
        let mut portal_available = theme.is_some();

        let mut contrast = "normal".to_string();
        let mut contrast_available = false;
        let (ok_c, raw_c) = self.run_portal_key("contrast");
        if ok_c && let Some(parsed_c) = parse_portal_contrast(&raw_c) {
            contrast = parsed_c;
            contrast_available = true;
            portal_available = true;
        }

        let mut accent_rgb = None;
        let (ok_a, raw_a) = self.run_portal_key("accent-color");
        if ok_a && let Some(parsed_a) = parse_portal_accent_color(&raw_a) {
            accent_rgb = Some(parsed_a);
            portal_available = true;
        }

        PortalSettings {
            theme,
            theme_raw: raw_t,
            contrast,
            contrast_available,
            accent_rgb,
            portal_available,
        }
    }

    pub fn cmd_sync_theme(&self, req: &Map<String, Value>) -> Value {
        let parsed = match normalize_theme_request(req) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": e}),
        };

        let _theme_guard = self.theme_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.theme_syncs += 1;
        }

        let portal_info = if parsed.theme == "auto"
            || matches!(parsed.contrast.as_deref(), None | Some("auto"))
            || parsed.accent_rgb.is_none()
        {
            self.query_portal_settings()
        } else {
            PortalSettings::default()
        };

        let (prev_theme, prev_contrast, prev_accent) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                st.current_theme.clone(),
                st.current_contrast.clone(),
                st.current_accent_rgb,
            )
        };

        let plan = plan_theme_transition(
            &parsed.theme,
            parsed.contrast.as_deref(),
            parsed.accent_rgb.as_ref(),
            prev_theme.as_deref(),
            &prev_contrast,
            prev_accent,
            &portal_info,
        );

        if plan.fallback {
            return json!({
                "ok": true,
                "theme": plan.theme,
                "previous_theme": prev_theme,
                "contrast": prev_contrast,
                "previous_contrast": prev_contrast,
                "accent_rgb": prev_accent,
                "previous_accent_rgb": prev_accent,
                "changed": false,
                "applied": false,
                "portal_available": false,
                "fallback": true,
            });
        }

        if !plan.changed {
            return json!({
                "ok": true,
                "theme": plan.theme,
                "previous_theme": prev_theme,
                "contrast": plan.contrast,
                "previous_contrast": prev_contrast,
                "accent_rgb": plan.accent_rgb,
                "previous_accent_rgb": prev_accent,
                "changed": false,
                "applied": false,
                "portal_available": plan.portal_available,
            });
        }

        let mut applied = false;
        if plan.theme_changed {
            match self.run_x86sim(
                &["--phone", &self.cfg.dev_slug, "ui", "appearance", &plan.theme],
                None,
                Duration::from_secs(15),
                None,
            ) {
                Ok(out) if out.status_code == 0 => {
                    applied = true;
                }
                Ok(out) => {
                    let err_txt = out.stderr_lossy();
                    let err_msg = if !err_txt.trim().is_empty() {
                        err_txt.trim().to_string()
                    } else {
                        out.stdout_lossy().trim().to_string()
                    };
                    return json!({
                        "ok": false,
                        "error": format!("x86sim ui appearance exited {}: {err_msg}", out.status_code),
                        "theme": prev_theme,
                        "desired_theme": plan.theme,
                        "contrast": prev_contrast,
                        "accent_rgb": prev_accent,
                    });
                }
                Err(exc) => {
                    return json!({
                        "ok": false,
                        "error": format!("x86sim ui appearance failed: {exc}"),
                        "theme": prev_theme,
                        "desired_theme": plan.theme,
                        "contrast": prev_contrast,
                        "accent_rgb": prev_accent,
                    });
                }
            }
        }

        let mut contrast_applied = false;
        if plan.contrast_changed && plan.contrast_should_apply {
            let mode = if plan.contrast == "high" {
                "enabled"
            } else {
                "disabled"
            };
            if let Ok(rc) = self.run_x86sim(
                &["--phone", &self.cfg.dev_slug, "ui", "increase_contrast", mode],
                None,
                Duration::from_secs(10),
                None,
            ) && rc.status_code == 0
            {
                contrast_applied = true;
                applied = true;
            }
        }

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.current_theme = Some(plan.theme.clone());
            st.current_contrast = plan.contrast.clone();
            st.current_accent_rgb = plan.accent_rgb;
            st.stats.theme_changes += 1;
        }

        json!({
            "ok": true,
            "theme": plan.theme,
            "previous_theme": prev_theme,
            "contrast": plan.contrast,
            "previous_contrast": prev_contrast,
            "contrast_applied": contrast_applied,
            "accent_rgb": plan.accent_rgb,
            "previous_accent_rgb": prev_accent,
            "changed": true,
            "applied": applied,
            "portal_available": plan.portal_available,
        })
    }

    pub fn cmd_sync_shared_dir(&self, req: &Map<String, Value>) -> Value {
        let dev_raw = req_opt_trimmed(req, "device").unwrap_or_else(|| self.cfg.dev_slug.clone());
        let dev = normalize_dev_slug(&dev_raw);
        let dev_dir = device_dir_for(&self.data_root, &dev);
        let shared_raw =
            req_opt_trimmed(req, "shared_dir").unwrap_or_else(|| self.cfg.shared_dir.clone());
        let shared_dir = expand_tilde(&shared_raw);
        if let Err(e) = fs::create_dir_all(&shared_dir) {
            return json!({"ok": false, "error": format!("failed creating shared_dir: {e}")});
        }

        let linux_dirs = if let Some(val) = req.get("linux_dirs")
            && !val.is_null()
        {
            parse_linux_dirs_value(Some(val))
        } else {
            self.cfg.linux_dirs.clone()
        };
        let home = home_dir();

        let mut links: Vec<Value> = Vec::new();
        let mut linux_dir_links: Vec<Value> = Vec::new();

        let downloads_link = PathBuf::from(&dev_dir).join("data/Media/Downloads/Linux-Files");
        if let Ok(entry) = ensure_safe_symlink(&downloads_link.to_string_lossy(), &shared_dir) {
            links.push(Value::Object(entry));
        }

        let app_group_root = PathBuf::from(&dev_dir).join("data/Containers/Shared/AppGroup");
        if let Ok(entries) = fs::read_dir(&app_group_root) {
            let mut fp_dirs: Vec<PathBuf> = entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name();
                    if name.to_string_lossy().starts_with('.') {
                        return None;
                    }
                    let fp = e.path().join("File Provider Storage");
                    fp.is_dir().then_some(fp)
                })
                .collect();
            fp_dirs.sort();

            for fp_dir in fp_dirs {
                let fp_link = fp_dir.join("Linux-Files");
                if let Ok(entry) = ensure_safe_symlink(&fp_link.to_string_lossy(), &shared_dir) {
                    links.push(Value::Object(entry));
                }
                for dname in &linux_dirs {
                    let src_str = if Path::new(dname).is_absolute() || dname.starts_with('~') {
                        expand_tilde(dname)
                    } else {
                        PathBuf::from(&home)
                            .join(dname)
                            .to_string_lossy()
                            .into_owned()
                    };
                    let src_path = Path::new(&src_str);
                    if !src_path.is_dir() {
                        continue;
                    }
                    let norm = normalize_lexical(src_path);
                    let Some(link_name) = norm.file_name().map(|n| n.to_string_lossy().into_owned())
                    else {
                        continue;
                    };
                    if link_name.is_empty() || link_name == "Linux-Files" {
                        continue;
                    }
                    let dst_link = fp_dir.join(&link_name);
                    if let Ok(mut entry) =
                        ensure_safe_symlink(&dst_link.to_string_lossy(), &src_str)
                    {
                        entry.insert("name".to_string(), json!(link_name));
                        let v = Value::Object(entry);
                        links.push(v.clone());
                        linux_dir_links.push(v);
                    }
                }
            }
        }

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.shared_dir_syncs += 1;
        }
        let count = links.len();
        json!({
            "ok": true,
            "device": dev,
            "shared_dir": shared_dir,
            "linux_dirs": linux_dirs,
            "links": links,
            "linux_dir_links": linux_dir_links,
            "count": count,
        })
    }

    fn is_device_running(&self, dev_slug: &str, dev_dir: &str) -> bool {
        let simhid_sock = PathBuf::from(dev_dir).join("data/simhid.sock");
        if simhid_sock.exists()
            && let Ok(stream) = UnixStream::connect(&simhid_sock)
        {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            return true;
        }
        self.run_x86sim(&["--phone", dev_slug, "ps"], None, Duration::from_secs(5), None)
            .is_ok_and(|r| r.status_code == 0)
    }

    pub fn cmd_biometric(&self, req: &Map<String, Value>) -> Value {
        let raw_action = req_opt_trimmed(req, "action");
        let (action, cmd_line) = match validate_biometric_action(raw_action.as_deref()) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": e}),
        };
        let dev_raw = req_opt_trimmed(req, "device").unwrap_or_else(|| self.cfg.dev_slug.clone());
        let dev = normalize_dev_slug(&dev_raw);
        let dev_dir = device_dir_for(&self.data_root, &dev);
        let sock_path = PathBuf::from(&dev_dir).join("data/simhid.sock");
        let sock_str = sock_path.to_string_lossy().into_owned();
        if !sock_path.exists() {
            return json!({
                "ok": false,
                "error": format!("simhid.sock not found for device '{dev}': {sock_str}"),
                "device": dev,
                "action": action,
                "socket": sock_str,
            });
        }
        if let Err(exc) = send_simhid_payload(&sock_path, &format!("{cmd_line}\n")) {
            return json!({
                "ok": false,
                "error": format!("failed writing to simhid.sock: {exc}"),
                "device": dev,
                "action": action,
                "socket": sock_str,
            });
        }
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.biometrics += 1;
        }
        json!({
            "ok": true,
            "device": dev,
            "action": action,
            "sensor": "face",
            "command": cmd_line,
            "socket": sock_str,
        })
    }

    pub fn cmd_location(&self, req: &Map<String, Value>) -> Value {
        let dev_raw = req_opt_trimmed(req, "device").unwrap_or_else(|| self.cfg.dev_slug.clone());
        let dev = normalize_dev_slug(&dev_raw);
        if req_bool(req, "clear", false) {
            return match self.run_x86sim(
                &["--phone", &dev, "location", "clear"],
                None,
                Duration::from_secs(15),
                None,
            ) {
                Ok(out) if out.status_code == 0 => {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.stats.locations += 1;
                    json!({"ok": true, "device": dev, "cleared": true})
                }
                Ok(out) => {
                    let e_txt = out.stderr_lossy();
                    let err_msg = if !e_txt.trim().is_empty() {
                        e_txt.trim().to_string()
                    } else {
                        out.stdout_lossy().trim().to_string()
                    };
                    json!({
                        "ok": false,
                        "error": format!("x86sim location clear exited {}: {err_msg}", out.status_code),
                        "device": dev,
                        "cleared": false,
                    })
                }
                Err(exc) => json!({
                    "ok": false,
                    "error": format!("x86sim location clear failed: {exc}"),
                    "device": dev,
                    "cleared": false,
                }),
            };
        }

        let (lat, lon, coords) = match validate_location_coords(req.get("lat"), req.get("lon")) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": e, "device": dev}),
        };

        match self.run_x86sim(
            &["--phone", &dev, "location", "set", &coords],
            None,
            Duration::from_secs(15),
            None,
        ) {
            Ok(out) if out.status_code == 0 => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.stats.locations += 1;
                json!({
                    "ok": true,
                    "device": dev,
                    "cleared": false,
                    "lat": lat,
                    "lon": lon,
                    "coordinates": coords,
                })
            }
            Ok(out) => {
                let e_txt = out.stderr_lossy();
                let err_msg = if !e_txt.trim().is_empty() {
                    e_txt.trim().to_string()
                } else {
                    out.stdout_lossy().trim().to_string()
                };
                json!({
                    "ok": false,
                    "error": format!("x86sim location set exited {}: {err_msg}", out.status_code),
                    "device": dev,
                    "lat": lat,
                    "lon": lon,
                })
            }
            Err(exc) => json!({
                "ok": false,
                "error": format!("x86sim location set failed: {exc}"),
                "device": dev,
                "lat": lat,
                "lon": lon,
            }),
        }
    }

    pub fn cmd_push(&self, req: &Map<String, Value>) -> Value {
        let dev_raw = req_opt_trimmed(req, "device").unwrap_or_else(|| self.cfg.dev_slug.clone());
        let dev = normalize_dev_slug(&dev_raw);
        let app = req_str(req, "app").trim().to_string();
        let title = req_str(req, "title").trim().to_string();
        let body = req_str(req, "body");
        let payload =
            match validate_push_payload(Some(&app), Some(&title), Some(&body), req.get("badge")) {
                Ok(p) => p,
                Err(e) => {
                    let mut resp = Map::new();
                    resp.insert("ok".to_string(), json!(false));
                    resp.insert("error".to_string(), json!(e));
                    resp.insert("device".to_string(), json!(dev));
                    if !app.is_empty() {
                        resp.insert("app".to_string(), json!(app));
                    }
                    return Value::Object(resp);
                }
            };

        let mut payload_wire = match serde_json::to_string(&payload) {
            Ok(s) => s,
            Err(e) => {
                return json!({"ok": false, "error": e.to_string(), "device": dev, "app": app});
            }
        };
        payload_wire.push('\n');

        match self.run_x86sim(
            &["--phone", &dev, "push", &app, "-"],
            Some(payload_wire.as_bytes()),
            Duration::from_secs(15),
            None,
        ) {
            Ok(out) if out.status_code == 0 => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.stats.pushes += 1;
                json!({
                    "ok": true,
                    "device": dev,
                    "app": app,
                    "title": title,
                    "body": body,
                    "payload": payload,
                    "delivered": true,
                })
            }
            Ok(out) => {
                let e_txt = out.stderr_lossy();
                let err_msg = if !e_txt.trim().is_empty() {
                    e_txt.trim().to_string()
                } else {
                    out.stdout_lossy().trim().to_string()
                };
                json!({
                    "ok": false,
                    "error": format!("x86sim push exited {}: {err_msg}", out.status_code),
                    "device": dev,
                    "app": app,
                })
            }
            Err(exc) => json!({
                "ok": false,
                "error": format!("x86sim push failed: {exc}"),
                "device": dev,
                "app": app,
            }),
        }
    }

    pub fn cmd_profiles(&self) -> Value {
        let var_dir = PathBuf::from(&self.data_root).join("var");
        let pool_snapshot: BTreeMap<String, PoolSlot> = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.pool_slots.clone()
        };

        let mut profile_slugs: BTreeMap<String, String> = BTreeMap::new();
        let mut pool_slugs: BTreeMap<String, String> = BTreeMap::new();

        if let Ok(entries) = fs::read_dir(&var_dir) {
            let mut dir_entries: Vec<(String, PathBuf)> = entries
                .flatten()
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .collect();
            dir_entries.sort_by(|a, b| a.0.cmp(&b.0));

            for (name, full) in dir_entries {
                if !full.is_dir() {
                    continue;
                }
                let Some((kind, slug)) = classify_device_dir_entry(&name) else {
                    continue;
                };
                let full_str = full.to_string_lossy().into_owned();
                if kind == "profile" {
                    profile_slugs.insert(slug, full_str);
                } else {
                    pool_slugs.insert(slug, full_str);
                }
            }
        }

        for (slug, info) in &pool_snapshot {
            let target_dir = if info.device_dir.is_empty() {
                device_dir_for(&self.data_root, slug)
            } else {
                info.device_dir.clone()
            };
            if slug.starts_with("profile-") {
                profile_slugs.entry(slug.clone()).or_insert(target_dir);
            } else {
                pool_slugs.entry(slug.clone()).or_insert(target_dir);
            }
        }

        let mut profiles_list: Vec<Value> = Vec::new();
        for (slug, dev_dir) in &profile_slugs {
            let running = self.is_device_running(slug, dev_dir);
            let profile_name = slug.strip_prefix("profile-").unwrap_or(slug);
            let has_simhid = Path::new(dev_dir).join("data/simhid.sock").exists();
            profiles_list.push(json!({
                "device": slug,
                "profile": profile_name,
                "kind": "profile",
                "device_dir": dev_dir,
                "running": running,
                "state": if running { "running" } else { "stopped" },
                "has_simhid_sock": has_simhid,
            }));
        }

        let mut pool_list: Vec<Value> = Vec::new();
        for (slug, dev_dir) in &pool_slugs {
            let info = pool_snapshot.get(slug);
            let running = self.is_device_running(slug, dev_dir);
            let state_str = match info {
                Some(i) => i.state.as_str(),
                None if running => "running",
                None => "idle",
            };
            let pooled = info.map_or_else(|| slug.starts_with("pool-"), |i| i.pooled);
            let app = info.and_then(|i| i.app.clone());
            let has_simhid = Path::new(dev_dir).join("data/simhid.sock").exists();
            pool_list.push(json!({
                "device": slug,
                "kind": "pool",
                "device_dir": dev_dir,
                "running": running,
                "state": state_str,
                "pooled": pooled,
                "app": app,
                "has_simhid_sock": has_simhid,
            }));
        }

        let mut devices = profiles_list.clone();
        devices.extend(pool_list.iter().cloned());
        let count = devices.len();
        json!({
            "ok": true,
            "data_root": self.data_root,
            "primary_device": self.cfg.dev_slug,
            "profiles": profiles_list,
            "pool_devices": pool_list,
            "devices": devices,
            "count": count,
        })
    }

    pub fn cmd_register_window(&self, req: &Map<String, Value>) -> Value {
        let Some(app) = req_opt_trimmed(req, "app") else {
            return json!({"ok": false, "error": "register-window requires non-empty 'app'"});
        };
        let Some(raw_pid) = req.get("pid") else {
            return json!({"ok": false, "error": "register-window requires integer 'pid'", "app": app});
        };
        if raw_pid.is_null() || raw_pid.is_boolean() {
            return json!({"ok": false, "error": "register-window requires integer 'pid'", "app": app});
        }
        let pid = match parse_pid_value(raw_pid) {
            Ok(p) => p,
            Err(e) => return json!({"ok": false, "error": e, "app": app}),
        };
        if pid <= 0 {
            return json!({"ok": false, "error": format!("pid must be positive: {pid}"), "app": app});
        }
        let dev_raw = req_opt_trimmed(req, "device").unwrap_or_else(|| self.cfg.dev_slug.clone());
        let device = normalize_dev_slug(&dev_raw);
        let title = req_opt_trimmed(req, "title").unwrap_or_else(|| app.clone());
        let app_id = req_opt_trimmed(req, "app_id").unwrap_or_else(|| default_app_id_for(&app));
        let activation_token = req_opt_trimmed(req, "activation_token");
        let frontmost_file =
            req_opt_trimmed(req, "frontmost_file").unwrap_or_else(|| frontmost_file_for(&device));
        let token_file = activation_token_file_for(&app);

        let entry = WindowEntry {
            app: app.clone(),
            app_id: app_id.clone(),
            pid,
            device: device.clone(),
            title: title.clone(),
            activation_token: activation_token.clone(),
            activation_token_file: token_file.clone(),
            frontmost_file: frontmost_file.clone(),
            registered_at: unix_now_secs(),
        };
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.windows.insert(app.clone(), entry);
        }
        json!({
            "ok": true,
            "app": app,
            "app_id": app_id,
            "pid": pid,
            "device": device,
            "title": title,
            "activation_token": activation_token,
            "activation_token_file": token_file,
            "frontmost_file": frontmost_file,
            "registered": true,
        })
    }

    pub fn cmd_unregister_window(&self, req: &Map<String, Value>) -> Value {
        let app = req_opt_trimmed(req, "app");
        let target_pid = match req.get("pid") {
            None | Some(Value::Null) => None,
            Some(v) if v.is_boolean() => None,
            Some(v) => match parse_pid_value(v) {
                Ok(p) => Some(p),
                Err(e) => return json!({"ok": false, "error": e}),
            },
        };
        if app.is_none() && target_pid.is_none() {
            return json!({"ok": false, "error": "unregister-window requires 'app' or 'pid'"});
        }
        let mut removed = Vec::new();
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref a) = app {
                let should_remove = st
                    .windows
                    .get(a)
                    .is_some_and(|ex| target_pid.is_none() || Some(ex.pid) == target_pid);
                if should_remove {
                    st.windows.remove(a);
                    removed.push(a.clone());
                }
            } else if let Some(tp) = target_pid {
                let matches: Vec<String> = st
                    .windows
                    .iter()
                    .filter(|(_, v)| v.pid == tp)
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in matches {
                    st.windows.remove(&k);
                    removed.push(k);
                }
            }
        }
        let out_app = app.or_else(|| (removed.len() == 1).then(|| removed[0].clone()));
        let unregistered = !removed.is_empty();
        json!({
            "ok": true,
            "app": out_app,
            "removed": removed,
            "unregistered": unregistered,
        })
    }

    pub fn cmd_focus_window(&self, req: &Map<String, Value>) -> Value {
        let Some(app) = req_opt_trimmed(req, "app") else {
            return json!({"ok": false, "error": "focus-window requires non-empty 'app'", "signaled": false});
        };
        let req_token = req_opt_trimmed(req, "activation_token");

        let (matched_app, pid, device, app_id, frontmost_file, stored_token, token_file) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let found_key = if st.windows.contains_key(&app) {
                Some(app.clone())
            } else {
                st.windows
                    .iter()
                    .find(|(_, v)| v.app_id == app)
                    .map(|(k, _)| k.clone())
            };
            let Some(matched_key) = found_key else {
                return json!({
                    "ok": false,
                    "error": format!("no registered window for app '{app}'"),
                    "app": app,
                    "signaled": false,
                });
            };
            let entry = st.windows[&matched_key].clone();
            if !is_pid_alive(entry.pid) {
                st.windows.remove(&matched_key);
                return json!({
                    "ok": false,
                    "error": format!("window process {} for app '{matched_key}' is no longer running", entry.pid),
                    "app": matched_key,
                    "app_id": entry.app_id,
                    "pid": entry.pid,
                    "signaled": false,
                });
            }
            (
                matched_key,
                entry.pid,
                entry.device,
                entry.app_id,
                entry.frontmost_file,
                entry.activation_token,
                entry.activation_token_file,
            )
        };

        let effective_token = req_token.or(stored_token).or_else(|| {
            env::var("XDG_ACTIVATION_TOKEN")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

        let mut token_written = false;
        if let Some(ref tok) = effective_token {
            if let Err(exc) = write_atomic_text(&token_file, &format!("{tok}\n")) {
                return json!({
                    "ok": false,
                    "error": format!("failed writing activation token file {token_file}: {exc}"),
                    "app": matched_app,
                    "app_id": app_id,
                    "pid": pid,
                    "signaled": false,
                });
            }
            token_written = true;
        }

        if let Err(exc) = send_sigusr1(pid) {
            return json!({
                "ok": false,
                "error": format!("failed to signal pid {pid}: {exc}"),
                "app": matched_app,
                "app_id": app_id,
                "pid": pid,
                "signaled": false,
            });
        }

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.window_focuses += 1;
            if token_written {
                st.stats.xdg_activations += 1;
                if let Some(win) = st.windows.get_mut(&matched_app) {
                    win.activation_token = effective_token.clone();
                }
            }
        }

        json!({
            "ok": true,
            "app": matched_app,
            "app_id": app_id,
            "pid": pid,
            "device": device,
            "signal": "SIGUSR1",
            "signaled": true,
            "activation_method": if token_written { "xdg-activation" } else { "sigusr1" },
            "activation_token": effective_token,
            "activation_token_file": token_written.then_some(token_file),
            "token_written": token_written,
            "frontmost_file": frontmost_file,
        })
    }

    pub fn cmd_list_windows(&self) -> Value {
        let (items, pruned) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let dead: Vec<String> = st
                .windows
                .iter()
                .filter(|(_, info)| !is_pid_alive(info.pid))
                .map(|(k, _)| k.clone())
                .collect();
            let pruned = dead.len();
            for app in dead {
                st.windows.remove(&app);
            }
            (st.windows.values().cloned().collect::<Vec<WindowEntry>>(), pruned)
        };
        let count = items.len();
        json!({
            "ok": true,
            "windows": items,
            "count": count,
            "pruned": pruned,
        })
    }

    pub fn cmd_media(&self, req: &Map<String, Value>) -> Value {
        let raw_action = req_opt_trimmed(req, "action");
        let (action, commands) = match resolve_media_hid_commands(raw_action.as_deref()) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": e}),
        };
        let dev_raw = req_opt_trimmed(req, "device").unwrap_or_else(|| self.cfg.dev_slug.clone());
        let dev = normalize_dev_slug(&dev_raw);
        let dev_dir = device_dir_for(&self.data_root, &dev);
        let sock_path = PathBuf::from(&dev_dir).join("data/simhid.sock");
        let sock_str = sock_path.to_string_lossy().into_owned();
        if !sock_path.exists() {
            return json!({
                "ok": false,
                "error": format!("simhid.sock not found for device '{dev}': {sock_str}"),
                "device": dev,
                "action": action,
                "socket": sock_str,
            });
        }
        let mut payload = String::new();
        for line in &commands {
            payload.push_str(line);
            payload.push('\n');
        }
        if let Err(exc) = send_simhid_payload(&sock_path, &payload) {
            return json!({
                "ok": false,
                "error": format!("failed writing media command to simhid.sock: {exc}"),
                "device": dev,
                "action": action,
                "socket": sock_str,
            });
        }
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.media_commands += 1;
        }
        json!({
            "ok": true,
            "device": dev,
            "action": action,
            "commands": commands,
            "socket": sock_str,
        })
    }

    pub fn handle_request(self: &Arc<Self>, req: &Value) -> (Value, bool) {
        let Some(map) = req.as_object() else {
            return (
                json!({"ok": false, "error": "request must be a JSON object"}),
                false,
            );
        };
        let cmd = req_str(map, "cmd").trim().to_string();
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.requests += 1;
        }
        match cmd.as_str() {
            "status" => (self.cmd_status(), false),
            "acquire" => (self.cmd_acquire(map), false),
            "release" => (self.cmd_release(map), false),
            "sync-theme" => (self.cmd_sync_theme(map), false),
            "sync-shared-dir" => (self.cmd_sync_shared_dir(map), false),
            "notify" => (self.cmd_notify(map), false),
            "biometric" => (self.cmd_biometric(map), false),
            "location" => (self.cmd_location(map), false),
            "push" => (self.cmd_push(map), false),
            "profiles" => (self.cmd_profiles(), false),
            "scan-outbox" => (self.cmd_scan_outbox(Some(map)), false),
            "mark-inbound" => (self.cmd_mark_inbound(map), false),
            "register-window" => (self.cmd_register_window(map), false),
            "unregister-window" => (self.cmd_unregister_window(map), false),
            "focus-window" => (self.cmd_focus_window(map), false),
            "list-windows" => (self.cmd_list_windows(), false),
            "frontmost" => (self.cmd_frontmost(map), false),
            "set-frontmost" => (self.cmd_set_frontmost(map), false),
            "outbox-route" => (self.cmd_outbox_route(map), false),
            "media" => (self.cmd_media(map), false),
            "shutdown" => (json!({"ok": true, "shutting_down": true}), true),
            other => (
                json!({"ok": false, "error": format!("unknown command: '{other}'")}),
                false,
            ),
        }
    }

    pub fn handle_client(self: &Arc<Self>, stream: UnixStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        let Ok(mut writer) = stream.try_clone() else {
            return;
        };
        let reader = BufReader::new(stream);
        let mut should_shutdown = false;

        for line_res in reader.lines() {
            let Ok(raw_line) = line_res else {
                break;
            };
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let (resp, stop_now) = match serde_json::from_str::<Value>(line) {
                Ok(req) => self.handle_request(&req),
                Err(exc) => (
                    json!({"ok": false, "error": format!("invalid JSON: {exc}")}),
                    false,
                ),
            };
            if let Ok(mut out) = serde_json::to_string(&resp) {
                out.push('\n');
                if writer.write_all(out.as_bytes()).is_err() {
                    break;
                }
                let _ = writer.flush();
            }
            if stop_now {
                should_shutdown = true;
                break;
            }
        }

        if should_shutdown {
            self.request_stop();
        }
    }
}

fn send_simhid_payload(sock_path: &Path, payload: &str) -> Result<(), String> {
    let mut sock = UnixStream::connect(sock_path).map_err(|e| e.to_string())?;
    let _ = sock.set_write_timeout(Some(Duration::from_secs(5)));
    sock.write_all(payload.as_bytes())
        .map_err(|e| e.to_string())
}
