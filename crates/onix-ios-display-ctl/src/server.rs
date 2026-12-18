// SPDX-License-Identifier: Apache-2.0

//! Host-side Dynamic Display & Multi-Display Control Plane daemon (`onix-simfb-ctrl-v1`).
//!
//! Manages up to `MAX_DISPLAYS` (8) logical displays (`display_id` 0..7):
//! - Proxies mutations to `--simfb-backend-sock` when reachable.
//! - Otherwise runs live host fallback: `simhid.sock` orientation sync,
//!   `onix-ios-scene-mux` resize forwarding, and atomic SFBR v3 synthetic ring updates.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

const MAX_CLIENT_LINE_BYTES: usize = 1024 * 1024;

use serde_json::{Map, Value, json};

use crate::ipc::{send_hid_line, send_unix_ndjson};
use crate::sfbr::{AtomicSyntheticSfbrRing, absolutize_path};
use crate::types::{
    DaemonStats, DisplayEntry, MAX_DISPLAYS, PROTOCOL_VERSION, compute_reflow_geometry,
    derive_ring_path, find_preset, orientation_for_dims, parse_logical_size, preset_names_csv,
    validate_dim_f64, validate_dim_value, validate_display_id_value, validate_scale_f64,
    validate_scale_value,
};

static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_stop_signal(_sig: libc::c_int) {
    SIGNAL_STOP.store(true, Ordering::SeqCst);
}

pub fn install_signal_handlers() {
    SIGNAL_STOP.store(false, Ordering::SeqCst);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_stop_signal as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }
}

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub ctrl_sock: String,
    pub width: i64,
    pub height: i64,
    pub scale: f64,
    pub simfb_backend_sock: Option<String>,
    pub hid_sock: Option<String>,
    pub auto_orientation: Option<bool>,
    pub scene_ctrl_sock: Option<String>,
    pub scene_id: Option<String>,
    pub ring_path: Option<String>,
    pub synthetic_sfbr: Option<String>,
    pub fps: f64,
    pub ready_file: Option<String>,
}

struct DaemonState {
    displays: BTreeMap<u32, DisplayEntry>,
    last_orientation: Option<&'static str>,
    synthetic_rings: BTreeMap<u32, Arc<AtomicSyntheticSfbrRing>>,
    stats: DaemonStats,
}

pub struct DisplayControlDaemon {
    ctrl_sock: String,
    simfb_backend_sock: Option<String>,
    hid_sock: Option<String>,
    auto_orientation: bool,
    scene_ctrl_sock: Option<String>,
    scene_id: Option<String>,
    synthetic_sfbr: Option<String>,
    base_ring_path: String,
    fps: f64,
    ready_file: Option<String>,
    state: Mutex<DaemonState>,
    stop_lock: Mutex<bool>,
    stop_cvar: Condvar,
}

impl DisplayControlDaemon {
    pub fn new(cfg: DaemonConfig) -> Result<Self, String> {
        let ctrl_sock = absolutize_path(Path::new(&cfg.ctrl_sock))
            .map_err(|e| format!("invalid ctrl_sock: {e}"))?
            .to_string_lossy()
            .into_owned();
        let synthetic_sfbr = match cfg.synthetic_sfbr {
            Some(ref p) if !p.is_empty() => Some(
                absolutize_path(Path::new(p))
                    .map_err(|e| format!("invalid synthetic_sfbr: {e}"))?
                    .to_string_lossy()
                    .into_owned(),
            ),
            _ => None,
        };
        let base_ring_path = if let Some(ref s) = synthetic_sfbr {
            s.clone()
        } else if let Some(ref r) = cfg.ring_path
            && !r.is_empty()
        {
            absolutize_path(Path::new(r))
                .map_err(|e| format!("invalid ring_path: {e}"))?
                .to_string_lossy()
                .into_owned()
        } else {
            "/dev/shm/x86sim-simfb.ring".to_string()
        };

        let init_w = validate_dim_f64(cfg.width as f64, "width")?;
        let init_h = validate_dim_f64(cfg.height as f64, "height")?;
        let init_s = validate_scale_f64(cfg.scale)?;
        let fps = if cfg.fps.is_finite() {
            cfg.fps.clamp(1.0, 120.0)
        } else {
            30.0
        };
        let auto_orientation = cfg.auto_orientation.unwrap_or(cfg.hid_sock.is_some());

        let mut displays = BTreeMap::new();
        displays.insert(
            0,
            DisplayEntry::primary(init_w, init_h, init_s, base_ring_path.clone()),
        );
        let last_orientation = orientation_for_dims(init_w, init_h);

        let mut synthetic_rings = BTreeMap::new();
        if let Some(ref ring_path) = synthetic_sfbr {
            let ring = AtomicSyntheticSfbrRing::new(ring_path, init_w, init_h, 0)
                .map_err(|e| format!("failed to initialize synthetic SFBR ring: {e}"))?;
            synthetic_rings.insert(0, Arc::new(ring));
        }

        Ok(Self {
            ctrl_sock,
            simfb_backend_sock: cfg.simfb_backend_sock,
            hid_sock: cfg.hid_sock,
            auto_orientation,
            scene_ctrl_sock: cfg.scene_ctrl_sock,
            scene_id: cfg.scene_id,
            synthetic_sfbr,
            base_ring_path,
            fps,
            ready_file: cfg.ready_file,
            state: Mutex::new(DaemonState {
                displays,
                last_orientation,
                synthetic_rings,
                stats: DaemonStats::default(),
            }),
            stop_lock: Mutex::new(false),
            stop_cvar: Condvar::new(),
        })
    }

    pub fn request_stop(&self) {
        let mut stopped = self.stop_lock.lock().unwrap_or_else(|e| e.into_inner());
        *stopped = true;
        self.stop_cvar.notify_all();
    }

    fn is_stopping(&self) -> bool {
        if SIGNAL_STOP.load(Ordering::Relaxed) {
            return true;
        }
        *self.stop_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn display_snapshot(state: &DaemonState, entry: &DisplayEntry) -> Value {
        let ring_stat = state
            .synthetic_rings
            .get(&entry.display_id)
            .map(|r| r.stat_info());
        entry.to_json(ring_stat)
    }

    fn try_proxy(&self, payload: &Value) -> Option<Value> {
        let sock = self.simfb_backend_sock.as_deref()?;
        if sock.is_empty() || !Path::new(sock).exists() {
            return None;
        }
        match send_unix_ndjson(sock, payload, 2.0, true) {
            Ok(Some(reply)) if reply.is_object() => Some(reply),
            _ => None,
        }
    }

    fn update_scene_mux(&self, width: u32, height: u32) -> bool {
        let Some(ref sock) = self.scene_ctrl_sock else {
            return false;
        };
        let mut target_scene = self.scene_id.clone();
        if target_scene.is_none()
            && let Ok(Some(listing)) =
                send_unix_ndjson(sock, &json!({ "cmd": "list-scenes" }), 1.5, true)
            && let Some(scenes) = listing.get("scenes").and_then(Value::as_object)
            && scenes.len() == 1
        {
            target_scene = scenes.keys().next().cloned();
        }
        let Some(scene_id) = target_scene else {
            return false;
        };
        match send_unix_ndjson(
            sock,
            &json!({
                "cmd": "resize",
                "scene_id": scene_id,
                "w": width,
                "h": height,
            }),
            1.5,
            true,
        ) {
            Ok(Some(reply)) => reply.get("ok").and_then(Value::as_bool).unwrap_or(false),
            _ => false,
        }
    }

    /// Handle one parsed JSON request. Returns `(response_json, should_shutdown)`.
    pub fn handle_request(&self, req: &Value) -> (Value, bool) {
        let Some(obj) = req.as_object() else {
            return (
                json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "error": "request must be a JSON object",
                }),
                false,
            );
        };

        let Some(raw_cmd) = obj.get("cmd").and_then(Value::as_str) else {
            return (
                json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "error": "missing required 'cmd' field",
                }),
                false,
            );
        };
        let cmd = raw_cmd.trim();
        if cmd.is_empty() {
            return (
                json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "error": "missing required 'cmd' field",
                }),
                false,
            );
        }

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.total_requests += 1;
        }

        match cmd {
            "display-resize" | "resize" => (self.handle_resize(obj), false),
            "display-reflow" | "reflow" => (self.handle_reflow(obj, None), false),
            "display-preset" | "preset" => (self.handle_preset(obj), false),
            "display-add" | "add" => (self.handle_add(obj), false),
            "display-remove" | "remove" => (self.handle_remove(obj), false),
            "display-list" | "list" => (self.handle_list(), false),
            "status" => (self.handle_status(), false),
            "shutdown" => (
                json!({
                    "ok": true,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "shutdown",
                }),
                true,
            ),
            other => (
                json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": other,
                    "error": format!("unsupported command: {other}"),
                }),
                false,
            ),
        }
    }

    fn handle_resize(&self, req: &Map<String, Value>) -> Value {
        let parsed = (|| -> Result<(u32, u32, u32, f64), String> {
            let did = match req.get("display_id") {
                Some(v) => validate_display_id_value(v, true)?,
                None => 0,
            };
            let w = validate_dim_value(req.get("width").or_else(|| req.get("w")), "width")?;
            let h = validate_dim_value(req.get("height").or_else(|| req.get("h")), "height")?;
            let cur_scale = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let Some(d) = st.displays.get(&did) else {
                    return Err(format!("display_id {did} is not active"));
                };
                d.scale
            };
            let s = match req.get("scale") {
                Some(v) if !v.is_null() => validate_scale_value(Some(v))?,
                _ => cur_scale,
            };
            Ok((did, w, h, s))
        })();

        let (did, w, h, s) = match parsed {
            Ok(v) => v,
            Err(err) => {
                return json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-resize",
                    "error": err,
                });
            }
        };

        let mut forward_map = Map::new();
        forward_map.insert("cmd".to_string(), json!("display-resize"));
        forward_map.insert("display_id".to_string(), json!(did));
        forward_map.insert("width".to_string(), json!(w));
        forward_map.insert("height".to_string(), json!(h));
        forward_map.insert("scale".to_string(), json!(s));
        if let Some(replug) = req.get("replug").and_then(Value::as_bool) {
            forward_map.insert("replug".to_string(), json!(replug));
        }
        let forward_payload = Value::Object(forward_map);

        let backend_reply = self.try_proxy(&forward_payload);
        let proxied = backend_reply.is_some();
        if let Some(ref reply) = backend_reply
            && !reply.get("ok").and_then(Value::as_bool).unwrap_or(false)
        {
            let err = reply
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("backend rejected display-resize");
            return json!({
                "ok": false,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-resize",
                "mode": "proxy",
                "error": err,
            });
        }

        let mut hid_sent_orientation: Option<&'static str> = None;
        let mut scene_updated = false;
        let mut ring_resized = false;
        let mut ring_stat: Option<Value> = None;
        let need_orientation: Option<&'static str>;
        let snap: Value;

        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.displays.contains_key(&did) {
                return json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-resize",
                    "error": format!("display_id {did} is not active"),
                });
            }

            if let Some(ring) = st.synthetic_rings.get(&did).cloned() {
                if let Err(err) = ring.resize(w, h) {
                    return json!({
                        "ok": false,
                        "protocol": PROTOCOL_VERSION,
                        "cmd": "display-resize",
                        "error": format!("failed to resize synthetic SFBR ring: {err}"),
                    });
                }
                ring_resized = true;
                ring_stat = Some(ring.stat_info());
                st.stats.synthetic_ring_resizes += 1;
            }

            let d = st.displays.get_mut(&did).expect("checked active display");
            d.width = w;
            d.height = h;
            d.scale = s;
            d.generation += 1;
            d.orientation = orientation_for_dims(w, h);
            if let Some(ref reply) = backend_reply
                && let Some(bd) = reply.get("display").and_then(Value::as_object)
                && let Some(rp) = bd.get("ring_path").and_then(Value::as_str)
                && !rp.is_empty()
            {
                d.ring_path = rp.to_string();
            }

            st.stats.resize_count += 1;
            if proxied {
                st.stats.proxy_forwards += 1;
            } else {
                st.stats.fallback_applies += 1;
            }

            if !proxied && did == 0 && self.hid_sock.is_some() && self.auto_orientation {
                let target_orient = orientation_for_dims(w, h);
                if target_orient.is_some() && target_orient != st.last_orientation {
                    need_orientation = target_orient;
                } else {
                    need_orientation = None;
                }
            } else {
                need_orientation = None;
            }

            let d_ref = &st.displays[&did];
            snap = Self::display_snapshot(&st, d_ref);
        }

        if let (Some(orient), Some(hid_sock)) = (need_orientation, &self.hid_sock)
            && send_hid_line(hid_sock, &format!("orientation {orient}"), 1.5)
        {
            hid_sent_orientation = Some(orient);
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.last_orientation = Some(orient);
            st.stats.hid_orientations_sent += 1;
        }

        if !proxied && did == 0 && self.scene_ctrl_sock.is_some() && self.update_scene_mux(w, h) {
            scene_updated = true;
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.scene_updates_sent += 1;
        }

        json!({
            "ok": true,
            "protocol": PROTOCOL_VERSION,
            "cmd": "display-resize",
            "mode": if proxied { "proxy" } else { "fallback" },
            "display": snap,
            "fallback": {
                "hid_orientation": hid_sent_orientation,
                "scene_updated": scene_updated,
                "synthetic_sfbr_resized": ring_resized,
                "synthetic_ring": ring_stat,
            },
        })
    }

    fn handle_reflow(&self, req: &Map<String, Value>, preset_name: Option<&str>) -> Value {
        let parsed = (|| -> Result<(u32, crate::types::ReflowGeometry), String> {
            let did = match req.get("display_id").or_else(|| req.get("display")) {
                Some(v) => validate_display_id_value(v, true)?,
                None => 0,
            };
            let cur_scale = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let Some(d) = st.displays.get(&did) else {
                    return Err(format!("display_id {did} is not active"));
                };
                d.scale
            };

            let (lw, lh) = match req.get("logical_size") {
                Some(v) if !v.is_null() => {
                    let s = match v.as_str() {
                        Some(s) => s.to_string(),
                        None => v.to_string(),
                    };
                    parse_logical_size(&s)?
                }
                _ => {
                    let lw_raw = req
                        .get("logical_width")
                        .or_else(|| req.get("width"))
                        .or_else(|| req.get("w"));
                    let lh_raw = req
                        .get("logical_height")
                        .or_else(|| req.get("height"))
                        .or_else(|| req.get("h"));
                    match (lw_raw, lh_raw) {
                        (Some(w_val), Some(h_val)) if !w_val.is_null() && !h_val.is_null() => {
                            let lw = w_val
                                .as_f64()
                                .ok_or_else(|| "logical_width must be a number".to_string())?;
                            let lh = h_val
                                .as_f64()
                                .ok_or_else(|| "logical_height must be a number".to_string())?;
                            (lw, lh)
                        }
                        _ => {
                            return Err(
                                "display-reflow requires logical_size or logical_width & logical_height"
                                    .to_string(),
                            );
                        }
                    }
                }
            };

            let req_scale = match req.get("scale") {
                Some(v) if !v.is_null() => validate_scale_value(Some(v))?,
                _ => cur_scale,
            };
            let geom = compute_reflow_geometry(lw, lh, req_scale)?;
            Ok((did, geom))
        })();

        let (did, geom) = match parsed {
            Ok(v) => v,
            Err(err) => {
                return json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-reflow",
                    "error": err,
                });
            }
        };

        let mut resize_req = Map::new();
        resize_req.insert("cmd".to_string(), json!("display-resize"));
        resize_req.insert("display_id".to_string(), json!(did));
        resize_req.insert("width".to_string(), json!(geom.physical_width));
        resize_req.insert("height".to_string(), json!(geom.physical_height));
        resize_req.insert("scale".to_string(), json!(f64::from(geom.uikit_scale)));

        let resize_resp = self.handle_resize(&resize_req);
        let geom_json = geom.to_json();
        if !resize_resp
            .get("ok")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return json!({
                "ok": false,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-reflow",
                "mode": resize_resp.get("mode").cloned().unwrap_or_else(|| json!("fallback")),
                "error": resize_resp
                    .get("error")
                    .cloned()
                    .unwrap_or_else(|| json!("display-resize failed during reflow")),
                "reflow": geom_json,
            });
        }

        let snap = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stats.reflow_count += 1;
            if let Some(d) = st.displays.get_mut(&did) {
                d.logical_width = Some(geom.logical_width.clone());
                d.logical_height = Some(geom.logical_height.clone());
                d.requested_scale = Some(geom.requested_scale);
                d.uikit_scale = Some(geom.uikit_scale);
                d.size_classes = Some((geom.horizontal_size_class, geom.vertical_size_class));
                d.zero_letterbox = true;
                if let Some(p) = preset_name {
                    d.preset = Some(p.to_string());
                }
                let d_ref = &st.displays[&did];
                Self::display_snapshot(&st, d_ref)
            } else {
                resize_resp
                    .get("display")
                    .cloned()
                    .unwrap_or(Value::Null)
            }
        };

        let mut out = Map::new();
        out.insert("ok".to_string(), json!(true));
        out.insert("protocol".to_string(), json!(PROTOCOL_VERSION));
        out.insert("cmd".to_string(), json!("display-reflow"));
        out.insert(
            "mode".to_string(),
            resize_resp
                .get("mode")
                .cloned()
                .unwrap_or_else(|| json!("fallback")),
        );
        out.insert("display".to_string(), snap);
        out.insert("reflow".to_string(), geom_json);
        out.insert(
            "fallback".to_string(),
            resize_resp
                .get("fallback")
                .cloned()
                .unwrap_or_else(|| json!({})),
        );
        if let Some(p) = preset_name {
            out.insert("preset".to_string(), json!(p));
        }
        Value::Object(out)
    }

    fn handle_preset(&self, req: &Map<String, Value>) -> Value {
        let name_opt = req
            .get("preset")
            .or_else(|| req.get("name"))
            .and_then(Value::as_str);
        let Some(name) = name_opt else {
            return json!({
                "ok": false,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-preset",
                "error": format!("unknown preset None; expected one of {}", preset_names_csv()),
            });
        };
        let Some(cfg) = find_preset(name) else {
            return json!({
                "ok": false,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-preset",
                "error": format!("unknown preset '{name}'; expected one of {}", preset_names_csv()),
            });
        };

        let mut reflow_req = Map::new();
        reflow_req.insert("cmd".to_string(), json!("display-reflow"));
        if let Some(did) = req.get("display_id").or_else(|| req.get("display")) {
            reflow_req.insert("display_id".to_string(), did.clone());
        } else {
            reflow_req.insert("display_id".to_string(), json!(0));
        }
        reflow_req.insert("logical_width".to_string(), json!(cfg.logical_width));
        reflow_req.insert("logical_height".to_string(), json!(cfg.logical_height));
        if let Some(scale) = req.get("scale") {
            reflow_req.insert("scale".to_string(), scale.clone());
        } else {
            reflow_req.insert("scale".to_string(), json!(cfg.scale));
        }

        let mut resp = self.handle_reflow(&reflow_req, Some(cfg.name));
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("cmd".to_string(), json!("display-preset"));
            obj.insert("preset".to_string(), json!(cfg.name));
        }
        resp
    }

    fn handle_add(&self, req: &Map<String, Value>) -> Value {
        let parsed = (|| -> Result<(u32, u32, u32, f64, String), String> {
            let w = validate_dim_value(req.get("width").or_else(|| req.get("w")), "width")?;
            let h = validate_dim_value(req.get("height").or_else(|| req.get("h")), "height")?;
            let s = match req.get("scale") {
                Some(v) => validate_scale_value(Some(v))?,
                None => 2.0,
            };
            let did = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match req.get("display_id") {
                    Some(v) if !v.is_null() => {
                        let d = validate_display_id_value(v, false)?;
                        if st.displays.contains_key(&d) {
                            return Err(format!("display_id {d} already exists"));
                        }
                        d
                    }
                    _ => (1..MAX_DISPLAYS)
                        .find(|i| !st.displays.contains_key(i))
                        .ok_or_else(|| "maximum display count reached".to_string())?,
                }
            };
            let ring_path = match req.get("ring_path") {
                Some(v) if !v.is_null() => {
                    let Some(s_raw) = v.as_str() else {
                        return Err("ring_path must be a non-empty string when provided".to_string());
                    };
                    let trimmed = s_raw.trim();
                    if trimmed.is_empty() {
                        return Err("ring_path must be a non-empty string when provided".to_string());
                    }
                    absolutize_path(Path::new(trimmed))
                        .map_err(|e| format!("invalid ring_path: {e}"))?
                        .to_string_lossy()
                        .into_owned()
                }
                _ => derive_ring_path(&self.base_ring_path, did),
            };
            Ok((did, w, h, s, ring_path))
        })();

        let (did, w, h, s, ring_path) = match parsed {
            Ok(v) => v,
            Err(err) => {
                return json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-add",
                    "error": err,
                });
            }
        };

        let forward_payload = json!({
            "cmd": "display-add",
            "display_id": did,
            "width": w,
            "height": h,
            "scale": s,
            "ring_path": ring_path,
        });
        let backend_reply = self.try_proxy(&forward_payload);
        let proxied = backend_reply.is_some();
        if let Some(ref reply) = backend_reply
            && !reply.get("ok").and_then(Value::as_bool).unwrap_or(false)
        {
            let err = reply
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("backend rejected display-add");
            return json!({
                "ok": false,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-add",
                "mode": "proxy",
                "error": err,
            });
        }

        let snap = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.displays.contains_key(&did) {
                return json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-add",
                    "error": format!("display_id {did} already exists"),
                });
            }
            let mut entry = DisplayEntry::external(did, w, h, s, ring_path);
            if let Some(ref reply) = backend_reply
                && let Some(bd) = reply.get("display").and_then(Value::as_object)
            {
                if let Some(uid) = bd.get("uid").and_then(Value::as_str) {
                    entry.uid = uid.to_string();
                }
                if let Some(name) = bd.get("name").and_then(Value::as_str) {
                    entry.name = name.to_string();
                }
                if let Some(rp) = bd.get("ring_path").and_then(Value::as_str) {
                    entry.ring_path = rp.to_string();
                }
                if let Some(sfb_id) = bd.get("sfb_id").and_then(Value::as_u64) {
                    entry.sfb_id = sfb_id as u32;
                }
            }

            if self.synthetic_sfbr.is_some() {
                match AtomicSyntheticSfbrRing::new(&entry.ring_path, w, h, did) {
                    Ok(ring) => {
                        st.synthetic_rings.insert(did, Arc::new(ring));
                    }
                    Err(err) => {
                        return json!({
                            "ok": false,
                            "protocol": PROTOCOL_VERSION,
                            "cmd": "display-add",
                            "error": format!("failed to create synthetic SFBR ring: {err}"),
                        });
                    }
                }
            }

            st.displays.insert(did, entry);
            st.stats.add_count += 1;
            if proxied {
                st.stats.proxy_forwards += 1;
            } else {
                st.stats.fallback_applies += 1;
            }
            let d_ref = &st.displays[&did];
            Self::display_snapshot(&st, d_ref)
        };

        json!({
            "ok": true,
            "protocol": PROTOCOL_VERSION,
            "cmd": "display-add",
            "mode": if proxied { "proxy" } else { "fallback" },
            "display": snap,
        })
    }

    fn handle_remove(&self, req: &Map<String, Value>) -> Value {
        let did = match (|| -> Result<u32, String> {
            let Some(raw) = req.get("display_id") else {
                return Err("missing required display_id".to_string());
            };
            let did = validate_display_id_value(raw, false)?;
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.displays.contains_key(&did) {
                return Err(format!("display_id {did} is not active"));
            }
            Ok(did)
        })() {
            Ok(d) => d,
            Err(err) => {
                return json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "cmd": "display-remove",
                    "error": err,
                });
            }
        };

        let forward_payload = json!({
            "cmd": "display-remove",
            "display_id": did,
        });
        let backend_reply = self.try_proxy(&forward_payload);
        let proxied = backend_reply.is_some();
        if let Some(ref reply) = backend_reply
            && !reply.get("ok").and_then(Value::as_bool).unwrap_or(false)
        {
            let err = reply
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("backend rejected display-remove");
            return json!({
                "ok": false,
                "protocol": PROTOCOL_VERSION,
                "cmd": "display-remove",
                "mode": "proxy",
                "error": err,
            });
        }

        let ring_to_close = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.displays.remove(&did);
            let ring = st.synthetic_rings.remove(&did);
            st.stats.remove_count += 1;
            if proxied {
                st.stats.proxy_forwards += 1;
            } else {
                st.stats.fallback_applies += 1;
            }
            ring
        };

        if let Some(ring) = ring_to_close {
            ring.close(true);
        }

        json!({
            "ok": true,
            "protocol": PROTOCOL_VERSION,
            "cmd": "display-remove",
            "mode": if proxied { "proxy" } else { "fallback" },
            "display_id": did,
        })
    }

    fn handle_list(&self) -> Value {
        let items: Vec<Value> = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.displays
                .values()
                .map(|d| Self::display_snapshot(&st, d))
                .collect()
        };
        json!({
            "ok": true,
            "protocol": PROTOCOL_VERSION,
            "cmd": "display-list",
            "max_displays": MAX_DISPLAYS,
            "displays": items,
        })
    }

    pub fn handle_status(&self) -> Value {
        let backend_live = self
            .simfb_backend_sock
            .as_deref()
            .is_some_and(|p| !p.is_empty() && Path::new(p).exists());
        let (items, stats_copy, last_orient) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let items: Vec<Value> = st
                .displays
                .values()
                .map(|d| Self::display_snapshot(&st, d))
                .collect();
            (items, st.stats.clone(), st.last_orientation)
        };
        json!({
            "ok": true,
            "protocol": PROTOCOL_VERSION,
            "cmd": "status",
            "pid": std::process::id(),
            "mode": if backend_live { "proxy" } else { "fallback" },
            "ctrl_sock": self.ctrl_sock,
            "simfb_backend_sock": self.simfb_backend_sock,
            "backend_live": backend_live,
            "hid_sock": self.hid_sock,
            "auto_orientation": self.auto_orientation,
            "last_orientation": last_orient,
            "scene_ctrl_sock": self.scene_ctrl_sock,
            "scene_id": self.scene_id,
            "synthetic_sfbr": self.synthetic_sfbr,
            "max_displays": MAX_DISPLAYS,
            "active_displays": items.len(),
            "stats": stats_copy,
            "displays": items,
        })
    }

    fn publisher_loop(&self) {
        let interval = Duration::from_secs_f64(1.0 / self.fps);
        loop {
            {
                let stopped = self.stop_lock.lock().unwrap_or_else(|e| e.into_inner());
                if *stopped || SIGNAL_STOP.load(Ordering::Relaxed) {
                    break;
                }
                let (stopped_after, _) = self
                    .stop_cvar
                    .wait_timeout(stopped, interval)
                    .unwrap_or_else(|e| e.into_inner());
                if *stopped_after || SIGNAL_STOP.load(Ordering::Relaxed) {
                    break;
                }
            }
            let rings: Vec<Arc<AtomicSyntheticSfbrRing>> = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.synthetic_rings.values().cloned().collect()
            };
            for ring in rings {
                if self.is_stopping() {
                    break;
                }
                let _ = ring.publish_next();
            }
        }
    }

    fn handle_client(&self, mut stream: UnixStream) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];

        while !self.is_stopping() {
            let n = match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => break,
            };
            buf.extend_from_slice(&chunk[..n]);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                if pos > MAX_CLIENT_LINE_BYTES {
                    let resp = json!({
                        "ok": false,
                        "protocol": PROTOCOL_VERSION,
                        "error": format!("request line exceeds {MAX_CLIENT_LINE_BYTES}-byte limit"),
                    });
                    let mut out = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_string());
                    out.push('\n');
                    let _ = stream.write_all(out.as_bytes());
                    let _ = stream.flush();
                    return;
                }
                let raw_line: Vec<u8> = buf.drain(..=pos).collect();
                let line = &raw_line[..raw_line.len() - 1];
                if line.iter().all(|b| b.is_ascii_whitespace()) {
                    continue;
                }
                self.process_raw_line(&mut stream, line);
                if self.is_stopping() {
                    return;
                }
            }
            if buf.len() > MAX_CLIENT_LINE_BYTES {
                let resp = json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "error": format!("request line exceeds {MAX_CLIENT_LINE_BYTES}-byte limit"),
                });
                let mut out = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_string());
                out.push('\n');
                let _ = stream.write_all(out.as_bytes());
                let _ = stream.flush();
                return;
            }
        }
        if !buf.iter().all(|b| b.is_ascii_whitespace()) && !self.is_stopping() {
            self.process_raw_line(&mut stream, &buf);
        }
    }

    fn process_raw_line(&self, stream: &mut UnixStream, raw_line: &[u8]) {
        let (resp, should_stop) = match std::str::from_utf8(raw_line) {
            Err(err) => (
                json!({
                    "ok": false,
                    "protocol": PROTOCOL_VERSION,
                    "error": format!("malformed JSON: {err}"),
                }),
                false,
            ),
            Ok(text) => match serde_json::from_str::<Value>(text) {
                Err(err) => (
                    json!({
                        "ok": false,
                        "protocol": PROTOCOL_VERSION,
                        "error": format!("malformed JSON: {err}"),
                    }),
                    false,
                ),
                Ok(req) => self.handle_request(&req),
            },
        };

        let mut out = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_string());
        out.push('\n');
        // Fire-and-forget clients (e.g. onix-x86sim-surface-bridge) close after write.
        let _ = stream.write_all(out.as_bytes());
        let _ = stream.flush();

        if should_stop {
            self.request_stop();
        }
    }

    pub fn serve_forever(self: Arc<Self>) -> io::Result<i32> {
        let sock_path = Path::new(&self.ctrl_sock);
        if let Some(parent) = sock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        if let Ok(meta) = fs::symlink_metadata(sock_path) {
            if meta.file_type().is_socket() {
                let _ = fs::remove_file(sock_path);
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("refusing to unlink non-socket path: {}", sock_path.display()),
                ));
            }
        }

        let listener = UnixListener::bind(sock_path)?;
        listener.set_nonblocking(true)?;

        let pub_handle = if self.synthetic_sfbr.is_some() {
            let daemon_clone = Arc::clone(&self);
            Some(thread::spawn(move || daemon_clone.publisher_loop()))
        } else {
            None
        };

        if let Some(ref ready_file) = self.ready_file {
            let ready_abs = absolutize_path(Path::new(ready_file))?;
            if let Some(parent) = ready_abs.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            let tmp_ready = format!("{}.tmp.{}", ready_file, std::process::id());
            let mut status_json = serde_json::to_string(&self.handle_status())
                .unwrap_or_else(|_| "{}".to_string());
            status_json.push('\n');
            fs::write(&tmp_ready, status_json)?;
            fs::rename(&tmp_ready, ready_file)?;
        }

        let listen_fd = listener.as_raw_fd();
        while !self.is_stopping() {
            let mut pfd = libc::pollfd {
                fd: listen_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if rc == 0 {
                continue;
            }
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let daemon_clone = Arc::clone(&self);
                        thread::spawn(move || daemon_clone.handle_client(stream));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }

        self.request_stop();
        drop(listener);
        if let Some(handle) = pub_handle {
            let _ = handle.join();
        }
        let rings: Vec<Arc<AtomicSyntheticSfbrRing>> = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let vals: Vec<_> = st.synthetic_rings.values().cloned().collect();
            st.synthetic_rings.clear();
            vals
        };
        for ring in rings {
            ring.close(false);
        }
        if fs::symlink_metadata(sock_path).is_ok_and(|m| m.file_type().is_socket()) {
            let _ = fs::remove_file(sock_path);
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn failed_hid_send_does_not_update_last_orientation_and_failed_ring_resize_keeps_state() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "onix-dispctl-test-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let ring = dir.join("simfb.ring");
        let missing_hid = dir.join("no-such-hid.sock");
        let ctrl_sock = dir.join("ctrl.sock");

        let daemon = DisplayControlDaemon::new(DaemonConfig {
            ctrl_sock: ctrl_sock.to_string_lossy().into_owned(),
            width: 390,
            height: 844,
            scale: 3.0,
            simfb_backend_sock: None,
            hid_sock: Some(missing_hid.to_string_lossy().into_owned()),
            auto_orientation: Some(true),
            scene_ctrl_sock: None,
            scene_id: None,
            ring_path: None,
            synthetic_sfbr: Some(ring.to_string_lossy().into_owned()),
            fps: 10.0,
            ready_file: None,
        })
        .expect("daemon");

        assert_eq!(daemon.handle_status()["last_orientation"], json!("portrait"));

        // Resize to landscape while HID socket is unreachable: resize succeeds, but
        // last_orientation MUST remain "portrait" because send_hid_line returned false!
        let (resp, _) = daemon.handle_request(&json!({
            "cmd": "display-resize",
            "display_id": 0,
            "width": 844,
            "height": 390,
        }));
        assert_eq!(resp["ok"], json!(true));
        assert_eq!(resp["fallback"]["hid_orientation"], Value::Null);
        assert_eq!(daemon.handle_status()["last_orientation"], json!("portrait"));

        // Close ring so next ring.resize fails: display dimensions must NOT mutate!
        {
            let st = daemon.state.lock().unwrap();
            st.synthetic_rings.get(&0).unwrap().close(false);
        }
        let (resp_fail, _) = daemon.handle_request(&json!({
            "cmd": "display-resize",
            "display_id": 0,
            "width": 1024,
            "height": 768,
        }));
        assert_eq!(resp_fail["ok"], json!(false));
        let status = daemon.handle_status();
        assert_eq!(status["displays"][0]["width"], json!(844));
        assert_eq!(status["displays"][0]["height"], json!(390));

        let _ = fs::remove_dir_all(&dir);
    }
}
