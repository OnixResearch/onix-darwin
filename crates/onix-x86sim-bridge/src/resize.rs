// SPDX-License-Identifier: Apache-2.0

//! Debounced dynamic window resize handler forwarding to `simfb-ctrl-sock`,
//! `onix-ios-scene-mux` (`scene-ctrl-sock`), and `simhid.sock` auto-orientation.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::input::normalize_orientation;
use crate::wire::send_unix_ndjson;

pub const DEFAULT_RESIZE_DEBOUNCE_MS: f64 = 120.0;

#[must_use]
pub fn resolve_dynamic_resize_flag(
    dynamic_resize_opt: Option<bool>,
    simfb_ctrl_sock: Option<&str>,
    scene_ctrl_sock: Option<&str>,
    auto_orientation: bool,
) -> bool {
    if let Some(v) = dynamic_resize_opt {
        return v;
    }
    simfb_ctrl_sock.is_some_and(|s| !s.is_empty())
        || scene_ctrl_sock.is_some_and(|s| !s.is_empty())
        || auto_orientation
}

/// Validate and extract `(width, height, scale)` from a resize JSON object.
#[must_use]
pub fn parse_resize_event(ev: &Value) -> Option<(u32, u32, f64)> {
    let obj = ev.as_object()?;
    let w_raw = obj.get("width").or_else(|| obj.get("w"))?;
    let h_raw = obj.get("height").or_else(|| obj.get("h"))?;
    if w_raw.is_boolean() || h_raw.is_boolean() {
        return None;
    }
    let wf = w_raw.as_f64()?;
    let hf = h_raw.as_f64()?;
    if !(wf.is_finite() && hf.is_finite()) {
        return None;
    }
    let wi = wf.round_ties_even() as i64;
    let hi = hf.round_ties_even() as i64;
    if wi < 1 || hi < 1 || wi > u32::MAX as i64 || hi > u32::MAX as i64 {
        return None;
    }

    let scale = match obj.get("scale") {
        None | Some(Value::Null) => 1.0,
        Some(v) => {
            if v.is_boolean() {
                return None;
            }
            let sf = v.as_f64()?;
            if !sf.is_finite() || sf <= 0.0 {
                return None;
            }
            sf
        }
    };
    Some((wi as u32, hi as u32, scale))
}

pub type SendOrientationFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

struct ResizeInner {
    enabled: bool,
    debounce_ms: f64,
    debounce: Duration,
    simfb_ctrl_sock: Option<String>,
    scene_ctrl_sock: Option<String>,
    scene_id: Option<String>,
    auto_orientation: bool,
    send_orientation_fn: Option<SendOrientationFn>,
    pending: Option<(u32, u32, f64)>,
    deadline: Option<Instant>,
    closed: bool,
    last_auto_orientation: Option<String>,
    events_received: u64,
    events_dispatched: u64,
    simfb_dispatches: u64,
    scene_dispatches: u64,
    orientation_dispatches: u64,
    last_resize: Option<(u32, u32, f64)>,
}

pub struct ResizeConfig {
    pub enabled: bool,
    pub debounce_ms: f64,
    pub simfb_ctrl_sock: Option<String>,
    pub scene_ctrl_sock: Option<String>,
    pub scene_id: Option<String>,
    pub auto_orientation: bool,
}

/// Coalesces rapid window resize events over `--resize-debounce-ms` and
/// dispatches the settled `(width, height, scale)` to simfb-ctrl-sock,
/// scene-ctrl-sock, and auto-orientation.
pub struct DebouncedResizeHandler {
    shared: Arc<(Mutex<ResizeInner>, Condvar)>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl DebouncedResizeHandler {
    #[must_use]
    pub fn new(cfg: ResizeConfig) -> Arc<Self> {
        let debounce_ms = cfg.debounce_ms.max(0.0);
        let shared = Arc::new((
            Mutex::new(ResizeInner {
                enabled: cfg.enabled,
                debounce_ms,
                debounce: Duration::from_secs_f64(debounce_ms / 1000.0),
                simfb_ctrl_sock: cfg.simfb_ctrl_sock.filter(|s| !s.is_empty()),
                scene_ctrl_sock: cfg.scene_ctrl_sock.filter(|s| !s.is_empty()),
                scene_id: cfg.scene_id.filter(|s| !s.is_empty()),
                auto_orientation: cfg.auto_orientation,
                send_orientation_fn: None,
                pending: None,
                deadline: None,
                closed: false,
                last_auto_orientation: None,
                events_received: 0,
                events_dispatched: 0,
                simfb_dispatches: 0,
                scene_dispatches: 0,
                orientation_dispatches: 0,
                last_resize: None,
            }),
            Condvar::new(),
        ));

        let shared_bg = Arc::clone(&shared);
        let worker = thread::spawn(move || Self::worker_loop(shared_bg));

        Arc::new(Self {
            shared,
            worker: Mutex::new(Some(worker)),
        })
    }

    fn worker_loop(shared: Arc<(Mutex<ResizeInner>, Condvar)>) {
        let (lock, cv) = &*shared;
        loop {
            let to_dispatch = {
                let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if g.closed {
                        return;
                    }
                    if let (Some(pending), Some(deadline)) = (g.pending, g.deadline) {
                        let now = Instant::now();
                        if now >= deadline {
                            g.pending = None;
                            g.deadline = None;
                            break Some(pending);
                        }
                        let wait = deadline.saturating_duration_since(now);
                        let (next_g, _) = cv
                            .wait_timeout(g, wait)
                            .unwrap_or_else(|e| e.into_inner());
                        g = next_g;
                    } else {
                        g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                }
            };
            if let Some((w, h, scale)) = to_dispatch {
                Self::dispatch_static(&shared, w, h, scale);
            }
        }
    }

    #[must_use]
    pub fn enabled(&self) -> bool {
        self.shared
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enabled
    }

    #[must_use]
    pub fn debounce_ms(&self) -> f64 {
        self.shared
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .debounce_ms
    }

    pub fn set_send_orientation_fn(&self, func: Option<SendOrientationFn>) {
        let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.send_orientation_fn = func;
    }

    pub fn sync_orientation(&self, orientation: &str) {
        let Some(norm) = normalize_orientation(orientation) else {
            return;
        };
        let tracked = match norm {
            "portrait" | "portraitUpsideDown" => "portrait",
            "landscapeLeft" | "landscapeRight" => "landscapeLeft",
            _ => return,
        };
        let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.last_auto_orientation = Some(tracked.to_string());
    }

    pub fn schedule(&self, width: u32, height: u32, scale: f64) -> bool {
        if width < 1 || height < 1 || !scale.is_finite() || scale <= 0.0 {
            return false;
        }
        let dispatch_now = {
            let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            g.events_received += 1;
            g.last_resize = Some((width, height, scale));
            if g.closed || !g.enabled {
                return false;
            }
            if g.debounce.is_zero() {
                g.pending = None;
                g.deadline = None;
                true
            } else {
                g.pending = Some((width, height, scale));
                g.deadline = Some(Instant::now() + g.debounce);
                self.shared.1.notify_all();
                false
            }
        };

        if dispatch_now {
            Self::dispatch_static(&self.shared, width, height, scale);
        }
        true
    }

    pub fn flush(&self) -> bool {
        let pending = {
            let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            g.deadline = None;
            g.pending.take()
        };
        if let Some((w, h, s)) = pending {
            Self::dispatch_static(&self.shared, w, h, s);
            return true;
        }
        false
    }

    pub fn close(&self, flush_pending: bool) {
        let pending = {
            let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            g.closed = true;
            g.deadline = None;
            let p = if flush_pending {
                g.pending.take()
            } else {
                g.pending = None;
                None
            };
            self.shared.1.notify_all();
            p
        };
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
        if let Some((w, h, s)) = pending {
            Self::dispatch_static(&self.shared, w, h, s);
        }
    }

    fn dispatch_static(shared: &Arc<(Mutex<ResizeInner>, Condvar)>, w: u32, h: u32, scale: f64) {
        let (simfb_sock, scene_sock, scene_id, auto_orient) = {
            let g = shared.0.lock().unwrap_or_else(|e| e.into_inner());
            (
                g.simfb_ctrl_sock.clone(),
                g.scene_ctrl_sock.clone(),
                g.scene_id.clone(),
                g.auto_orientation,
            )
        };

        let mut simfb_ok = false;
        let mut scene_ok = false;
        let mut orient_ok = false;

        if let Some(ref sock) = simfb_sock {
            let (ok, _) = send_unix_ndjson(
                sock,
                &json!({
                    "cmd": "display-resize",
                    "width": w,
                    "height": h,
                    "scale": scale,
                }),
                Duration::from_millis(1500),
                false,
            );
            simfb_ok = ok;
        }

        if let (Some(sock), Some(sid)) = (scene_sock.as_ref(), scene_id.as_ref()) {
            let (ok, _) = send_unix_ndjson(
                sock,
                &json!({
                    "cmd": "resize",
                    "scene_id": sid,
                    "w": w,
                    "h": h,
                }),
                Duration::from_millis(1500),
                true,
            );
            scene_ok = ok;
        }

        if auto_orient && w != h {
            let target = if w > h { "landscapeLeft" } else { "portrait" };
            let send_fn = {
                let mut g = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                if g.last_auto_orientation.as_deref() != Some(target) {
                    g.last_auto_orientation = Some(target.to_string());
                    g.send_orientation_fn.clone()
                } else {
                    None
                }
            };
            if let Some(func) = send_fn {
                orient_ok = func(target);
            }
        }

        let mut g = shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.events_dispatched += 1;
        if simfb_ok {
            g.simfb_dispatches += 1;
        }
        if scene_ok {
            g.scene_dispatches += 1;
        }
        if orient_ok {
            g.orientation_dispatches += 1;
        }
    }

    #[must_use]
    pub fn stats_map(&self) -> serde_json::Map<String, Value> {
        let g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut m = serde_json::Map::new();
        m.insert("dynamic_resize".to_string(), Value::Bool(g.enabled));
        m.insert(
            "auto_orientation".to_string(),
            Value::Bool(g.auto_orientation),
        );
        m.insert("resize_debounce_ms".to_string(), json!(g.debounce_ms));
        m.insert(
            "simfb_ctrl_sock".to_string(),
            g.simfb_ctrl_sock
                .as_ref()
                .map_or(Value::Null, |s| Value::String(s.clone())),
        );
        m.insert(
            "scene_ctrl_sock".to_string(),
            g.scene_ctrl_sock
                .as_ref()
                .map_or(Value::Null, |s| Value::String(s.clone())),
        );
        m.insert(
            "resize_events_received".to_string(),
            json!(g.events_received),
        );
        m.insert(
            "resize_events_dispatched".to_string(),
            json!(g.events_dispatched),
        );
        m.insert(
            "simfb_resize_dispatches".to_string(),
            json!(g.simfb_dispatches),
        );
        m.insert(
            "scene_resize_dispatches".to_string(),
            json!(g.scene_dispatches),
        );
        m.insert(
            "auto_orientation_dispatches".to_string(),
            json!(g.orientation_dispatches),
        );
        m.insert(
            "last_resize".to_string(),
            match g.last_resize {
                Some((w, h, s)) => json!({ "width": w, "height": h, "scale": s }),
                None => Value::Null,
            },
        );
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    #[test]
    fn parse_resize_event_validation() {
        assert_eq!(
            parse_resize_event(&json!({"width": 1100, "height": 800, "scale": 2.0})),
            Some((1100, 800, 2.0))
        );
        assert_eq!(
            parse_resize_event(&json!({"w": 800, "h": 600})),
            Some((800, 600, 1.0))
        );
        assert_eq!(parse_resize_event(&json!({"width": -10, "height": 0})), None);
        assert_eq!(
            parse_resize_event(&json!({"width": true, "height": 600})),
            None
        );
        assert_eq!(
            parse_resize_event(&json!({"width": 800, "height": 600, "scale": -1})),
            None
        );
    }

    #[test]
    fn debounced_resize_coalesces_burst_and_emits_auto_orientation() {
        let dir = std::env::temp_dir().join(format!("onix-resize-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let sock_path = dir.join("simfb-ctrl.sock");
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).expect("bind");
        let received = Arc::new(Mutex::new(Vec::<Value>::new()));
        let recv_bg = Arc::clone(&received);

        let srv = thread::spawn(move || {
            for conn in listener.incoming().take(2) {
                let Ok(stream) = conn else {
                    break;
                };
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) > 0
                    && let Ok(v) = serde_json::from_str::<Value>(line.trim())
                {
                    recv_bg.lock().unwrap().push(v);
                }
            }
        });

        let orientations = Arc::new(Mutex::new(Vec::<String>::new()));
        let orient_bg = Arc::clone(&orientations);
        let handler = DebouncedResizeHandler::new(ResizeConfig {
            enabled: true,
            debounce_ms: 40.0,
            simfb_ctrl_sock: Some(sock_path.to_string_lossy().into_owned()),
            scene_ctrl_sock: None,
            scene_id: None,
            auto_orientation: true,
        });
        handler.set_send_orientation_fn(Some(Arc::new(move |o: &str| {
            orient_bg.lock().unwrap().push(o.to_string());
            true
        })));

        for (w, h) in [(900, 700), (1000, 750), (1100, 800)] {
            handler.schedule(w, h, 2.0);
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(120));

        handler.schedule(600, 1000, 2.0);
        thread::sleep(Duration::from_millis(120));
        handler.close(true);
        let _ = srv.join();

        let cmds = received.lock().unwrap().clone();
        assert_eq!(cmds.len(), 2);
        assert_eq!(
            cmds[0],
            json!({"cmd": "display-resize", "width": 1100, "height": 800, "scale": 2.0})
        );
        assert_eq!(
            cmds[1],
            json!({"cmd": "display-resize", "width": 600, "height": 1000, "scale": 2.0})
        );
        let orients = orientations.lock().unwrap().clone();
        assert_eq!(orients, vec!["landscapeLeft", "portrait"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
