// SPDX-License-Identifier: Apache-2.0

//! Thread-safe `SceneMuxController` state machine and AF_UNIX NDJSON control socket server.

use std::fs;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::layout::{
    RegionDoc, SceneMap, SceneRect, abs_path, build_region_doc, clamp_rect, default_title,
    extract_rect_tuple, extract_scenes_from_ax, load_ax_source, parse_layout_spec,
    write_region_file_atomic,
};
use crate::resize::WindowResizeCoordinator;
use crate::spawner::SceneWindowSpawner;

const MAX_CONTROL_LINE_BYTES: usize = 1024 * 1024;

struct ControllerState {
    screen_width: i64,
    screen_height: i64,
    scale: f64,
    scenes: SceneMap,
    overrides: SceneMap,
    last_written_scenes: Option<SceneMap>,
    spawner: Option<SceneWindowSpawner>,
}

pub struct SceneMuxConfig {
    pub region_file: Option<PathBuf>,
    pub screen_width: i64,
    pub screen_height: i64,
    pub scale: f64,
    pub ax_json: Option<String>,
    pub ax_cmd: Option<String>,
    pub include_system: bool,
    pub min_size: i64,
}

pub struct SceneMuxController {
    region_file: Option<PathBuf>,
    ax_json: Option<String>,
    ax_cmd: Option<String>,
    include_system: bool,
    min_size: i64,
    resize_coordinator: WindowResizeCoordinator,
    state: Mutex<ControllerState>,
    stop_flag: AtomicBool,
    stop_signal: (Mutex<bool>, Condvar),
}

fn json_truthy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

fn req_float(req: &Map<String, Value>, keys: &[&str], default: f64) -> Result<f64, String> {
    for key in keys {
        if let Some(v) = req.get(*key) {
            return match v {
                Value::Number(n) => n
                    .as_f64()
                    .ok_or_else(|| format!("invalid numeric value for {key}")),
                Value::String(s) => s
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| format!("invalid numeric value for {key}")),
                Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
                _ => Err(format!("invalid numeric value for {key}")),
            };
        }
    }
    Ok(default)
}

fn req_int(req: &Map<String, Value>, keys: &[&str], default: i64) -> Result<i64, String> {
    for key in keys {
        if let Some(v) = req.get(*key) {
            return match v {
                Value::Number(n) => {
                    if let Some(i) = n.as_i64() {
                        Ok(i)
                    } else if let Some(f) = n.as_f64() {
                        Ok(f as i64)
                    } else {
                        Err(format!("invalid integer value for {key}"))
                    }
                }
                Value::String(s) => s
                    .trim()
                    .parse::<i64>()
                    .map_err(|_| format!("invalid integer value for {key}")),
                Value::Bool(b) => Ok(if *b { 1 } else { 0 }),
                _ => Err(format!("invalid integer value for {key}")),
            };
        }
    }
    Ok(default)
}

fn req_str_opt(req: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(v) = req.get(*key) {
            let s = match v {
                Value::Null => String::new(),
                Value::String(st) => st.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => {
                    if *b {
                        "True".to_string()
                    } else {
                        "False".to_string()
                    }
                }
                _ => String::new(),
            };
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

impl SceneMuxController {
    #[must_use]
    pub fn new(
        cfg: SceneMuxConfig,
        spawner: Option<SceneWindowSpawner>,
        resize_coordinator: WindowResizeCoordinator,
    ) -> Self {
        Self {
            region_file: cfg.region_file,
            ax_json: cfg.ax_json,
            ax_cmd: cfg.ax_cmd,
            include_system: cfg.include_system,
            min_size: cfg.min_size,
            resize_coordinator,
            state: Mutex::new(ControllerState {
                screen_width: cfg.screen_width,
                screen_height: cfg.screen_height,
                scale: cfg.scale,
                scenes: SceneMap::new(),
                overrides: SceneMap::new(),
                last_written_scenes: None,
                spawner,
            }),
            stop_flag: AtomicBool::new(false),
            stop_signal: (Mutex::new(false), Condvar::new()),
        }
    }

    pub fn request_stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let (lock, cvar) = &self.stop_signal;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
    }

    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stop_flag.load(Ordering::SeqCst)
    }

    pub fn wait_stop(&self, timeout: Duration) -> bool {
        if self.is_stopped() {
            return true;
        }
        let (lock, cvar) = &self.stop_signal;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if *guard {
            return true;
        }
        let (guard, _) = cvar
            .wait_timeout(guard, timeout)
            .unwrap_or_else(|e| e.into_inner());
        *guard || self.is_stopped()
    }

    pub fn close_spawner(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut sp) = st.spawner {
            sp.close();
        }
    }

    #[must_use]
    pub fn snapshot_doc(&self) -> RegionDoc {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        build_region_doc(st.scenes.clone(), st.screen_width, st.screen_height, st.scale)
    }

    fn commit_locked(&self, st: &mut ControllerState, force_write: bool) -> Result<RegionDoc, String> {
        let scenes_copy = st.scenes.clone();
        let doc = build_region_doc(
            scenes_copy.clone(),
            st.screen_width,
            st.screen_height,
            st.scale,
        );
        if let Some(ref rf) = self.region_file
            && (force_write || st.last_written_scenes.as_ref() != Some(&scenes_copy))
        {
            write_region_file_atomic(rf, &doc)?;
            st.last_written_scenes = Some(scenes_copy.clone());
        }
        if let Some(ref mut sp) = st.spawner {
            sp.reconcile(&scenes_copy)?;
        }
        Ok(doc)
    }

    pub fn set_scenes(
        &self,
        scenes: SceneMap,
        force_write: bool,
        clear_overrides: bool,
    ) -> Result<RegionDoc, String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.scenes = scenes;
        if clear_overrides {
            st.overrides.clear();
        }
        self.commit_locked(&mut st, force_write)
    }

    pub fn sync_from_ax(&self, force_write: bool) -> Result<RegionDoc, String> {
        let raw = load_ax_source(
            self.ax_json.as_deref(),
            self.ax_cmd.as_deref(),
            Duration::from_secs(10),
        )?;
        let Some(data) = raw else {
            return Ok(self.snapshot_doc());
        };
        let (scale, sw, sh) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.scale, st.screen_width, st.screen_height)
        };
        let extracted =
            extract_scenes_from_ax(&data, scale, sw, sh, self.include_system, self.min_size);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut merged = extracted;
        for (sid, ov) in &st.overrides {
            merged.insert(sid.clone(), ov.clone());
        }
        st.scenes = merged;
        self.commit_locked(&mut st, force_write)
    }

    pub fn handle_control_request(&self, req: &Map<String, Value>) -> Value {
        let cmd = req_str_opt(req, &["cmd", "op"])
            .unwrap_or_default()
            .to_ascii_lowercase();

        match cmd.as_str() {
            "list-scenes" | "list" => self.handle_list_scenes(),
            "resize" => self.handle_resize(req),
            "resize-display" | "display-resize" => self.handle_resize_display(req),
            "move" => self.handle_move(req),
            "set-layout" => self.handle_set_layout(req),
            "remove-scene" => self.handle_remove_scene(req),
            "sync" => match self.sync_from_ax(true) {
                Ok(doc) => json!({"ok": true, "scenes": doc.scenes}),
                Err(e) => json!({"ok": false, "error": e}),
            },
            "shutdown" => {
                self.request_stop();
                json!({"ok": true, "shutdown": true})
            }
            _ => json!({"ok": false, "error": format!("unknown command: {cmd:?}")}),
        }
    }

    fn handle_list_scenes(&self) -> Value {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let doc = build_region_doc(st.scenes.clone(), st.screen_width, st.screen_height, st.scale);
        let mut resp = match serde_json::to_value(&doc) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        resp.insert("ok".to_string(), Value::Bool(true));
        if let Some(ref sp) = st.spawner
            && let Ok(pids_val) = serde_json::to_value(sp.active_pids())
        {
            resp.insert("spawned".to_string(), pids_val);
        }
        Value::Object(resp)
    }

    fn handle_resize(&self, req: &Map<String, Value>) -> Value {
        let Some(sid) = req_str_opt(req, &["scene_id", "id"]) else {
            return json!({"ok": false, "error": "missing scene_id"});
        };

        let drag_old: Option<(i64, i64, i64, i64)>;
        let drag_new: (i64, i64, i64, i64);
        let screen_dims: (i64, i64);
        let updated: SceneRect;
        let did_reflow: bool;
        let doc: RegionDoc;

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let existed = st.scenes.contains_key(&sid);
            let cur = st.scenes.get(&sid).cloned().unwrap_or_else(|| SceneRect {
                x: 0,
                y: 0,
                w: 800,
                h: 600,
                title: default_title(&sid),
            });
            drag_old = if existed {
                Some((cur.x, cur.y, cur.w, cur.h))
            } else {
                None
            };

            let x = match req_float(req, &["x"], cur.x as f64) {
                Ok(v) => v,
                Err(e) => return json!({"ok": false, "error": e}),
            };
            let y = match req_float(req, &["y"], cur.y as f64) {
                Ok(v) => v,
                Err(e) => return json!({"ok": false, "error": e}),
            };
            let w = match req_float(req, &["w", "width"], cur.w as f64) {
                Ok(v) => v,
                Err(e) => return json!({"ok": false, "error": e}),
            };
            let h = match req_float(req, &["h", "height"], cur.h as f64) {
                Ok(v) => v,
                Err(e) => return json!({"ok": false, "error": e}),
            };
            let title = req
                .get("title")
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_else(|| {
                    if cur.title.is_empty() {
                        default_title(&sid)
                    } else {
                        cur.title.clone()
                    }
                });

            let Some(clamped) = clamp_rect((x, y, w, h), (st.screen_width, st.screen_height), 1.0, 1)
            else {
                return json!({
                    "ok": false,
                    "error": format!("invalid rect ({x},{y},{w},{h}) for {}x{}", st.screen_width, st.screen_height)
                });
            };

            let (new_scenes, reflowed) = self.resize_coordinator.recalculate_scene_resize(
                &st.scenes,
                &sid,
                clamped,
                (st.screen_width, st.screen_height),
                title,
                req.get("reflow"),
            );
            st.scenes = new_scenes;
            if reflowed {
                for (k, v) in st.scenes.clone() {
                    st.overrides.insert(k, v);
                }
            } else if let Some(entry) = st.scenes.get(&sid).cloned() {
                st.overrides.insert(sid.clone(), entry);
            }
            updated = st.scenes[&sid].clone();
            did_reflow = reflowed;
            drag_new = (updated.x, updated.y, updated.w, updated.h);
            screen_dims = (st.screen_width, st.screen_height);
            doc = match self.commit_locked(&mut st, true) {
                Ok(d) => d,
                Err(e) => return json!({"ok": false, "error": e}),
            };
        }

        let want_drag = json_truthy(req.get("stage_manager_drag"));
        let mut corner_drag_sent = false;
        if want_drag && let Some(old_r) = drag_old {
            corner_drag_sent = self.resize_coordinator.send_stage_manager_corner_drag(
                old_r,
                drag_new,
                screen_dims.0,
                screen_dims.1,
                4,
            );
        }

        let mut resp = Map::new();
        resp.insert("ok".to_string(), Value::Bool(true));
        resp.insert("scene_id".to_string(), Value::String(sid));
        if let Ok(v) = serde_json::to_value(&updated) {
            resp.insert("scene".to_string(), v);
        }
        if let Ok(v) = serde_json::to_value(&doc.scenes) {
            resp.insert("scenes".to_string(), v);
        }
        resp.insert("reflowed".to_string(), Value::Bool(did_reflow));
        if want_drag {
            resp.insert(
                "corner_drag_sent".to_string(),
                Value::Bool(corner_drag_sent),
            );
        }
        Value::Object(resp)
    }

    fn handle_resize_display(&self, req: &Map<String, Value>) -> Value {
        let w_raw = req.get("width").or_else(|| req.get("w"));
        let h_raw = req.get("height").or_else(|| req.get("h"));

        let Some(wf) = w_raw.and_then(|v| match v {
            Value::Number(n) => n.as_f64(),
            _ => None,
        }) else {
            return json!({"ok": false, "error": "resize-display requires positive numeric width"});
        };
        let Some(hf) = h_raw.and_then(|v| match v {
            Value::Number(n) => n.as_f64(),
            _ => None,
        }) else {
            return json!({"ok": false, "error": "resize-display requires positive numeric height"});
        };
        if !wf.is_finite() || !hf.is_finite() {
            return json!({"ok": false, "error": "resize-display width/height must be finite"});
        }
        let new_w = wf.round_ties_even() as i64;
        let new_h = hf.round_ties_even() as i64;
        if new_w < 1 || new_h < 1 {
            return json!({"ok": false, "error": format!("invalid display size {new_w}x{new_h}")});
        }

        let current_scale = self.state.lock().unwrap_or_else(|e| e.into_inner()).scale;
        let new_scale = match req.get("scale") {
            None | Some(Value::Null) => current_scale,
            Some(Value::Number(n)) => {
                let Some(sf) = n.as_f64() else {
                    return json!({"ok": false, "error": "resize-display scale must be positive numeric"});
                };
                if !sf.is_finite() || sf <= 0.0 {
                    return json!({"ok": false, "error": format!("invalid display scale: {sf}")});
                }
                sf
            }
            Some(_) => {
                return json!({"ok": false, "error": "resize-display scale must be positive numeric"});
            }
        };

        let reflow_mode = req
            .get("reflow")
            .and_then(Value::as_str)
            .unwrap_or("proportional");

        let doc = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let (old_w, old_h) = (st.screen_width, st.screen_height);
            let recalculated = self.resize_coordinator.recalculate_display_resize(
                &st.scenes,
                old_w,
                old_h,
                new_w,
                new_h,
                reflow_mode,
            );
            st.screen_width = new_w;
            st.screen_height = new_h;
            st.scale = new_scale;
            st.scenes = recalculated.clone();
            st.overrides = recalculated;
            match self.commit_locked(&mut st, true) {
                Ok(d) => d,
                Err(e) => return json!({"ok": false, "error": e}),
            }
        };

        let simfb_forwarded = self
            .resize_coordinator
            .forward_simfb_resize(new_w, new_h, new_scale);
        let orientation_sent = self.resize_coordinator.sync_hid_orientation(
            new_w,
            new_h,
            json_truthy(req.get("sync_orientation")),
        );

        json!({
            "ok": true,
            "screen": doc.screen,
            "scenes": doc.scenes,
            "simfb_forwarded": simfb_forwarded,
            "orientation_sent": orientation_sent,
        })
    }

    fn handle_move(&self, req: &Map<String, Value>) -> Value {
        let Some(sid) = req_str_opt(req, &["scene_id", "id"]) else {
            return json!({"ok": false, "error": "missing scene_id"});
        };
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(cur) = st.scenes.get(&sid).cloned() else {
            return json!({"ok": false, "error": format!("unknown scene_id: {sid}")});
        };

        let w_raw = match req_int(req, &["w", "width"], cur.w) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": e}),
        };
        let h_raw = match req_int(req, &["h", "height"], cur.h) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": e}),
        };
        let x_raw = match req_float(req, &["x"], cur.x as f64) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": e}),
        };
        let y_raw = match req_float(req, &["y"], cur.y as f64) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": e}),
        };

        let screen_w = st.screen_width.max(1);
        let screen_h = st.screen_height.max(1);
        let w = w_raw.clamp(1, screen_w);
        let h = h_raw.clamp(1, screen_h);
        let x = (x_raw.round_ties_even() as i64).clamp(0, screen_w.saturating_sub(w));
        let y = (y_raw.round_ties_even() as i64).clamp(0, screen_h.saturating_sub(h));
        let title = req
            .get("title")
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_else(|| {
                if cur.title.is_empty() {
                    default_title(&sid)
                } else {
                    cur.title.clone()
                }
            });

        let updated = SceneRect { x, y, w, h, title };
        st.scenes.insert(sid.clone(), updated.clone());
        st.overrides.insert(sid.clone(), updated.clone());
        let doc = match self.commit_locked(&mut st, true) {
            Ok(d) => d,
            Err(e) => return json!({"ok": false, "error": e}),
        };
        json!({
            "ok": true,
            "scene_id": sid,
            "scene": updated,
            "scenes": doc.scenes,
        })
    }

    fn handle_set_layout(&self, req: &Map<String, Value>) -> Value {
        let (sw, sh) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.screen_width, st.screen_height)
        };
        let mut new_scenes = SceneMap::new();

        if let Some(scenes_obj) = req.get("scenes").and_then(Value::as_object) {
            for (sid, sinfo) in scenes_obj {
                let Some(smap) = sinfo.as_object() else {
                    continue;
                };
                let Some(rt) = extract_rect_tuple(sinfo) else {
                    return json!({"ok": false, "error": format!("invalid rect for scene {sid}")});
                };
                let Some((x, y, w, h)) = clamp_rect(rt, (sw, sh), 1.0, 1) else {
                    return json!({"ok": false, "error": format!("out-of-bounds rect for scene {sid}")});
                };
                let title = smap
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| default_title(sid));
                new_scenes.insert(sid.clone(), SceneRect { x, y, w, h, title });
            }
        } else if let Some(layout_arr) = req.get("layout").and_then(Value::as_array) {
            for spec_val in layout_arr {
                let spec_str = match spec_val {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                match parse_layout_spec(&spec_str, sw, sh, 1.0) {
                    Ok((sid, rect)) => {
                        new_scenes.insert(sid, rect);
                    }
                    Err(e) => return json!({"ok": false, "error": e}),
                }
            }
        } else {
            return json!({"ok": false, "error": "set-layout requires 'scenes' dict or 'layout' list"});
        }

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.scenes = new_scenes.clone();
        st.overrides = new_scenes;
        let doc = match self.commit_locked(&mut st, true) {
            Ok(d) => d,
            Err(e) => return json!({"ok": false, "error": e}),
        };
        json!({"ok": true, "scenes": doc.scenes})
    }

    fn handle_remove_scene(&self, req: &Map<String, Value>) -> Value {
        let Some(sid) = req_str_opt(req, &["scene_id", "id"]) else {
            return json!({"ok": false, "error": "missing scene_id"});
        };
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let existed = st.scenes.remove(&sid).is_some();
        st.overrides.remove(&sid);
        let doc = match self.commit_locked(&mut st, true) {
            Ok(d) => d,
            Err(e) => return json!({"ok": false, "error": e}),
        };
        json!({
            "ok": true,
            "removed": existed,
            "scene_id": sid,
            "scenes": doc.scenes,
        })
    }
}

pub fn bind_control_socket(sock_path: &Path) -> Result<UnixListener, String> {
    let full = abs_path(sock_path).map_err(|e| format!("resolve {}: {e}", sock_path.display()))?;
    if let Some(parent) = full.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create socket parent {}: {e}", parent.display()))?;
    }
    if full.exists() {
        let _ = fs::remove_file(&full);
    }
    let listener = UnixListener::bind(&full)
        .map_err(|e| format!("bind control socket {}: {e}", full.display()))?;
    fs::set_permissions(&full, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("chmod control socket {}: {e}", full.display()))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking control socket: {e}"))?;
    Ok(listener)
}

struct SocketUnlinkGuard(PathBuf);

impl Drop for SocketUnlinkGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn serve_control_socket(
    listener: UnixListener,
    sock_path: PathBuf,
    controller: Arc<SceneMuxController>,
) {
    let _unlink_guard = SocketUnlinkGuard(sock_path);
    let fd = listener.as_raw_fd();

    while !controller.is_stopped() {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
        if rc <= 0 {
            continue;
        }
        let Ok((mut conn, _)) = listener.accept() else {
            continue;
        };
        let _ = conn.set_nonblocking(false);
        let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = conn.set_write_timeout(Some(Duration::from_secs(5)));

        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 65536];
        let mut close_conn = false;
        loop {
            match conn.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(_) => break,
            }
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                if pos > MAX_CONTROL_LINE_BYTES {
                    let _ = conn.write_all(
                        b"{\"ok\":false,\"error\":\"request line exceeds 1 MiB limit\"}\n",
                    );
                    close_conn = true;
                    break;
                }
                let line_bytes: Vec<u8> = buf.drain(..=pos).collect();
                let line_str = String::from_utf8_lossy(&line_bytes);
                let trimmed = line_str.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let resp = match serde_json::from_str::<Value>(trimmed) {
                    Ok(Value::Object(map)) => controller.handle_control_request(&map),
                    Ok(_) => json!({"ok": false, "error": "request must be a JSON object"}),
                    Err(e) => json!({"ok": false, "error": format!("invalid json: {e}")}),
                };
                let mut wire = serde_json::to_string(&resp)
                    .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"encode failed\"}".to_string());
                wire.push('\n');
                if conn.write_all(wire.as_bytes()).is_err() {
                    close_conn = true;
                    break;
                }
                if resp.get("shutdown").and_then(Value::as_bool) == Some(true) {
                    close_conn = true;
                    break;
                }
            }
            if close_conn {
                break;
            }
            if buf.len() > MAX_CONTROL_LINE_BYTES {
                let _ = conn.write_all(
                    b"{\"ok\":false,\"error\":\"request line exceeds 1 MiB limit\"}\n",
                );
                break;
            }
            if controller.is_stopped() {
                break;
            }
        }
    }
    drop(listener);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::AtomicU64;

    static SOCK_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn test_controller_registry_commands() {
        let ctrl = SceneMuxController::new(
            SceneMuxConfig {
                region_file: None,
                screen_width: 1668,
                screen_height: 2420,
                scale: 2.0,
                ax_json: None,
                ax_cmd: None,
                include_system: false,
                min_size: 32,
            },
            None,
            WindowResizeCoordinator::new(None, None, false, 32),
        );

        let set_req = json!({
            "cmd": "set-layout",
            "layout": ["app.left:0,0,834,1200:Left", "app.right:834,0,834,1200:Right"]
        });
        let resp = ctrl.handle_control_request(set_req.as_object().unwrap());
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["scenes"]["app.left"]["w"], 834);

        // Move with clamping
        let mv_req = json!({"cmd": "move", "scene_id": "app.left", "x": 5000, "y": 5000});
        let mv = ctrl.handle_control_request(mv_req.as_object().unwrap());
        assert_eq!(mv["ok"], true);
        assert_eq!(mv["scene"]["x"], 1668 - 834);
        assert_eq!(mv["scene"]["y"], 2420 - 1200);

        // Invalid resize-display rejected cleanly
        let bad_rd = json!({"cmd": "resize-display", "width": true, "height": 1000});
        assert_eq!(
            ctrl.handle_control_request(bad_rd.as_object().unwrap())["ok"],
            false
        );

        // Remove scene
        let rem_req = json!({"cmd": "remove-scene", "scene_id": "app.right"});
        let rem = ctrl.handle_control_request(rem_req.as_object().unwrap());
        assert_eq!(rem["ok"], true);
        assert_eq!(rem["removed"], true);

        // List scenes
        let list_req = json!({"cmd": "list-scenes"});
        let listed = ctrl.handle_control_request(list_req.as_object().unwrap());
        assert_eq!(listed["ok"], true);
        assert_eq!(listed["schema"], "onix-ios-scenes-v1");
        assert!(listed["scenes"].get("app.right").is_none());

        // Shutdown
        let shut_req = json!({"cmd": "shutdown"});
        let shut = ctrl.handle_control_request(shut_req.as_object().unwrap());
        assert_eq!(shut["ok"], true);
        assert_eq!(shut["shutdown"], true);
        assert!(ctrl.is_stopped());
    }

    #[test]
    fn test_control_socket_roundtrip_and_unlink() {
        let seq = SOCK_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let sock_path = std::env::temp_dir().join(format!(
            "onix-scene-mux-test-{}-{seq}.sock",
            std::process::id()
        ));

        let ctrl = Arc::new(SceneMuxController::new(
            SceneMuxConfig {
                region_file: None,
                screen_width: 1600,
                screen_height: 2400,
                scale: 2.0,
                ax_json: None,
                ax_cmd: None,
                include_system: false,
                min_size: 32,
            },
            None,
            WindowResizeCoordinator::new(None, None, false, 32),
        ));
        let listener = bind_control_socket(&sock_path).unwrap();
        let serve_path = sock_path.clone();
        let serve_ctrl = Arc::clone(&ctrl);
        let handle = std::thread::spawn(move || {
            serve_control_socket(listener, serve_path, serve_ctrl);
        });

        let mut stream = UnixStream::connect(&sock_path).unwrap();
        writeln!(stream, r#"{{"cmd":"list-scenes"}}"#).unwrap();
        writeln!(stream, r#"{{"cmd":"shutdown"}}"#).unwrap();
        let mut reader = BufReader::new(stream);
        let mut line1 = String::new();
        let mut line2 = String::new();
        reader.read_line(&mut line1).unwrap();
        reader.read_line(&mut line2).unwrap();
        let v1: Value = serde_json::from_str(&line1).unwrap();
        let v2: Value = serde_json::from_str(&line2).unwrap();
        assert_eq!(v1["ok"], true);
        assert_eq!(v2["shutdown"], true);

        handle.join().unwrap();
        assert!(!sock_path.exists());
    }

    #[test]
    fn test_move_guards_zero_screen_dims_and_socket_caps_oversized_line() {
        // Zero screen dimensions must not panic in clamp().
        let ctrl_zero = SceneMuxController::new(
            SceneMuxConfig {
                region_file: None,
                screen_width: 0,
                screen_height: 0,
                scale: 1.0,
                ax_json: None,
                ax_cmd: None,
                include_system: false,
                min_size: 1,
            },
            None,
            WindowResizeCoordinator::new(None, None, false, 1),
        );
        let mut init_scenes = SceneMap::new();
        init_scenes.insert(
            "s1".to_string(),
            SceneRect {
                x: 0,
                y: 0,
                w: 100,
                h: 100,
                title: "S1".to_string(),
            },
        );
        ctrl_zero.set_scenes(init_scenes, false, false).unwrap();
        let mv_req = json!({"cmd": "move", "scene_id": "s1", "x": 10, "y": 10, "w": 50, "h": 50});
        let mv_resp = ctrl_zero.handle_control_request(mv_req.as_object().unwrap());
        assert_eq!(mv_resp["ok"], true);
        assert_eq!(mv_resp["scene"]["w"], 1);
        assert_eq!(mv_resp["scene"]["h"], 1);
        assert_eq!(mv_resp["scene"]["x"], 0);
        assert_eq!(mv_resp["scene"]["y"], 0);

        // Oversized (>1 MiB) control socket line must be rejected cleanly without OOM.
        let seq = SOCK_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let sock_path = std::env::temp_dir().join(format!(
            "onix-scene-mux-cap-{}-{seq}.sock",
            std::process::id()
        ));
        let ctrl = Arc::new(SceneMuxController::new(
            SceneMuxConfig {
                region_file: None,
                screen_width: 1600,
                screen_height: 2400,
                scale: 2.0,
                ax_json: None,
                ax_cmd: None,
                include_system: false,
                min_size: 32,
            },
            None,
            WindowResizeCoordinator::new(None, None, false, 32),
        ));
        let listener = bind_control_socket(&sock_path).unwrap();
        let serve_path = sock_path.clone();
        let serve_ctrl = Arc::clone(&ctrl);
        let handle = std::thread::spawn(move || {
            serve_control_socket(listener, serve_path, serve_ctrl);
        });

        {
            let mut s = UnixStream::connect(&sock_path).unwrap();
            let oversized = vec![b'a'; MAX_CONTROL_LINE_BYTES + 128];
            let _ = s.write_all(&oversized);
            let mut reader = BufReader::new(s);
            let mut resp_line = String::new();
            reader.read_line(&mut resp_line).unwrap();
            let v: Value = serde_json::from_str(&resp_line).unwrap();
            assert_eq!(v["ok"], false);
            assert!(v["error"].as_str().unwrap_or("").contains("1 MiB"));
        }

        {
            let mut s2 = UnixStream::connect(&sock_path).unwrap();
            writeln!(s2, r#"{{"cmd":"shutdown"}}"#).unwrap();
            let mut reader = BufReader::new(s2);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(v["shutdown"], true);
        }

        handle.join().unwrap();
        assert!(!sock_path.exists());
    }
}
