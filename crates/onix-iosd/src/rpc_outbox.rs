// SPDX-License-Identifier: GPL-3.0-or-later

//! Notification dispatch and Share Sheet outbox watcher/router RPCs for `onix-iosd`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::core::{
    OUTBOX_EVENTS_MAX, default_app_id_for, is_ignored_outbox_filename, normalize_dev_slug,
    parse_focus_action_output, should_retry_notify_without_actions, trim_bounded_tail,
};
use crate::daemon::{
    OnixIosDaemon, RunningChild, SpawnWaitResult, activation_token_file_for, device_dir_for,
    expand_tilde, extract_outbox_target, file_ino_and_size, finish_running_child, is_pid_alive,
    normalize_lexical, realpath_best_effort, resolve_app_icon, resolve_in_path,
    run_command_with_timeout, spawn_and_wait_brief, unix_now_secs,
};
use crate::rpc::{req_opt_trimmed, req_str};
use crate::watchers;

impl OnixIosDaemon {
    fn finish_focus_notify_async(
        self: Arc<Self>,
        running: RunningChild,
        app: String,
        activation_token: Option<String>,
    ) {
        if let Ok(out) = finish_running_child(running, Duration::from_secs(300))
            && out.status_code == 0
        {
            let (focused, out_token) = parse_focus_action_output(&out.stdout_lossy());
            if focused {
                let mut req = Map::new();
                req.insert("app".to_string(), json!(app));
                if let Some(tok) = out_token.or(activation_token) {
                    req.insert("activation_token".to_string(), json!(tok));
                }
                let _ = self.cmd_focus_window(&req);
            }
        }
    }

    pub fn dispatch_notification(
        self: &Arc<Self>,
        app: &str,
        title: &str,
        body: &str,
        activation_token: Option<&str>,
    ) -> Value {
        let icon_path = resolve_app_icon(app);
        let mut base_args = vec!["--app-name".to_string(), app.to_string()];
        if let Some(ref icon) = icon_path {
            base_args.push("--icon".to_string());
            base_args.push(icon.clone());
        }

        let (has_live_window, win_app_id, win_token, notify_supports_actions) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut live = false;
            let mut app_id = default_app_id_for(app);
            let mut tok = None;
            if let Some(entry) = st.windows.get(app)
                && is_pid_alive(entry.pid)
            {
                live = true;
                if !entry.app_id.is_empty() {
                    app_id = entry.app_id.clone();
                }
                tok = entry.activation_token.clone();
            }
            (live, app_id, tok, st.notify_supports_actions)
        };

        let effective_token = activation_token
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                win_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            });

        let mut use_focus_action = has_live_window && notify_supports_actions;
        let mut args = base_args.clone();
        if use_focus_action {
            args.push("--action=focus=Open App".to_string());
        }
        if title.starts_with('-') || body.starts_with('-') {
            args.push("--".to_string());
        }
        args.push(title.to_string());
        args.push(body.to_string());

        let mut ok = false;
        let mut err = String::new();
        let mut activation_res: Option<Value> = None;

        if use_focus_action {
            match spawn_and_wait_brief(
                &self.cfg.notify_bin,
                &args,
                Duration::from_millis(500),
                false,
                true,
            ) {
                Ok(SpawnWaitResult::Exited(out)) => {
                    if out.status_code == 0 {
                        ok = true;
                        let (focused, out_token) = parse_focus_action_output(&out.stdout_lossy());
                        if focused {
                            let mut focus_req = Map::new();
                            focus_req.insert("app".to_string(), json!(app));
                            if let Some(tok) = out_token.or(effective_token.clone()) {
                                focus_req.insert("activation_token".to_string(), json!(tok));
                            }
                            activation_res = Some(self.cmd_focus_window(&focus_req));
                        }
                    } else {
                        err = exit_error_message(&out);
                        if should_retry_notify_without_actions(&err) {
                            {
                                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                                st.notify_supports_actions = false;
                            }
                            use_focus_action = false;
                            let mut retry_args = base_args;
                            if title.starts_with('-') || body.starts_with('-') {
                                retry_args.push("--".to_string());
                            }
                            retry_args.push(title.to_string());
                            retry_args.push(body.to_string());
                            (ok, err) = self.run_plain_notify(&retry_args);
                        }
                    }
                }
                Ok(SpawnWaitResult::Running(running)) => {
                    ok = true;
                    let d = Arc::clone(self);
                    let app_owned = app.to_string();
                    let _ = thread::Builder::new()
                        .name("focus-notify-action".to_string())
                        .spawn(move || {
                            d.finish_focus_notify_async(running, app_owned, effective_token);
                        });
                }
                Err(e) => {
                    ok = false;
                    err = e;
                }
            }
        } else {
            (ok, err) = self.run_plain_notify(&args);
        }

        if ok {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.notifications_sent += 1;
        }

        let token_file = has_live_window.then(|| activation_token_file_for(app));
        let mut resp = Map::new();
        resp.insert("ok".to_string(), json!(ok));
        resp.insert("app".to_string(), json!(app));
        resp.insert("app_id".to_string(), json!(win_app_id));
        resp.insert("title".to_string(), json!(title));
        resp.insert("body".to_string(), json!(body));
        resp.insert("icon".to_string(), json!(icon_path));
        resp.insert("focus_action".to_string(), json!(use_focus_action));
        resp.insert("activation_token_file".to_string(), json!(token_file));
        resp.insert("activation".to_string(), json!(activation_res));
        resp.insert("dispatched".to_string(), json!(ok));
        if !err.is_empty() {
            resp.insert("error".to_string(), json!(err));
        }
        Value::Object(resp)
    }

    fn run_plain_notify(&self, args: &[String]) -> (bool, String) {
        match run_command_with_timeout(
            &self.cfg.notify_bin,
            args,
            None,
            None,
            Duration::from_secs(10),
        ) {
            Ok(out) if out.status_code == 0 => (true, String::new()),
            Ok(out) => (false, exit_error_message(&out)),
            Err(e) => (false, e),
        }
    }

    pub fn cmd_notify(self: &Arc<Self>, req: &Map<String, Value>) -> Value {
        let app = req_opt_trimmed(req, "app").unwrap_or_else(|| "onix-ios".to_string());
        let title = req_str(req, "title").trim().to_string();
        let body = req_str(req, "body");
        let activation_token = req_opt_trimmed(req, "activation_token");
        if title.is_empty() {
            return json!({"ok": false, "error": "notify requires non-empty 'title'"});
        }
        self.dispatch_notification(&app, &title, &body, activation_token.as_deref())
    }

    fn outbox_watch_dirs(&self, req: Option<&Map<String, Value>>) -> Vec<String> {
        let dev_raw = req
            .and_then(|r| req_opt_trimmed(r, "device"))
            .unwrap_or_else(|| self.cfg.dev_slug.clone());
        let dev = normalize_dev_slug(&dev_raw);
        let dev_dir = device_dir_for(&self.data_root, &dev);
        let shared_raw = req
            .and_then(|r| req_opt_trimmed(r, "shared_dir"))
            .unwrap_or_else(|| self.cfg.shared_dir.clone());
        let shared_dir = expand_tilde(&shared_raw);
        let downloads_dir = PathBuf::from(&dev_dir)
            .join("data/Media/Downloads")
            .to_string_lossy()
            .into_owned();

        let mut dirs = Vec::new();
        let mut seen_real = HashSet::new();
        for d in [shared_dir, downloads_dir] {
            if d.is_empty() {
                continue;
            }
            let p = Path::new(&d);
            let key = if p.exists() {
                realpath_best_effort(p)
            } else {
                normalize_lexical(p).to_string_lossy().into_owned()
            };
            if seen_real.insert(key) {
                dirs.push(d);
            }
        }
        dirs
    }

    fn load_inbound_markers(watch_dir: &str) -> HashSet<String> {
        let mut markers = HashSet::new();
        let marker_file = PathBuf::from(watch_dir).join(".onix-inbound");
        if !marker_file.is_file() {
            return markers;
        }
        if let Ok(text) = fs::read_to_string(&marker_file) {
            for raw in text.lines() {
                let entry = raw.trim();
                if entry.is_empty() || entry.starts_with('#') {
                    continue;
                }
                markers.insert(entry.to_string());
                let p = Path::new(entry);
                if !p.is_absolute() {
                    let joined = PathBuf::from(watch_dir).join(entry);
                    markers.insert(joined.to_string_lossy().into_owned());
                    markers.insert(realpath_best_effort(&joined));
                } else {
                    markers.insert(realpath_best_effort(p));
                }
            }
        }
        markers
    }

    fn iter_outbox_files(&self, watch_dir: &str) -> Vec<(String, String, String, u64, u64)> {
        if !Path::new(watch_dir).is_dir() {
            return Vec::new();
        }
        let inbound_file_markers = Self::load_inbound_markers(watch_dir);
        let inbound_mem: HashSet<String> = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.outbox_inbound.clone()
        };

        let Ok(rd) = fs::read_dir(watch_dir) else {
            return Vec::new();
        };
        let mut entries: Vec<(String, PathBuf)> = rd
            .flatten()
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let mut found = Vec::new();
        for (name, path) in entries {
            if is_ignored_outbox_filename(&name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                continue;
            }
            let full_path = path.to_string_lossy().into_owned();
            let real_path = realpath_best_effort(&path);
            if inbound_file_markers.contains(&name)
                || inbound_file_markers.contains(&full_path)
                || inbound_file_markers.contains(&real_path)
                || inbound_mem.contains(&full_path)
                || inbound_mem.contains(&real_path)
            {
                continue;
            }
            let (ino, size) = file_ino_and_size(&meta);
            found.push((name, full_path, real_path, ino, size));
        }
        found
    }

    pub fn seed_outbox_seen(&self) {
        let _guard = self.outbox_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut seen = self.outbox_seen.lock().unwrap_or_else(|e| e.into_inner());
        for watch_dir in self.outbox_watch_dirs(None) {
            for (_name, _full, real_path, ino, size) in self.iter_outbox_files(&watch_dir) {
                seen.insert(real_path, (ino, size));
            }
        }
    }

    fn resolve_xdg_open_bin(&self) -> Option<String> {
        let candidate = self.cfg.xdg_open_bin.trim();
        resolve_in_path(if candidate.is_empty() {
            "xdg-open"
        } else {
            candidate
        })
    }

    fn route_outbox_file(&self, full_path: &str, wait_brief: bool) -> Value {
        if !Path::new(full_path).exists() {
            return json!({
                "ok": false,
                "error": format!("outbox path not found: {full_path}"),
                "path": full_path,
                "routed": false,
            });
        }
        let (target, kind) = extract_outbox_target(full_path);
        let Some(opener) = self.resolve_xdg_open_bin() else {
            return json!({
                "ok": false,
                "error": format!("xdg-open binary not found: '{}'", self.cfg.xdg_open_bin),
                "path": full_path,
                "target": target,
                "kind": kind,
                "routed": false,
            });
        };

        let wait = if wait_brief {
            Duration::from_millis(1500)
        } else {
            Duration::from_millis(0)
        };
        match spawn_and_wait_brief(&opener, std::slice::from_ref(&target), wait, true, false) {
            Ok(SpawnWaitResult::Exited(out)) => {
                if out.status_code != 0 {
                    let e_txt = out.stderr_lossy();
                    let msg = if !e_txt.trim().is_empty() {
                        e_txt.trim().to_string()
                    } else {
                        format!("{opener} exited {}", out.status_code)
                    };
                    return json!({
                        "ok": false,
                        "error": msg,
                        "path": full_path,
                        "target": target,
                        "kind": kind,
                        "opener": opener,
                        "routed": false,
                    });
                }
            }
            Ok(SpawnWaitResult::Running(mut running)) => {
                let _ = thread::spawn(move || {
                    let _ = running.child.wait();
                });
            }
            Err(exc) => {
                return json!({
                    "ok": false,
                    "error": exc,
                    "path": full_path,
                    "target": target,
                    "kind": kind,
                    "opener": opener,
                    "routed": false,
                });
            }
        }

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.outbox_routed += 1;
        }
        json!({
            "ok": true,
            "path": full_path,
            "target": target,
            "kind": kind,
            "opener": opener,
            "routed": true,
        })
    }

    pub fn cmd_outbox_route(&self, req: &Map<String, Value>) -> Value {
        let Some(raw_path) = req_opt_trimmed(req, "path") else {
            return json!({
                "ok": false,
                "error": "outbox-route requires non-empty 'path'",
                "routed": false,
            });
        };
        self.route_outbox_file(&expand_tilde(&raw_path), true)
    }

    fn handle_outbox_action_choice(&self, choice: &str, full_path: &str) {
        match choice.trim().to_lowercase().as_str() {
            "open" => {
                let _ = self.route_outbox_file(full_path, false);
            }
            "copy" => {
                let _ = watchers::write_wayland_text(&self.cfg.wl_copy_bin, full_path.as_bytes());
            }
            _ => {}
        }
    }

    fn finish_outbox_notify_async(self: Arc<Self>, running: RunningChild, full_path: String) {
        if let Ok(out) = finish_running_child(running, Duration::from_secs(300))
            && out.status_code == 0
        {
            let text = out.stdout_lossy();
            if !text.trim().is_empty() {
                self.handle_outbox_action_choice(&text, &full_path);
            }
        }
    }

    fn dispatch_outbox_notification(
        self: &Arc<Self>,
        filename: &str,
        directory: &str,
        full_path: &str,
    ) -> Value {
        let title = "Saved from iPad";
        let body = format!("{filename} in {directory}");
        let base_args = vec!["--app-name".to_string(), "iPad Files".to_string()];
        let mut use_actions = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.notify_supports_actions
        };
        let mut args = base_args.clone();
        if use_actions {
            args.push("--action=open=Open File".to_string());
            args.push("--action=copy=Copy Path".to_string());
        }
        if title.starts_with('-') || body.starts_with('-') {
            args.push("--".to_string());
        }
        args.push(title.to_string());
        args.push(body.clone());

        let mut ok = false;
        let mut err = String::new();
        let mut async_action = false;

        match spawn_and_wait_brief(
            &self.cfg.notify_bin,
            &args,
            Duration::from_millis(500),
            false,
            true,
        ) {
            Ok(SpawnWaitResult::Exited(out)) => {
                if out.status_code == 0 {
                    ok = true;
                    let text = out.stdout_lossy();
                    if !text.trim().is_empty() {
                        self.handle_outbox_action_choice(&text, full_path);
                    }
                } else {
                    err = exit_error_message(&out);
                    if use_actions && should_retry_notify_without_actions(&err) {
                        {
                            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            st.notify_supports_actions = false;
                        }
                        use_actions = false;
                        let mut retry_args = base_args;
                        if title.starts_with('-') || body.starts_with('-') {
                            retry_args.push("--".to_string());
                        }
                        retry_args.push(title.to_string());
                        retry_args.push(body.clone());
                        (ok, err) = self.run_plain_notify(&retry_args);
                    }
                }
            }
            Ok(SpawnWaitResult::Running(running)) => {
                ok = true;
                async_action = true;
                let d = Arc::clone(self);
                let fp_owned = full_path.to_string();
                let _ = thread::Builder::new()
                    .name("outbox-notify-action".to_string())
                    .spawn(move || d.finish_outbox_notify_async(running, fp_owned));
            }
            Err(e) => {
                ok = false;
                err = e;
            }
        }

        if ok {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.notifications_sent += 1;
        }
        let mut resp = Map::new();
        resp.insert("ok".to_string(), json!(ok));
        resp.insert("app".to_string(), json!("iPad Files"));
        resp.insert("title".to_string(), json!(title));
        resp.insert("body".to_string(), json!(body));
        resp.insert("actions".to_string(), json!(use_actions));
        resp.insert("async_action".to_string(), json!(async_action));
        resp.insert("dispatched".to_string(), json!(ok));
        if !err.is_empty() {
            resp.insert("error".to_string(), json!(err));
        }
        Value::Object(resp)
    }

    pub fn cmd_mark_inbound(&self, req: &Map<String, Value>) -> Value {
        let Some(raw_path) = req_opt_trimmed(req, "path") else {
            return json!({"ok": false, "error": "mark-inbound requires non-empty 'path'"});
        };
        let expanded = expand_tilde(&raw_path);
        let real_path = realpath_best_effort(Path::new(&expanded));
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.outbox_inbound.insert(expanded.clone());
            st.outbox_inbound.insert(real_path.clone());
        }
        json!({
            "ok": true,
            "path": expanded,
            "real_path": real_path,
            "marked": true,
        })
    }

    pub fn cmd_scan_outbox(self: &Arc<Self>, req: Option<&Map<String, Value>>) -> Value {
        let watch_dirs = self.outbox_watch_dirs(req);
        let auto_open = req
            .and_then(|r| r.get("auto_open"))
            .filter(|v| !v.is_null())
            .map_or(self.cfg.auto_open_outbox, |v| {
                v.as_bool().unwrap_or(self.cfg.auto_open_outbox)
            });

        let mut new_events: Vec<Value> = Vec::new();
        let mut notified_count: u64 = 0;
        let mut routed_count: u64 = 0;

        {
            let _outbox_guard = self.outbox_lock.lock().unwrap_or_else(|e| e.into_inner());
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.stats.outbox_scans += 1;
            }

            for watch_dir in &watch_dirs {
                for (name, full_path, real_path, ino, size) in self.iter_outbox_files(watch_dir) {
                    {
                        let mut seen = self.outbox_seen.lock().unwrap_or_else(|e| e.into_inner());
                        if seen.get(&real_path).copied() == Some((ino, size)) {
                            continue;
                        }
                        seen.insert(real_path.clone(), (ino, size));
                    }
                    let notif = self.dispatch_outbox_notification(&name, watch_dir, &full_path);
                    let notif_ok = notif.get("ok").and_then(Value::as_bool).unwrap_or(false);
                    if notif_ok {
                        notified_count += 1;
                    }
                    let route_res = if auto_open {
                        let res = self.route_outbox_file(&full_path, true);
                        if res.get("routed").and_then(Value::as_bool).unwrap_or(false) {
                            routed_count += 1;
                        }
                        Some(res)
                    } else {
                        None
                    };
                    let routed = route_res
                        .as_ref()
                        .and_then(|r| r.get("routed"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let route_target = route_res.as_ref().and_then(|r| r.get("target")).cloned();
                    let route_kind = route_res.as_ref().and_then(|r| r.get("kind")).cloned();

                    let event = json!({
                        "filename": name,
                        "path": full_path,
                        "real_path": real_path,
                        "directory": watch_dir,
                        "size": size,
                        "detected_at": unix_now_secs(),
                        "notified": notif_ok,
                        "routed": routed,
                        "route_target": route_target,
                        "route_kind": route_kind,
                    });
                    new_events.push(event.clone());
                    {
                        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.outbox_events.push(event);
                        st.outbox_events = trim_bounded_tail(&st.outbox_events, OUTBOX_EVENTS_MAX);
                        st.stats.outbox_events += 1;
                    }
                }
            }
        }

        let (recent, total_events) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                trim_bounded_tail(&st.outbox_events, 50),
                st.outbox_events.len(),
            )
        };

        json!({
            "ok": true,
            "watched_dirs": watch_dirs,
            "new_files": new_events,
            "new_count": new_events.len(),
            "notified": notified_count,
            "routed": routed_count,
            "total_events": total_events,
            "events": recent,
        })
    }
}

fn exit_error_message(out: &crate::daemon::CmdOutput) -> String {
    let e_txt = out.stderr_lossy();
    let o_txt = out.stdout_lossy();
    if !e_txt.trim().is_empty() {
        e_txt.trim().to_string()
    } else if !o_txt.trim().is_empty() {
        o_txt.trim().to_string()
    } else {
        format!("exit {}", out.status_code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::DaemonConfig;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn notify_passes_double_dash_and_outbox_rescan_detects_overwrite() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!(
            "onix-iosd-outbox-test-{}-{nanos}",
            std::process::id()
        ));
        let shared = tmp.join("shared");
        fs::create_dir_all(&shared).unwrap();

        let notify_log = tmp.join("notify.log");
        let mock_notify = tmp.join("mock-notify.sh");
        fs::write(
            &mock_notify,
            format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", notify_log.display()),
        )
        .unwrap();
        let mut perms = fs::metadata(&mock_notify).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock_notify, perms).unwrap();

        let daemon = OnixIosDaemon::new(DaemonConfig {
            socket_path: tmp.join("iosd.sock").to_string_lossy().into_owned(),
            dev_slug: format!("test-outbox-{}", std::process::id()),
            model: "iPad".to_string(),
            preset: "lean".to_string(),
            shared_dir: shared.to_string_lossy().into_owned(),
            linux_dirs: Vec::new(),
            ring_idle_ms: 5000,
            pool_size: 0,
            theme_sync_enabled: false,
            clipboard_sync_enabled: false,
            notifications_enabled: true,
            outbox_watch_enabled: true,
            auto_open_outbox: false,
            frontmost_poll_enabled: false,
            x86sim_bin: "/bin/true".to_string(),
            notify_bin: mock_notify.to_string_lossy().into_owned(),
            gdbus_bin: "/bin/false".to_string(),
            portal_cmd: None,
            xdg_open_bin: "/bin/true".to_string(),
            wl_paste_bin: "/bin/false".to_string(),
            wl_copy_bin: "/bin/true".to_string(),
            theme_interval: 60.0,
            clipboard_interval: 60.0,
            notify_interval: 60.0,
            outbox_interval: 60.0,
            frontmost_interval: 60.0,
        });

        // 1. notify-send must receive `--` before title/body even when title starts with `-`.
        let nres = daemon.dispatch_notification("Safari", "-u", "critical body", None);
        assert_eq!(nres["ok"], json!(true));
        let logged = fs::read_to_string(&notify_log).unwrap();
        assert!(logged.contains("-- -u critical body"), "logged: {logged}");

        // 2. Outbox scan detects initial file, ignores unchanged rescan, and re-detects
        //    when the same filename is overwritten with different size/inode!
        let f = shared.join("report.txt");
        fs::write(&f, b"v1").unwrap();
        let s1 = daemon.cmd_scan_outbox(None);
        assert_eq!(s1["new_count"], json!(1));

        let s2 = daemon.cmd_scan_outbox(None);
        assert_eq!(s2["new_count"], json!(0));

        fs::write(&f, b"v2-longer-content").unwrap();
        let s3 = daemon.cmd_scan_outbox(None);
        assert_eq!(s3["new_count"], json!(1));

        let _ = fs::remove_dir_all(&tmp);
    }
}
