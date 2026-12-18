// SPDX-License-Identifier: Apache-2.0

//! `xnulinux` DeviceBackend (`XnuDisplay` `fb_dump` + `XnuInput` evdev + control socket).
//!
//! Talks strictly out-of-process to:
//!   - Raw 32-bpp BGRA8888 framebuffer dump (`--fb-dump` / `ONIX_XNULINUX_FB_DUMP`, default `/var/tmp/xnu-fb`)
//!   - 8-byte `<HHi` Linux evdev input sink (`--input-in` / `ONIX_XNULINUX_INPUT_IN`)
//!   - Optional Unix domain control socket (`--control-sock` / `ONIX_XNULINUX_CONTROL_SOCK`)
//!     speaking newline-delimited JSON-RPC (`apps.list`, `apps.launch`, `device.info`, `input`).
//!   - Optional `onix-xnulinux-surface-bridge` socket (`--socket` / `ONIX_XNULINUX_SURFACE_SOCK`).

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::ctl::codec::{encode_bgra, infer_image_format, write_image_bytes};
use crate::ctl::{
    BackendError, BackendOptions, DeviceBackend, clamp_int, host_platform_info, is_readable_file,
    is_unix_socket, parse_int_auto, which_bin,
};

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_ABS: u16 = 3;
pub const SYN_REPORT: u16 = 0;
pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;

fn button_to_evdev(button: i32) -> u16 {
    match button {
        2 => BTN_MIDDLE,
        3 => BTN_RIGHT,
        _ => BTN_LEFT,
    }
}

fn key_name_to_evdev(norm: &str) -> Option<u16> {
    let code = match norm {
        "escape" | "esc" => 1,
        "backspace" => 14,
        "tab" => 15,
        "return" | "enter" => 28,
        "ctrl" => 29,
        "shift" => 42,
        "alt" => 56,
        "space" | "spc" => 57,
        "capslock" => 58,
        "home" => 102,
        "up" => 103,
        "pageup" => 104,
        "left" => 105,
        "right" => 106,
        "end" => 107,
        "down" => 108,
        "pagedown" => 109,
        "delete" => 111,
        "meta" => 125,
        s if s.len() == 1 => {
            let ch = s.chars().next()?;
            return ascii_plain_evdev(ch);
        }
        _ => return None,
    };
    Some(code)
}

fn ascii_plain_evdev(ch: char) -> Option<u16> {
    let code = match ch {
        '1' => 2,
        '2' => 3,
        '3' => 4,
        '4' => 5,
        '5' => 6,
        '6' => 7,
        '7' => 8,
        '8' => 9,
        '9' => 10,
        '0' => 11,
        '-' => 12,
        '=' => 13,
        '\t' => 15,
        'q' => 16,
        'w' => 17,
        'e' => 18,
        'r' => 19,
        't' => 20,
        'y' => 21,
        'u' => 22,
        'i' => 23,
        'o' => 24,
        'p' => 25,
        '[' => 26,
        ']' => 27,
        '\n' | '\r' => 28,
        'a' => 30,
        's' => 31,
        'd' => 32,
        'f' => 33,
        'g' => 34,
        'h' => 35,
        'j' => 36,
        'k' => 37,
        'l' => 38,
        ';' => 39,
        '\'' => 40,
        '`' => 41,
        '\\' => 43,
        'z' => 44,
        'x' => 45,
        'c' => 46,
        'v' => 47,
        'b' => 48,
        'n' => 49,
        'm' => 50,
        ',' => 51,
        '.' => 52,
        '/' => 53,
        ' ' => 57,
        _ => return None,
    };
    Some(code)
}

fn ascii_shifted_evdev(ch: char) -> Option<u16> {
    let code = match ch {
        '!' => 2,
        '@' => 3,
        '#' => 4,
        '$' => 5,
        '%' => 6,
        '^' => 7,
        '&' => 8,
        '*' => 9,
        '(' => 10,
        ')' => 11,
        '_' => 12,
        '+' => 13,
        '{' => 26,
        '}' => 27,
        ':' => 39,
        '"' => 40,
        '~' => 41,
        '|' => 43,
        '<' => 51,
        '>' => 52,
        '?' => 53,
        _ => return None,
    };
    Some(code)
}

fn norm_to_abs(nx: f64, ny: f64) -> (i32, i32) {
    let fx = nx.clamp(0.0, 1.0);
    let fy = ny.clamp(0.0, 1.0);
    (
        clamp_int(fx * 32767.0, 0, 32767),
        clamp_int(fy * 32767.0, 0, 32767),
    )
}

#[derive(Debug, Clone)]
pub struct XnulinuxBackend {
    pub fb_dump: String,
    pub fb_width: u32,
    pub fb_height: u32,
    pub input_in: Option<String>,
    pub control_sock: String,
    pub surface_sock: String,
    pub timeout: Duration,
}

impl XnulinuxBackend {
    pub const DISPLAY_NAME: &'static str =
        "xnulinux (EL1 XNU on Linux + onix-xnulinux-surface-bridge)";
    pub const ISOLATION_BOUNDARY: &'static str =
        "out_of_process_ipc:fb_dump+evdev_input_in+unix_control_sock";

    #[must_use]
    pub fn from_options(opts: &BackendOptions) -> Self {
        let xdg_rt = env::var("XDG_RUNTIME_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let default_ctl = match &xdg_rt {
            Some(rt) => Path::new(rt)
                .join("onix-xnulinux-ctl.sock")
                .to_string_lossy()
                .into_owned(),
            None => "/run/onix-xnulinux/ctl.sock".to_string(),
        };
        let default_surf = match &xdg_rt {
            Some(rt) => Path::new(rt)
                .join("onix-xnulinux.sock")
                .to_string_lossy()
                .into_owned(),
            None => "/run/onix-xnulinux/surface.sock".to_string(),
        };

        let fb_dump = opts
            .fb_dump
            .clone()
            .or_else(|| env::var("ONIX_XNULINUX_FB_DUMP").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "/var/tmp/xnu-fb".to_string());

        let fb_width = opts
            .fb_width
            .or_else(|| {
                env::var("ONIX_XNULINUX_FB_WIDTH")
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
            })
            .unwrap_or(1280);
        let fb_height = opts
            .fb_height
            .or_else(|| {
                env::var("ONIX_XNULINUX_FB_HEIGHT")
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
            })
            .unwrap_or(800);

        let input_in = opts
            .input_in
            .clone()
            .or_else(|| env::var("ONIX_XNULINUX_INPUT_IN").ok().filter(|s| !s.is_empty()));

        let control_sock = opts
            .control_sock
            .clone()
            .or_else(|| {
                env::var("ONIX_XNULINUX_CONTROL_SOCK")
                    .ok()
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(default_ctl);

        let surface_sock = opts
            .socket
            .clone()
            .or_else(|| opts.surface_sock.clone())
            .or_else(|| {
                env::var("ONIX_XNULINUX_SURFACE_SOCK")
                    .ok()
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(default_surf);

        Self {
            fb_dump,
            fb_width,
            fb_height,
            input_in,
            control_sock,
            surface_sock,
            timeout: Duration::from_secs(10),
        }
    }

    fn fb_dimensions(&self) -> (u32, u32) {
        let meta_path = format!("{}.meta.json", self.fb_dump);
        if is_readable_file(Some(&meta_path))
            && let Ok(text) = fs::read_to_string(&meta_path)
            && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text)
            && let (Some(w), Some(h)) = (
                map.get("width")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok()),
                map.get("height")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok()),
            )
            && w > 0
            && h > 0
        {
            return (w, h);
        }
        (self.fb_width, self.fb_height)
    }

    fn control_rpc(&self, method: &str, params: &Value) -> Result<Value, BackendError> {
        if !is_unix_socket(Some(&self.control_sock)) {
            return Err(BackendError::new(
                "xnulinux",
                format!(
                    "xnulinux control socket not reachable at {}",
                    self.control_sock
                ),
                "control_socket_unavailable",
            ));
        }
        let target = fs::canonicalize(&self.control_sock)
            .unwrap_or_else(|_| Path::new(&self.control_sock).to_path_buf());
        let mut stream = UnixStream::connect(&target).map_err(|e| {
            BackendError::new(
                "xnulinux",
                format!("xnulinux control RPC {method} I/O error: {e}"),
                "control_io",
            )
        })?;
        let _ = stream.set_read_timeout(Some(self.timeout));
        let _ = stream.set_write_timeout(Some(self.timeout));

        let mut req = serde_json::to_string(&json!({
            "method": method,
            "params": params,
            "id": 1,
        }))
        .map_err(|e| BackendError::new("xnulinux", e.to_string(), "control_io"))?;
        req.push('\n');
        stream
            .write_all(req.as_bytes())
            .and_then(|()| stream.flush())
            .map_err(|e| {
                BackendError::new(
                    "xnulinux",
                    format!("xnulinux control RPC {method} I/O error: {e}"),
                    "control_io",
                )
            })?;

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| {
            BackendError::new(
                "xnulinux",
                format!("xnulinux control RPC {method} I/O error: {e}"),
                "control_io",
            )
        })?;

        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Err(BackendError::new(
                "xnulinux",
                format!("Empty response from xnulinux control socket for {method}"),
                "control_empty",
            ));
        }

        let reply: Value = serde_json::from_str(trimmed).map_err(|e| {
            BackendError::new(
                "xnulinux",
                format!("Invalid JSON from xnulinux control socket: {e}"),
                "control_bad_json",
            )
        })?;

        if let Some(err) = reply.get("error")
            && !err.is_null()
        {
            return Err(BackendError::new(
                "xnulinux",
                format!("xnulinux control RPC {method} error: {err}"),
                "control_error",
            ));
        }
        Ok(reply)
    }

    fn write_evdev(&self, records: &[(u16, u16, i32)]) -> Result<usize, BackendError> {
        if let Some(ref input_in) = self.input_in {
            let p = Path::new(input_in);
            if let Some(parent) = p.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)
                    .map_err(|e| BackendError::new("xnulinux", e.to_string(), "io_error"))?;
            }
            let mut buf = Vec::with_capacity(records.len() * 8);
            for &(t, c, v) in records {
                buf.extend_from_slice(&t.to_le_bytes());
                buf.extend_from_slice(&c.to_le_bytes());
                buf.extend_from_slice(&v.to_le_bytes());
            }
            let mut fh = OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .map_err(|e| BackendError::new("xnulinux", e.to_string(), "io_error"))?;
            fh.write_all(&buf)
                .map_err(|e| BackendError::new("xnulinux", e.to_string(), "io_error"))?;
            return Ok(records.len());
        }
        if is_unix_socket(Some(&self.control_sock)) {
            let recs: Vec<Value> = records
                .iter()
                .map(|&(t, c, v)| json!([t, c, v]))
                .collect();
            self.control_rpc("input.evdev", &json!({"records": recs}))?;
            return Ok(records.len());
        }
        Err(BackendError::new(
            "xnulinux",
            "No xnulinux input sink configured (pass --input-in <path> or --control-sock <path>)",
            "input_unavailable",
        ))
    }
}

impl DeviceBackend for XnulinuxBackend {
    fn name(&self) -> &'static str {
        "xnulinux"
    }

    fn capabilities(&self) -> Value {
        json!({
            "backend": "xnulinux",
            "display_name": Self::DISPLAY_NAME,
            "isolation_boundary": Self::ISOLATION_BOUNDARY,
            "supported_hosts": ["aarch64-linux", "x86_64-linux"],
            "screenshot": true,
            "screenshot_formats": ["png", "bgra", "ppm"],
            "input_tap": true,
            "input_swipe": true,
            "input_text": true,
            "input_key": true,
            "apps_list": true,
            "apps_launch": true,
            "window_stream": true,
            "tcc_check": false,
            "byo_assets_required": false,
            "protocol": "fb_dump+evdev+onix-ios-window-v1",
        })
    }

    fn probe(&self) -> Value {
        let (os_name, arch) = host_platform_info();
        let fb_live = is_readable_file(Some(&self.fb_dump))
            && fs::metadata(&self.fb_dump)
                .map(|m| m.len() > 0)
                .unwrap_or(false);
        let ctl_live = is_unix_socket(Some(&self.control_sock));
        let surf_live = is_unix_socket(Some(&self.surface_sock));
        let xnu_mod = Path::new("/sys/module/xnu").is_dir();
        let bridge_bin = which_bin("onix-xnulinux-surface-bridge");

        let ready = fb_live || ctl_live || surf_live;
        let available = ready || (os_name == "linux" && (xnu_mod || bridge_bin.is_some()));

        let reason = if ready {
            let mut parts: Vec<String> = Vec::new();
            if fb_live {
                parts.push(format!("fb_dump at {}", self.fb_dump));
            }
            if ctl_live {
                parts.push(format!("control socket at {}", self.control_sock));
            }
            if surf_live {
                parts.push(format!("surface socket at {}", self.surface_sock));
            }
            format!("Live xnulinux endpoints detected: {}", parts.join(", "))
        } else if available {
            "xnulinux bridge/module available on Linux host; no active framebuffer or socket detected"
                .to_string()
        } else {
            "No active xnulinux framebuffer, socket, or kernel module detected".to_string()
        };

        let (w, h) = self.fb_dimensions();
        json!({
            "backend": "xnulinux",
            "display_name": Self::DISPLAY_NAME,
            "ready": ready,
            "available": available,
            "reason": reason,
            "host_os": os_name,
            "host_arch": arch,
            "endpoints": {
                "fb_dump": self.fb_dump,
                "fb_live": fb_live,
                "fb_width": w,
                "fb_height": h,
                "input_in": self.input_in,
                "control_sock": self.control_sock,
                "control_live": ctl_live,
                "surface_sock": self.surface_sock,
                "surface_live": surf_live,
                "xnu_module_loaded": xnu_mod,
                "surface_bridge_bin": bridge_bin,
            },
            "capabilities": self.capabilities(),
            "license_isolation": "GPL-2.0 fki.ko / APSL-2.0 xnu.ko isolated behind fb_dump, evdev file, and Unix socket IPC",
        })
    }

    fn list_apps(&self, ios_only: bool) -> Result<Value, BackendError> {
        let reply = self.control_rpc("apps.list", &json!({"ios_only": ios_only}))?;
        let result = reply.get("result").unwrap_or(&reply);
        let apps: Vec<Value> = if let Some(arr) = result.get("apps").and_then(Value::as_array) {
            arr.clone()
        } else if let Some(arr) = result.as_array() {
            arr.clone()
        } else {
            Vec::new()
        };
        let count = apps.len();
        Ok(json!({
            "ok": true,
            "backend": "xnulinux",
            "ios_only": ios_only,
            "apps": apps,
            "count": count,
        }))
    }

    fn launch_app(
        &self,
        bundle_id: &str,
        app_path: Option<&str>,
        args: Option<&[String]>,
    ) -> Result<Value, BackendError> {
        let mut params = json!({"bundle_id": bundle_id});
        if let Some(obj) = params.as_object_mut() {
            if let Some(ap) = app_path {
                obj.insert("app_path".to_string(), json!(ap));
            }
            if let Some(extra) = args
                && !extra.is_empty()
            {
                obj.insert("args".to_string(), json!(extra));
            }
        }
        let reply = self.control_rpc("apps.launch", &params)?;
        let res = reply.get("result").cloned().unwrap_or(reply);
        Ok(json!({
            "ok": true,
            "backend": "xnulinux",
            "bundle_id": bundle_id,
            "launched": true,
            "result": res,
        }))
    }

    fn screenshot(&self, out_path: &str, fmt: Option<&str>) -> Result<Value, BackendError> {
        let target_fmt = infer_image_format(Some(out_path), fmt);
        if !is_readable_file(Some(&self.fb_dump)) {
            return Err(BackendError::new(
                "xnulinux",
                format!("xnulinux fb_dump not found or unreadable: {}", self.fb_dump),
                "fb_missing",
            ));
        }
        let (w, h) = self.fb_dimensions();
        let expected = (w as usize)
            .checked_mul(h as usize)
            .and_then(|p| p.checked_mul(4))
            .ok_or_else(|| {
                BackendError::new("xnulinux", "Framebuffer dimensions overflow", "fb_invalid")
            })?;

        let fh = File::open(&self.fb_dump).map_err(|e| {
            BackendError::new(
                "xnulinux",
                format!("Failed opening fb_dump {}: {e}", self.fb_dump),
                "fb_missing",
            )
        })?;
        let mut raw = Vec::new();
        fh.take(expected as u64)
            .read_to_end(&mut raw)
            .map_err(|e| BackendError::new("xnulinux", e.to_string(), "io_error"))?;
        if raw.is_empty() {
            return Err(BackendError::new(
                "xnulinux",
                format!("xnulinux fb_dump is empty: {}", self.fb_dump),
                "fb_empty",
            ));
        }
        if raw.len() < expected {
            raw.resize(expected, 0);
        }

        let payload = encode_bgra(w, h, &raw, &target_fmt)
            .map_err(|e| BackendError::new("xnulinux", e, "encode_error"))?;
        let mut meta = write_image_bytes(out_path, w, h, &payload, &target_fmt)
            .map_err(|e| BackendError::new("xnulinux", e, "io_error"))?;
        meta.insert("ok".to_string(), json!(true));
        meta.insert("backend".to_string(), json!("xnulinux"));
        meta.insert("fb_dump".to_string(), json!(self.fb_dump));
        Ok(Value::Object(meta))
    }

    fn input_tap(&self, x: f64, y: f64, button: i32) -> Result<Value, BackendError> {
        let (ax, ay) = norm_to_abs(x, y);
        let btn = button_to_evdev(button);
        let records = [
            (EV_ABS, ABS_X, ax),
            (EV_ABS, ABS_Y, ay),
            (EV_KEY, btn, 1),
            (EV_SYN, SYN_REPORT, 0),
            (EV_KEY, btn, 0),
            (EV_SYN, SYN_REPORT, 0),
        ];
        let written = self.write_evdev(&records)?;
        Ok(json!({
            "ok": true,
            "backend": "xnulinux",
            "action": "tap",
            "x": x,
            "y": y,
            "abs_x": ax,
            "abs_y": ay,
            "evdev_records_written": written,
        }))
    }

    fn input_swipe(
        &self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        duration_ms: i32,
        steps: i32,
    ) -> Result<Value, BackendError> {
        let (sx, sy) = norm_to_abs(x1, y1);
        let (ex, ey) = norm_to_abs(x2, y2);
        let nsteps = steps.max(1);
        let mut records: Vec<(u16, u16, i32)> = vec![
            (EV_ABS, ABS_X, sx),
            (EV_ABS, ABS_Y, sy),
            (EV_KEY, BTN_LEFT, 1),
            (EV_SYN, SYN_REPORT, 0),
        ];
        for i in 1..=nsteps {
            let frac = f64::from(i) / f64::from(nsteps);
            let cx = clamp_int(f64::from(sx) + f64::from(ex - sx) * frac, 0, 32767);
            let cy = clamp_int(f64::from(sy) + f64::from(ey - sy) * frac, 0, 32767);
            records.push((EV_ABS, ABS_X, cx));
            records.push((EV_ABS, ABS_Y, cy));
            records.push((EV_SYN, SYN_REPORT, 0));
        }
        records.push((EV_KEY, BTN_LEFT, 0));
        records.push((EV_SYN, SYN_REPORT, 0));
        let written = self.write_evdev(&records)?;
        Ok(json!({
            "ok": true,
            "backend": "xnulinux",
            "action": "swipe",
            "x1": x1,
            "y1": y1,
            "x2": x2,
            "y2": y2,
            "duration_ms": duration_ms,
            "steps": nsteps,
            "evdev_records_written": written,
        }))
    }

    fn input_text(&self, text: &str) -> Result<Value, BackendError> {
        let mut records: Vec<(u16, u16, i32)> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        for ch in text.chars() {
            if let Some(code) = ascii_shifted_evdev(ch) {
                records.extend_from_slice(&[
                    (EV_KEY, 42, 1),
                    (EV_KEY, code, 1),
                    (EV_SYN, SYN_REPORT, 0),
                    (EV_KEY, code, 0),
                    (EV_KEY, 42, 0),
                    (EV_SYN, SYN_REPORT, 0),
                ]);
            } else if ch.is_ascii_uppercase() {
                if let Some(code) = ascii_plain_evdev(ch.to_ascii_lowercase()) {
                    records.extend_from_slice(&[
                        (EV_KEY, 42, 1),
                        (EV_KEY, code, 1),
                        (EV_SYN, SYN_REPORT, 0),
                        (EV_KEY, code, 0),
                        (EV_KEY, 42, 0),
                        (EV_SYN, SYN_REPORT, 0),
                    ]);
                } else {
                    skipped.push(ch.to_string());
                }
            } else if let Some(code) = ascii_plain_evdev(ch) {
                records.extend_from_slice(&[
                    (EV_KEY, code, 1),
                    (EV_SYN, SYN_REPORT, 0),
                    (EV_KEY, code, 0),
                    (EV_SYN, SYN_REPORT, 0),
                ]);
            } else {
                skipped.push(ch.to_string());
            }
        }
        if records.is_empty() {
            return Err(BackendError::new(
                "xnulinux",
                "No mappable ASCII characters in text input",
                "invalid_input",
            ));
        }
        let written = self.write_evdev(&records)?;
        Ok(json!({
            "ok": true,
            "backend": "xnulinux",
            "action": "text",
            "length": text.chars().count(),
            "skipped": skipped,
            "evdev_records_written": written,
        }))
    }

    fn input_key(&self, key: &str, action: &str) -> Result<Value, BackendError> {
        let norm = key.trim().to_ascii_lowercase();
        let act = action.trim().to_ascii_lowercase();
        if !matches!(act.as_str(), "press" | "down" | "up") {
            return Err(BackendError::new(
                "xnulinux",
                format!("Invalid key action '{action}'"),
                "invalid_input",
            ));
        }
        let code = key_name_to_evdev(&norm)
            .or_else(|| parse_int_auto(&norm).and_then(|v| u16::try_from(v).ok()));
        let Some(c) = code else {
            return Err(BackendError::new(
                "xnulinux",
                format!("Unknown xnulinux key '{key}'"),
                "invalid_input",
            ));
        };

        let mut records: Vec<(u16, u16, i32)> = Vec::new();
        if matches!(act.as_str(), "press" | "down") {
            records.push((EV_KEY, c, 1));
            records.push((EV_SYN, SYN_REPORT, 0));
        }
        if matches!(act.as_str(), "press" | "up") {
            records.push((EV_KEY, c, 0));
            records.push((EV_SYN, SYN_REPORT, 0));
        }
        let written = self.write_evdev(&records)?;
        Ok(json!({
            "ok": true,
            "backend": "xnulinux",
            "action": "key",
            "key": norm,
            "evdev_code": c,
            "key_action": act,
            "evdev_records_written": written,
        }))
    }
}
