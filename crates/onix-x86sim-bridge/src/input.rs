// SPDX-License-Identifier: Apache-2.0

//! `SimHidSink`: translates `onix-ios-window-v1` NDJSON input events into
//! `x86Sim` `simhid.sock` line commands (touch, pointer/trackpad, smooth scroll,
//! two-finger `touch2` pinch, hardware keyboard, Ctrl->Cmd, orientation,
//! gamepad, power actions, visibility throttling, file drop/screenshot/palette hooks).

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use onix_darwin_core::proto::{clamp_range, clamp01};
use onix_darwin_core::simhid::kvk_to_hid_usage;
use serde_json::Value;

use crate::hooks::{
    reap_finished_children, spawn_drop_cmd, spawn_palette_cmd, spawn_screenshot_cmd,
};
use crate::resize::{DebouncedResizeHandler, parse_resize_event};
use crate::sfbr::{
    CropRect, bgra_to_png, inverse_rotate_delta, inverse_rotate_point, is_valid_rotation,
};

pub const EDGE_MARGIN: f64 = 0.04;
pub const HID_LEFT_CONTROL: i32 = 224;
pub const HID_LEFT_SHIFT: i32 = 225;
pub const DEFAULT_SCROLL_STEPS: usize = 4;
pub const DEFAULT_SCROLL_STEP_DELAY_MS: f64 = 4.0;
pub const GAMEPAD_STATE_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeInputMode {
    Touch,
    Pointer,
}

impl BridgeInputMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Touch => "touch",
            Self::Pointer => "pointer",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "touch" => Some(Self::Touch),
            "pointer" => Some(Self::Pointer),
            _ => None,
        }
    }
}

#[must_use]
pub fn resolve_hwkb_flag(hwkb_opt: Option<bool>, input_mode: BridgeInputMode) -> bool {
    hwkb_opt.unwrap_or(input_mode == BridgeInputMode::Pointer)
}

#[must_use]
pub fn normalize_orientation(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "portrait" | "1" => Some("portrait"),
        "portraitupsidedown" | "portrait-upside-down" | "portrait_upside_down" | "2" => {
            Some("portraitUpsideDown")
        }
        "landscape" | "landscapeleft" | "landscape-left" | "landscape_left" | "3" => {
            Some("landscapeLeft")
        }
        "landscaperight" | "landscape-right" | "landscape_right" | "4" => Some("landscapeRight"),
        "faceup" | "face-up" | "face_up" | "5" => Some("faceUp"),
        "facedown" | "face-down" | "face_down" | "6" => Some("faceDown"),
        _ => None,
    }
}

#[must_use]
pub fn simhid_action_commands(action: &str) -> Option<&'static [&'static str]> {
    match action {
        "biometric_match" => Some(&["biometric match face"]),
        "biometric_nomatch" => Some(&["biometric nomatch face"]),
        "appswitcher" => Some(&["appswitcher"]),
        "home" => Some(&["button home down", "button home up"]),
        "lock" => Some(&["button lock down", "button lock up"]),
        "shake" => Some(&["shake"]),
        _ => None,
    }
}

#[must_use]
pub const fn valid_simhid_action_names() -> &'static [&'static str] {
    &[
        "biometric_match",
        "biometric_nomatch",
        "appswitcher",
        "home",
        "lock",
        "shake",
    ]
}

#[must_use]
pub fn edge_name(x: f64, y: f64) -> &'static str {
    if y >= 1.0 - EDGE_MARGIN {
        "bottom"
    } else if y <= EDGE_MARGIN {
        "top"
    } else if x <= EDGE_MARGIN {
        "left"
    } else if x >= 1.0 - EDGE_MARGIN {
        "right"
    } else {
        "none"
    }
}

/// US-layout ASCII -> `(usb_hid_usage, shift_needed)`.
#[must_use]
pub const fn ascii_to_hid(ch: char) -> Option<(i32, bool)> {
    match ch {
        '\n' | '\r' => Some((0x28, false)),
        '\x08' => Some((0x2A, false)),
        '\t' => Some((0x2B, false)),
        ' ' => Some((0x2C, false)),
        '-' => Some((0x2D, false)),
        '_' => Some((0x2D, true)),
        '=' => Some((0x2E, false)),
        '+' => Some((0x2E, true)),
        '[' => Some((0x2F, false)),
        '{' => Some((0x2F, true)),
        ']' => Some((0x30, false)),
        '}' => Some((0x30, true)),
        '\\' => Some((0x31, false)),
        '|' => Some((0x31, true)),
        ';' => Some((0x33, false)),
        ':' => Some((0x33, true)),
        '\'' => Some((0x34, false)),
        '"' => Some((0x34, true)),
        '`' => Some((0x35, false)),
        '~' => Some((0x35, true)),
        ',' => Some((0x36, false)),
        '<' => Some((0x36, true)),
        '.' => Some((0x37, false)),
        '>' => Some((0x37, true)),
        '/' => Some((0x38, false)),
        '?' => Some((0x38, true)),
        '!' => Some((0x1E, true)),
        '@' => Some((0x1F, true)),
        '#' => Some((0x20, true)),
        '$' => Some((0x21, true)),
        '%' => Some((0x22, true)),
        '^' => Some((0x23, true)),
        '&' => Some((0x24, true)),
        '*' => Some((0x25, true)),
        '(' => Some((0x26, true)),
        ')' => Some((0x27, true)),
        '0' => Some((0x27, false)),
        '1'..='9' => Some((0x1E + (ch as i32 - '1' as i32), false)),
        'a'..='z' => Some((0x04 + (ch as i32 - 'a' as i32), false)),
        'A'..='Z' => Some((0x04 + (ch as i32 - 'A' as i32), true)),
        _ => None,
    }
}

fn parse_finite_float_clamped(val: Option<&Value>, lo: f64, hi: f64) -> Option<f64> {
    let v = val?;
    if v.is_boolean() {
        return None;
    }
    let f = v.as_f64()?;
    if !f.is_finite() {
        return None;
    }
    Some(clamp_range(f, lo, hi))
}

/// Translate a validated `{"type": "gamepad", ...}` event into an exact `simhid.sock` line.
#[must_use]
pub fn format_gamepad_command(ev: &Value) -> Option<String> {
    let obj = ev.as_object()?;

    if let Some(btn_raw) = obj.get("button").and_then(Value::as_str) {
        let btn = btn_raw.trim().to_ascii_lowercase();
        let valid_btn = matches!(
            btn.as_str(),
            "a" | "b"
                | "x"
                | "y"
                | "up"
                | "down"
                | "left"
                | "right"
                | "l1"
                | "r1"
                | "l2"
                | "r2"
        );
        if !valid_btn {
            return None;
        }
        let state = match obj.get("state") {
            Some(Value::Bool(b)) => {
                if *b {
                    "down"
                } else {
                    "up"
                }
            }
            Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
                "down" => "down",
                "up" => "up",
                _ => return None,
            },
            _ => return None,
        };
        return Some(format!("gamepad {btn} {state}"));
    }

    if let Some(stick_raw) = obj.get("stick").and_then(Value::as_str) {
        let side = match stick_raw.trim().to_ascii_lowercase().as_str() {
            "left" => "left",
            "right" => "right",
            _ => return None,
        };
        let sx = parse_finite_float_clamped(obj.get("x"), -1.0, 1.0)?;
        let sy = parse_finite_float_clamped(obj.get("y"), -1.0, 1.0)?;
        return Some(format!("gamepad stick {side} {sx:.4} {sy:.4}"));
    }

    if let Some(arr) = obj.get("state").and_then(Value::as_array)
        && arr.len() == GAMEPAD_STATE_LEN
    {
        let mut parts = Vec::with_capacity(GAMEPAD_STATE_LEN);
        for item in arr {
            let fv = parse_finite_float_clamped(Some(item), -1.0, 1.0)?;
            parts.push(format!("{fv:.4}"));
        }
        return Some(format!("gamepad state {}", parts.join(" ")));
    }

    None
}

pub type LatestFrameFn = Arc<dyn Fn() -> Option<(u32, u32, Vec<u8>)> + Send + Sync>;
pub type VisibilityFn = Arc<dyn Fn(bool) + Send + Sync>;
pub type OrientationFn = Arc<dyn Fn(&str) + Send + Sync>;

pub struct SimHidSinkConfig {
    pub hid_sock_path: Option<String>,
    pub input_log_path: Option<String>,
    pub key_delay_ms: f64,
    pub ctrl_as_cmd: bool,
    pub scroll_steps: usize,
    pub scroll_step_delay_ms: f64,
    pub on_drop_cmd: Option<String>,
    pub on_screenshot_cmd: Option<String>,
    pub on_palette_cmd: Option<String>,
    pub get_latest_frame: Option<LatestFrameFn>,
    pub on_visibility: Option<VisibilityFn>,
    pub input_mode: BridgeInputMode,
    pub hwkb: Option<bool>,
    pub initial_orientation: String,
    pub on_orientation: Option<OrientationFn>,
    pub resize_handler: Option<Arc<DebouncedResizeHandler>>,
}

#[derive(Debug, Clone, Copy)]
struct CropTransform {
    src_w: u32,
    src_h: u32,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SinkCounters {
    pub events_received: u64,
    pub commands_sent: u64,
    pub drop_events_handled: u64,
    pub action_events_handled: u64,
    pub screenshot_events_handled: u64,
    pub palette_events_handled: u64,
    pub gamepad_events_handled: u64,
    pub resize_events_handled: u64,
}

struct SinkInner {
    sock: Option<UnixStream>,
    pointer_active_on_sock: bool,
    log_fp: Option<File>,
    transform: Option<CropTransform>,
    rotate: i32,
    orientation: String,
    is_visible: bool,
    drop_procs: Vec<Child>,
    hook_procs: Vec<Child>,
    counters: SinkCounters,
}

pub struct SimHidSink {
    pub hid_sock_path: Option<String>,
    key_delay: Duration,
    pub ctrl_as_cmd: bool,
    pub scroll_steps: usize,
    scroll_step_delay: Duration,
    on_drop_cmd: Option<String>,
    on_screenshot_cmd: Option<String>,
    on_palette_cmd: Option<String>,
    get_latest_frame: Option<LatestFrameFn>,
    on_visibility: Option<VisibilityFn>,
    on_orientation: Option<OrientationFn>,
    resize_handler: Option<Arc<DebouncedResizeHandler>>,
    pub input_mode: BridgeInputMode,
    pub hwkb: bool,
    inner: Mutex<SinkInner>,
}

impl SimHidSink {
    pub fn new(cfg: SimHidSinkConfig) -> Arc<Self> {
        let hwkb = resolve_hwkb_flag(cfg.hwkb, cfg.input_mode);
        let init_orient = normalize_orientation(&cfg.initial_orientation)
            .unwrap_or("portrait")
            .to_string();

        let log_fp = cfg
            .input_log_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .and_then(|path| {
                if let Some(parent) = Path::new(path).parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = fs::create_dir_all(parent);
                }
                OpenOptions::new().create(true).append(true).open(path).ok()
            });

        let resize_handler = cfg.resize_handler.clone();
        let sink = Arc::new(Self {
            hid_sock_path: cfg.hid_sock_path.filter(|s| !s.is_empty()),
            key_delay: Duration::from_secs_f64((cfg.key_delay_ms.max(0.0)) / 1000.0),
            ctrl_as_cmd: cfg.ctrl_as_cmd,
            scroll_steps: cfg.scroll_steps.max(1),
            scroll_step_delay: Duration::from_secs_f64(
                (cfg.scroll_step_delay_ms.max(0.0)) / 1000.0,
            ),
            on_drop_cmd: cfg.on_drop_cmd.filter(|s| !s.is_empty()),
            on_screenshot_cmd: cfg.on_screenshot_cmd.filter(|s| !s.is_empty()),
            on_palette_cmd: cfg.on_palette_cmd.filter(|s| !s.is_empty()),
            get_latest_frame: cfg.get_latest_frame,
            on_visibility: cfg.on_visibility,
            on_orientation: cfg.on_orientation,
            resize_handler: cfg.resize_handler,
            input_mode: cfg.input_mode,
            hwkb,
            inner: Mutex::new(SinkInner {
                sock: None,
                pointer_active_on_sock: false,
                log_fp,
                transform: None,
                rotate: 0,
                orientation: init_orient,
                is_visible: true,
                drop_procs: Vec::new(),
                hook_procs: Vec::new(),
                counters: SinkCounters::default(),
            }),
        });

        if let Some(ref rh) = resize_handler {
            let weak = Arc::downgrade(&sink);
            rh.set_send_orientation_fn(Some(Arc::new(move |orient: &str| {
                weak.upgrade()
                    .is_some_and(|s| s.send_orientation(orient))
            })));
        }

        sink
    }

    pub fn set_crop_transform(
        &self,
        src_w: u32,
        src_h: u32,
        rect: CropRect,
        rotate: Option<i32>,
    ) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.transform = Some(CropTransform {
            src_w: src_w.max(1),
            src_h: src_h.max(1),
            crop_x: rect.x,
            crop_y: rect.y,
            crop_w: rect.w.max(1),
            crop_h: rect.h.max(1),
        });
        if let Some(rot) = rotate
            && is_valid_rotation(rot)
        {
            g.rotate = rot;
        }
    }

    pub fn set_rotation(&self, rotate: i32) {
        if !is_valid_rotation(rotate) {
            return;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.rotate = rotate;
    }

    #[must_use]
    pub fn get_rotation(&self) -> i32 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rotate
    }

    #[must_use]
    pub fn counters(&self) -> SinkCounters {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .counters
    }

    #[must_use]
    pub fn remap_point(&self, x: f64, y: f64) -> (f64, f64) {
        let nx = clamp01(x);
        let ny = clamp01(y);
        let (tr, rot) = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (g.transform, g.rotate)
        };
        let (cx_n, cy_n) = inverse_rotate_point(nx, ny, rot);
        let Some(t) = tr else {
            return (cx_n, cy_n);
        };
        if t.crop_x == 0 && t.crop_y == 0 && t.crop_w == t.src_w && t.crop_h == t.src_h {
            return (cx_n, cy_n);
        }
        let full_x = clamp01(((t.crop_x as f64) + cx_n * (t.crop_w as f64)) / (t.src_w as f64));
        let full_y = clamp01(((t.crop_y as f64) + cy_n * (t.crop_h as f64)) / (t.src_h as f64));
        (full_x, full_y)
    }

    pub fn close(&self) {
        if let Some(ref rh) = self.resize_handler {
            rh.close(true);
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.sock = None;
        g.log_fp = None;
        reap_finished_children(&mut g.drop_procs);
        reap_finished_children(&mut g.hook_procs);
    }

    fn init_lines(&self) -> Vec<&'static str> {
        let mut lines = Vec::new();
        if self.hwkb {
            lines.push("hwkb connect");
        }
        if self.input_mode == BridgeInputMode::Pointer {
            lines.push("trackpad on");
        }
        lines
    }

    fn connect_locked(&self, inner: &mut SinkInner) -> Option<UnixStream> {
        let sock_path = self.hid_sock_path.as_deref()?;
        let real_path = fs::canonicalize(Path::new(sock_path))
            .unwrap_or_else(|_| Path::new(sock_path).to_path_buf());
        let init_lines = self.init_lines();
        for attempt in 0..3 {
            if let Ok(mut stream) = UnixStream::connect(&real_path) {
                let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
                let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                let mut ok = true;
                for line in &init_lines {
                    let mut buf = Vec::with_capacity(line.len() + 1);
                    buf.extend_from_slice(line.as_bytes());
                    buf.push(b'\n');
                    if stream.write_all(&buf).is_err() {
                        ok = false;
                        break;
                    }
                    inner.counters.commands_sent += 1;
                }
                if ok {
                    inner.pointer_active_on_sock = false;
                    return Some(stream);
                }
            }
            if attempt < 2 {
                thread::sleep(Duration::from_millis(50));
            }
        }
        None
    }

    pub fn connect_init(&self) -> u64 {
        if self.hid_sock_path.is_none() || self.init_lines().is_empty() {
            return 0;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let before = g.counters.commands_sent;
        if g.sock.is_none() {
            g.sock = self.connect_locked(&mut g);
        }
        g.counters.commands_sent.saturating_sub(before)
    }

    pub fn send_line(&self, line: &str) -> bool {
        if self.hid_sock_path.is_none() {
            return false;
        }
        let mut data = Vec::with_capacity(line.len() + 1);
        data.extend_from_slice(line.as_bytes());
        data.push(b'\n');

        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for attempt in 0..2 {
            if g.sock.is_none() {
                g.sock = self.connect_locked(&mut g);
            }
            let Some(ref mut stream) = g.sock else {
                return false;
            };
            if stream.write_all(&data).is_ok() {
                g.counters.commands_sent += 1;
                if line.starts_with("pointer ") {
                    g.pointer_active_on_sock = true;
                }
                return true;
            }
            g.sock = None;
            g.pointer_active_on_sock = false;
            if attempt == 1 {
                return false;
            }
        }
        false
    }

    pub fn send_orientation(&self, raw_orientation: &str) -> bool {
        let Some(target) = normalize_orientation(raw_orientation) else {
            return false;
        };
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.orientation = target.to_string();
        }
        let ok = self.send_line(&format!("orientation {target}"));
        if let Some(ref cb) = self.on_orientation {
            cb(target);
        }
        ok
    }

    /// Process one NDJSON event. Returns `(keep_running, commands_sent)`.
    pub fn handle_event_ex(&self, ev: &Value) -> (bool, usize) {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.counters.events_received += 1;
            if let Some(ref mut fp) = g.log_fp
                && let Ok(raw) = serde_json::to_string(ev)
            {
                let _ = writeln!(fp, "{raw}");
                let _ = fp.flush();
            }
        }

        let etype = ev.get("type").and_then(Value::as_str).unwrap_or("");
        let mut sent = 0usize;

        match etype {
            "quit" => return (false, 0),
            "mouse_move" | "pointer_move" => {
                let (x, y) = self.remap_point(
                    json_f64(ev, "x", 0.0),
                    json_f64(ev, "y", 0.0),
                );
                if self.input_mode == BridgeInputMode::Pointer {
                    if self.send_line(&format!("pointer at {x:.5} {y:.5}")) {
                        sent += 1;
                    }
                } else {
                    let buttons = ev.get("buttons").and_then(Value::as_i64);
                    if (etype == "mouse_move" || buttons.is_some_and(|b| b != 0))
                        && self.send_line(&format!("touch move {x:.5} {y:.5}"))
                    {
                        sent += 1;
                    }
                }
            }
            "mouse_down" => {
                sent += self.handle_mouse_button(ev, true);
            }
            "mouse_up" => {
                sent += self.handle_mouse_button(ev, false);
            }
            "scroll" => {
                sent += self.handle_scroll(ev);
            }
            "pinch" => {
                sent += self.handle_pinch(ev);
            }
            "key_down" | "key_up" => {
                let phase = if etype == "key_down" { "down" } else { "up" };
                let kvk = json_i64(ev, "keycode", -1) as i32;
                if let Some(usage) = kvk_to_hid_usage(kvk, self.ctrl_as_cmd)
                    && self.send_line(&format!("key {phase} {usage}"))
                {
                    sent += 1;
                }
            }
            "text" => {
                let text = ev.get("text").and_then(Value::as_str).unwrap_or("");
                for ch in text.chars() {
                    let Some((usage, shift)) = ascii_to_hid(ch) else {
                        continue;
                    };
                    if shift && self.send_line(&format!("key down {HID_LEFT_SHIFT}")) {
                        sent += 1;
                    }
                    if self.send_line(&format!("key down {usage}")) {
                        sent += 1;
                    }
                    if !self.key_delay.is_zero() {
                        thread::sleep(self.key_delay);
                    }
                    if self.send_line(&format!("key up {usage}")) {
                        sent += 1;
                    }
                    if shift && self.send_line(&format!("key up {HID_LEFT_SHIFT}")) {
                        sent += 1;
                    }
                    if !self.key_delay.is_zero() {
                        thread::sleep(self.key_delay);
                    }
                }
            }
            "visibility" => {
                let vis = ev.get("visible").and_then(Value::as_bool).unwrap_or(true);
                {
                    let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.is_visible = vis;
                }
                if let Some(ref cb) = self.on_visibility {
                    cb(vis);
                }
            }
            "drop_file" => {
                let dropped_path = ev.get("path").and_then(Value::as_str).unwrap_or("");
                if !dropped_path.is_empty()
                    && self.on_drop_cmd.is_some()
                    && let Some(proc) = spawn_drop_cmd(self.on_drop_cmd.as_deref(), dropped_path)
                {
                    let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    reap_finished_children(&mut g.drop_procs);
                    g.drop_procs.push(proc);
                    g.counters.drop_events_handled += 1;
                }
            }
            "orientation" => {
                sent += self.handle_orientation(ev);
            }
            "gamepad" => {
                if let Some(cmd) = format_gamepad_command(ev) {
                    if self.send_line(&cmd) {
                        sent += 1;
                    }
                    let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.counters.gamepad_events_handled += 1;
                }
            }
            "action" => {
                sent += self.handle_action(ev);
            }
            "resize" => {
                if let Some((rw, rh, rscale)) = parse_resize_event(ev) {
                    {
                        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        g.counters.resize_events_handled += 1;
                    }
                    if let Some(ref rh_handler) = self.resize_handler {
                        rh_handler.schedule(rw, rh, rscale);
                    }
                }
            }
            _ => {}
        }

        (true, sent)
    }

    pub fn handle_event(&self, ev: &Value) -> bool {
        self.handle_event_ex(ev).0
    }

    fn handle_mouse_button(&self, ev: &Value, down: bool) -> usize {
        let btn = json_i64(ev, "button", 1);
        let (x, y) = self.remap_point(json_f64(ev, "x", 0.5), json_f64(ev, "y", 0.5));
        let mut sent = 0usize;
        if self.input_mode == BridgeInputMode::Pointer {
            match btn {
                1 => {
                    if self.send_line(&format!("pointer at {x:.5} {y:.5}")) {
                        sent += 1;
                    }
                    let cmd = if down {
                        "pointer button down"
                    } else {
                        "pointer button up"
                    };
                    if self.send_line(cmd) {
                        sent += 1;
                    }
                }
                2 => {
                    let cmd = if down {
                        "button home down"
                    } else {
                        "button home up"
                    };
                    if self.send_line(cmd) {
                        sent += 1;
                    }
                }
                3 => {
                    if down {
                        if self.send_line(&format!("key down {HID_LEFT_CONTROL}")) {
                            sent += 1;
                        }
                        if self.send_line(&format!("pointer at {x:.5} {y:.5}")) {
                            sent += 1;
                        }
                        if self.send_line("pointer button down") {
                            sent += 1;
                        }
                    } else {
                        if self.send_line(&format!("pointer at {x:.5} {y:.5}")) {
                            sent += 1;
                        }
                        if self.send_line("pointer button up") {
                            sent += 1;
                        }
                        if self.send_line(&format!("key up {HID_LEFT_CONTROL}")) {
                            sent += 1;
                        }
                    }
                }
                _ => {}
            }
        } else {
            match btn {
                1 => {
                    let cmd = if down {
                        format!("touch down {x:.5} {y:.5} {}", edge_name(x, y))
                    } else {
                        format!("touch up {x:.5} {y:.5}")
                    };
                    if self.send_line(&cmd) {
                        sent += 1;
                    }
                }
                2 => {
                    let cmd = if down {
                        "button home down"
                    } else {
                        "button home up"
                    };
                    if self.send_line(cmd) {
                        sent += 1;
                    }
                }
                3 => {
                    let cmd = if down {
                        "button lock down"
                    } else {
                        "button lock up"
                    };
                    if self.send_line(cmd) {
                        sent += 1;
                    }
                }
                _ => {}
            }
        }
        sent
    }

    fn handle_scroll(&self, ev: &Value) -> usize {
        let wx = clamp01(json_f64(ev, "x", 0.5));
        let wy = clamp01(json_f64(ev, "y", 0.5));
        let dx = json_f64(ev, "dx", 0.0);
        let dy = json_f64(ev, "dy", 0.0);
        let mut sent = 0usize;

        if self.input_mode == BridgeInputMode::Pointer {
            let (nx, ny) = self.remap_point(wx, wy);
            let ptr_ready = self
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pointer_active_on_sock;
            if !ptr_ready && self.send_line(&format!("pointer at {nx:.5} {ny:.5}")) {
                sent += 1;
            }
            let rot = self.get_rotation();
            let (rdx, rdy) = inverse_rotate_delta(-dx, -dy, rot);
            if rdx != 0.0 || rdy != 0.0 {
                let unit = ev.get("unit").and_then(Value::as_str);
                let raw_pw = json_f64(ev, "pw", 0.0);
                let raw_ph = json_f64(ev, "ph", 0.0);
                let (pw, ph) = if matches!(rot, 90 | 270) {
                    (raw_ph, raw_pw)
                } else {
                    (raw_pw, raw_ph)
                };
                let cmd = if unit == Some("px") && pw > 0.0 && ph > 0.0 {
                    format!("wheel px {rdx:.4} {rdy:.4} {nx:.5} {ny:.5} {pw:.1} {ph:.1}")
                } else {
                    format!("wheel notch {rdx:.4} {rdy:.4} {nx:.5} {ny:.5}")
                };
                if self.send_line(&cmd) {
                    sent += 1;
                }
            }
            if ev.get("end").and_then(Value::as_bool).unwrap_or(false)
                && self.send_line("wheel end")
            {
                sent += 1;
            }
        } else {
            const STEP: f64 = 0.08;
            let dwx = clamp_range(dx * STEP, -0.4, 0.4);
            let dwy = clamp_range(dy * STEP, -0.4, 0.4);
            let wx2 = clamp01(wx + dwx);
            let wy2 = clamp01(wy + dwy);
            let (x1, y1) = self.remap_point(wx, wy);
            let (x2, y2) = self.remap_point(wx2, wy2);
            let steps = self.scroll_steps;
            if self.send_line(&format!("touch down {x1:.5} {y1:.5} none")) {
                sent += 1;
            }
            for i in 1..=steps {
                if steps > 1 && !self.scroll_step_delay.is_zero() {
                    thread::sleep(self.scroll_step_delay);
                }
                let t = (i as f64) / (steps as f64);
                let xi = clamp01(x1 + (x2 - x1) * t);
                let yi = clamp01(y1 + (y2 - y1) * t);
                if self.send_line(&format!("touch move {xi:.5} {yi:.5}")) {
                    sent += 1;
                }
            }
            if self.send_line(&format!("touch up {x2:.5} {y2:.5}")) {
                sent += 1;
            }
        }
        sent
    }

    fn handle_pinch(&self, ev: &Value) -> usize {
        let wx = clamp01(json_f64(ev, "x", 0.5));
        let wy = clamp01(json_f64(ev, "y", 0.5));
        let mut raw_scale = json_f64(ev, "scale", 1.0);
        if !raw_scale.is_finite() || raw_scale <= 0.0 {
            raw_scale = 1.0;
        }
        let scale = clamp_range(raw_scale, 0.25, 4.0);
        if (scale - 1.0).abs() < 1e-3 {
            return 0;
        }
        let r0 = 0.08;
        let r1 = clamp_range(r0 * scale, 0.02, 0.35);
        let (ax0, ay0) = self.remap_point(wx - r0, wy - r0);
        let (bx0, by0) = self.remap_point(wx + r0, wy + r0);
        let (ax1, ay1) = self.remap_point(wx - r1, wy - r1);
        let (bx1, by1) = self.remap_point(wx + r1, wy + r1);
        let steps = self.scroll_steps;
        let mut sent = 0usize;
        if self.send_line(&format!("touch2 down {ax0:.5} {ay0:.5} {bx0:.5} {by0:.5}")) {
            sent += 1;
        }
        for i in 1..=steps {
            if steps > 1 && !self.scroll_step_delay.is_zero() {
                thread::sleep(self.scroll_step_delay);
            }
            let t = (i as f64) / (steps as f64);
            let axi = clamp01(ax0 + (ax1 - ax0) * t);
            let ayi = clamp01(ay0 + (ay1 - ay0) * t);
            let bxi = clamp01(bx0 + (bx1 - bx0) * t);
            let byi = clamp01(by0 + (by1 - by0) * t);
            if self.send_line(&format!("touch2 move {axi:.5} {ayi:.5} {bxi:.5} {byi:.5}")) {
                sent += 1;
            }
        }
        if self.send_line(&format!("touch2 up {ax1:.5} {ay1:.5} {bx1:.5} {by1:.5}")) {
            sent += 1;
        }
        sent
    }

    fn handle_orientation(&self, ev: &Value) -> usize {
        let mut sent = 0usize;
        if ev.get("toggle").and_then(Value::as_bool).unwrap_or(false) {
            let target = {
                let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let next = if matches!(g.orientation.as_str(), "portrait" | "portraitUpsideDown") {
                    "landscapeLeft"
                } else {
                    "portrait"
                };
                g.orientation = next.to_string();
                next
            };
            if let Some(ref rh) = self.resize_handler {
                rh.sync_orientation(target);
            }
            if self.send_line(&format!("orientation {target}")) {
                sent += 1;
            }
            if let Some(ref cb) = self.on_orientation {
                cb(target);
            }
        } else if let Some(raw_o) = ev.get("orientation").and_then(Value::as_str) {
            if let Some(target) = normalize_orientation(raw_o) {
                {
                    let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.orientation = target.to_string();
                }
                if let Some(ref rh) = self.resize_handler {
                    rh.sync_orientation(target);
                }
                if self.send_line(&format!("orientation {target}")) {
                    sent += 1;
                }
                if let Some(ref cb) = self.on_orientation {
                    cb(target);
                }
            }
        } else if let Some(dir) = ev.get("rotate").and_then(Value::as_str)
            && matches!(dir, "left" | "right")
            && self.send_line(&format!("rotate {dir}"))
        {
            sent += 1;
        }
        sent
    }

    fn handle_action(&self, ev: &Value) -> usize {
        let action = ev
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mut sent = 0usize;

        if let Some(cmds) = simhid_action_commands(&action) {
            for line in cmds {
                if self.send_line(line) {
                    sent += 1;
                }
            }
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.counters.action_events_handled += 1;
        } else if action == "screenshot" {
            let explicit_path = ev
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let mut target_path = explicit_path;
            if target_path.is_empty()
                && self.on_screenshot_cmd.is_some()
                && let Some(ref get_frame) = self.get_latest_frame
                && let Some((fw, fh, fbgra)) = get_frame()
            {
                match bgra_to_png(fw, fh, &fbgra) {
                    Ok(png_bytes) => {
                        let ts = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_nanos())
                            .unwrap_or(0);
                        let tmp_path = std::env::temp_dir().join(format!(
                            "onix-ios-screenshot-{}-{ts}.png",
                            std::process::id()
                        ));
                        match fs::write(&tmp_path, &png_bytes) {
                            Ok(()) => target_path = tmp_path.to_string_lossy().into_owned(),
                            Err(exc) => {
                                eprintln!(
                                    "[x86sim-bridge] screenshot PNG write failed: {exc}"
                                );
                            }
                        }
                    }
                    Err(exc) => {
                        eprintln!("[x86sim-bridge] screenshot PNG encode failed: {exc}");
                    }
                }
            }
            if !target_path.is_empty()
                && self.on_screenshot_cmd.is_some()
                && let Some(proc) =
                    spawn_screenshot_cmd(self.on_screenshot_cmd.as_deref(), &target_path)
            {
                let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                reap_finished_children(&mut g.hook_procs);
                g.hook_procs.push(proc);
                g.counters.screenshot_events_handled += 1;
                g.counters.action_events_handled += 1;
            }
        } else if action == "palette"
            && self.on_palette_cmd.is_some()
            && let Some(proc) = spawn_palette_cmd(self.on_palette_cmd.as_deref())
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            reap_finished_children(&mut g.hook_procs);
            g.hook_procs.push(proc);
            g.counters.palette_events_handled += 1;
            g.counters.action_events_handled += 1;
        }
        sent
    }
}

fn json_f64(ev: &Value, key: &str, default: f64) -> f64 {
    match ev.get(key) {
        Some(v) if !v.is_boolean() => v.as_f64().filter(|f| f.is_finite()).unwrap_or(default),
        _ => default,
    }
}

fn json_i64(ev: &Value, key: &str, default: i64) -> i64 {
    match ev.get(key) {
        Some(v) if !v.is_boolean() => v.as_i64().unwrap_or_else(|| {
            v.as_f64().map_or(default, |f| f as i64)
        }),
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    fn make_mock_hid() -> (std::path::PathBuf, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
        let dir = std::env::temp_dir().join(format!(
            "onix-hid-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&dir);
        let sock = dir.join("simhid.sock");
        let listener = UnixListener::bind(&sock).expect("bind hid");
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let lines_bg = Arc::clone(&lines);
        let handle = thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let reader = BufReader::new(stream);
                for line in reader.lines().map_while(Result::ok) {
                    let t = line.trim().to_string();
                    if !t.is_empty() {
                        lines_bg.lock().unwrap().push(t);
                    }
                }
            }
        });
        (sock, lines, handle)
    }

    #[test]
    fn gamepad_command_formatting_and_validation() {
        assert_eq!(
            format_gamepad_command(&json!({"type": "gamepad", "button": "a", "state": "down"})),
            Some("gamepad a down".to_string())
        );
        assert_eq!(
            format_gamepad_command(&json!({"type": "gamepad", "stick": "left", "x": 0.75, "y": -0.5})),
            Some("gamepad stick left 0.7500 -0.5000".to_string())
        );
        assert_eq!(
            format_gamepad_command(&json!({"type": "gamepad", "stick": "right", "x": -1.5, "y": 2.0})),
            Some("gamepad stick right -1.0000 1.0000".to_string())
        );
        assert_eq!(
            format_gamepad_command(&json!({"type": "gamepad", "button": "a; rm -rf /", "state": "down"})),
            None
        );
        assert_eq!(
            format_gamepad_command(
                &json!({"type": "gamepad", "state": [0, 1, 0, 0, 0.5, -0.5, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]})
            ),
            Some(
                "gamepad state 0.0000 1.0000 0.0000 0.0000 0.5000 -0.5000 0.0000 0.0000 0.0000 0.0000 0.0000 0.0000 1.0000 0.0000 0.0000 0.0000"
                    .to_string()
            )
        );
    }

    #[test]
    fn pointer_mode_and_crop_rotation_inverse_remapping() {
        let (sock, lines, handle) = make_mock_hid();
        let sink = SimHidSink::new(SimHidSinkConfig {
            hid_sock_path: Some(sock.to_string_lossy().into_owned()),
            input_log_path: None,
            key_delay_ms: 0.0,
            ctrl_as_cmd: true,
            scroll_steps: 4,
            scroll_step_delay_ms: 0.0,
            on_drop_cmd: None,
            on_screenshot_cmd: None,
            on_palette_cmd: None,
            get_latest_frame: None,
            on_visibility: None,
            input_mode: BridgeInputMode::Pointer,
            hwkb: Some(true),
            initial_orientation: "portrait".to_string(),
            on_orientation: None,
            resize_handler: None,
        });
        sink.connect_init();
        // Crop 20,40,100,200 on 200x300, rotate 90 -> (0.25, 0.60) -> (0.40000, 0.63333)
        sink.set_crop_transform(
            200,
            300,
            CropRect {
                x: 20,
                y: 40,
                w: 100,
                h: 200,
            },
            Some(90),
        );
        sink.handle_event(&json!({"type": "mouse_move", "x": 0.25, "y": 0.60, "buttons": 0}));
        sink.handle_event(&json!({"type": "mouse_down", "button": 3, "x": 0.25, "y": 0.60}));
        sink.handle_event(&json!({"type": "mouse_up", "button": 3, "x": 0.25, "y": 0.60}));
        sink.handle_event(&json!({"type": "key_down", "keycode": 0x3B}));
        sink.handle_event(&json!({"type": "orientation", "toggle": true}));
        sink.close();
        let _ = handle.join();

        let got = lines.lock().unwrap().clone();
        assert_eq!(got[0], "hwkb connect");
        assert_eq!(got[1], "trackpad on");
        assert_eq!(got[2], "pointer at 0.40000 0.63333");
        assert_eq!(got[3], "key down 224");
        assert_eq!(got[4], "pointer at 0.40000 0.63333");
        assert_eq!(got[5], "pointer button down");
        assert_eq!(got[6], "pointer at 0.40000 0.63333");
        assert_eq!(got[7], "pointer button up");
        assert_eq!(got[8], "key up 224");
        assert_eq!(got[9], "key down 227");
        assert_eq!(got[10], "orientation landscapeLeft");

        if let Some(parent) = sock.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }

    #[test]
    fn pointer_wheel_px_swaps_dimensions_under_90_and_270_rotation() {
        let (sock, lines, handle) = make_mock_hid();
        let sink = SimHidSink::new(SimHidSinkConfig {
            hid_sock_path: Some(sock.to_string_lossy().into_owned()),
            input_log_path: None,
            key_delay_ms: 0.0,
            ctrl_as_cmd: false,
            scroll_steps: 1,
            scroll_step_delay_ms: 0.0,
            on_drop_cmd: None,
            on_screenshot_cmd: None,
            on_palette_cmd: None,
            get_latest_frame: None,
            on_visibility: None,
            input_mode: BridgeInputMode::Pointer,
            hwkb: Some(false),
            initial_orientation: "portrait".to_string(),
            on_orientation: None,
            resize_handler: None,
        });
        let scroll_ev = json!({
            "type": "scroll",
            "x": 0.5,
            "y": 0.5,
            "dx": 0.0,
            "dy": 10.0,
            "unit": "px",
            "pw": 800.0,
            "ph": 400.0,
        });
        for rot in [0, 90, 180, 270] {
            sink.set_rotation(rot);
            sink.handle_event(&scroll_ev);
        }
        sink.close();
        let _ = handle.join();

        let wheel_lines: Vec<String> = lines
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.starts_with("wheel px "))
            .cloned()
            .collect();
        assert_eq!(wheel_lines.len(), 4);
        assert!(wheel_lines[0].ends_with(" 800.0 400.0"), "rot=0: {}", wheel_lines[0]);
        assert!(wheel_lines[1].ends_with(" 400.0 800.0"), "rot=90: {}", wheel_lines[1]);
        assert!(wheel_lines[2].ends_with(" 800.0 400.0"), "rot=180: {}", wheel_lines[2]);
        assert!(wheel_lines[3].ends_with(" 400.0 800.0"), "rot=270: {}", wheel_lines[3]);

        if let Some(parent) = sock.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }

    #[test]
    fn connect_locked_sets_read_and_write_timeouts() {
        let dir = std::env::temp_dir().join(format!(
            "onix-hid-timeout-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&dir);
        let sock = dir.join("simhid.sock");
        let listener = UnixListener::bind(&sock).expect("bind hid");
        let accept_thread = thread::spawn(move || listener.accept().ok());

        let sink = SimHidSink::new(SimHidSinkConfig {
            hid_sock_path: Some(sock.to_string_lossy().into_owned()),
            input_log_path: None,
            key_delay_ms: 0.0,
            ctrl_as_cmd: false,
            scroll_steps: 1,
            scroll_step_delay_ms: 0.0,
            on_drop_cmd: None,
            on_screenshot_cmd: None,
            on_palette_cmd: None,
            get_latest_frame: None,
            on_visibility: None,
            input_mode: BridgeInputMode::Touch,
            hwkb: Some(false),
            initial_orientation: "portrait".to_string(),
            on_orientation: None,
            resize_handler: None,
        });
        assert!(sink.send_line("ping"));
        {
            let guard = sink.inner.lock().unwrap();
            let s = guard.sock.as_ref().expect("connected");
            assert_eq!(s.write_timeout().unwrap(), Some(Duration::from_millis(250)));
            assert_eq!(s.read_timeout().unwrap(), Some(Duration::from_millis(250)));
        }
        sink.close();
        let _ = accept_thread.join();
        let _ = fs::remove_dir_all(&dir);
    }
}
