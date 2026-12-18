// SPDX-License-Identifier: Apache-2.0

//! Linux evdev & synthetic JSONL/binary gamepad translator to `simhid.sock`.

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::GAMEPAD_SCHEMA;
use crate::probe::discover_input_devices;
use crate::util::{SimHidClient, install_signal_handlers, signal_stop_requested};

pub const DEFAULT_DEADZONE: f64 = 0.15;
pub const DEFAULT_AXIS_MAX: i32 = 32767;
pub const DEFAULT_TRIGGER_THRESHOLD: i32 = 64;

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_ABS: u16 = 3;

pub const SYN_REPORT: u16 = 0;

pub const ABS_X: u16 = 0;
pub const ABS_Y: u16 = 1;
pub const ABS_Z: u16 = 2;
pub const ABS_RX: u16 = 3;
pub const ABS_RY: u16 = 4;
pub const ABS_RZ: u16 = 5;
pub const ABS_HAT0X: u16 = 16;
pub const ABS_HAT0Y: u16 = 17;

/// Packed `<llHHi` synthetic/portable `input_event` record size (4 + 4 + 2 + 2 + 4 = 16 bytes),
/// matching Python `struct.calcsize("<llHHi")`.
pub const INPUT_EVENT_SIZE: usize = 16;

/// Native kernel `struct input_event` size (`timeval` = 2 * `c_long`, `u16`, `u16`, `i32`).
pub const NATIVE_INPUT_EVENT_SIZE: usize = std::mem::size_of::<libc::c_long>() * 2 + 8;

/// Linux `EVIOCGABS(abs) = _IOR('E', 0x40 + abs, struct input_absinfo[6 * int32])`.
const EVIOCGABS_BASE: libc::c_ulong = 0x8018_4540;

#[must_use]
pub fn ev_key_button_name(code: u16) -> Option<&'static str> {
    match code {
        304 => Some("a"),     // BTN_SOUTH
        305 => Some("b"),     // BTN_EAST
        307 => Some("x"),     // BTN_NORTH
        308 => Some("y"),     // BTN_WEST
        310 => Some("l1"),    // BTN_TL
        311 => Some("r1"),    // BTN_TR
        312 => Some("l2"),    // BTN_TL2
        313 => Some("r2"),    // BTN_TR2
        544 => Some("up"),    // BTN_DPAD_UP
        545 => Some("down"),  // BTN_DPAD_DOWN
        546 => Some("left"),  // BTN_DPAD_LEFT
        547 => Some("right"), // BTN_DPAD_RIGHT
        _ => None,
    }
}

fn lookup_ev_type_name(s: &str) -> Option<u16> {
    match s {
        "EV_SYN" | "SYN" => Some(EV_SYN),
        "EV_KEY" | "KEY" => Some(EV_KEY),
        "EV_ABS" | "ABS" => Some(EV_ABS),
        _ => None,
    }
}

fn lookup_ev_code_name(s: &str) -> Option<u16> {
    match s {
        "SYN_REPORT" => Some(SYN_REPORT),
        "BTN_SOUTH" | "BTN_A" => Some(304),
        "BTN_EAST" | "BTN_B" => Some(305),
        "BTN_NORTH" | "BTN_X" => Some(307),
        "BTN_WEST" | "BTN_Y" => Some(308),
        "BTN_TL" => Some(310),
        "BTN_TR" => Some(311),
        "BTN_TL2" => Some(312),
        "BTN_TR2" => Some(313),
        "BTN_DPAD_UP" => Some(544),
        "BTN_DPAD_DOWN" => Some(545),
        "BTN_DPAD_LEFT" => Some(546),
        "BTN_DPAD_RIGHT" => Some(547),
        "ABS_X" => Some(ABS_X),
        "ABS_Y" => Some(ABS_Y),
        "ABS_Z" => Some(ABS_Z),
        "ABS_RX" => Some(ABS_RX),
        "ABS_RY" => Some(ABS_RY),
        "ABS_RZ" => Some(ABS_RZ),
        "ABS_HAT0X" => Some(ABS_HAT0X),
        "ABS_HAT0Y" => Some(ABS_HAT0Y),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StickState {
    raw_bits: [u64; 2],
    emitted_bits: [u64; 2],
    dirty: [bool; 2],
}

impl Default for StickState {
    fn default() -> Self {
        Self {
            raw_bits: [0.0f64.to_bits(), 0.0f64.to_bits()],
            emitted_bits: [0.0f64.to_bits(), 0.0f64.to_bits()],
            dirty: [false, false],
        }
    }
}

/// Stateful Linux evdev -> `simhid.sock` gamepad line translator.
pub struct GamepadTranslator {
    deadzone: f64,
    axis_max: f64,
    trigger_threshold: i32,
    left: StickState,
    right: StickState,
    hat_x: i8,
    hat_y: i8,
    l2_down: bool,
    r2_down: bool,
}

impl GamepadTranslator {
    pub fn new(deadzone: f64, axis_max: i32, trigger_threshold: i32) -> Result<Self, String> {
        if axis_max <= 0 {
            return Err(format!("axis_max must be positive, got {axis_max}"));
        }
        Ok(Self {
            deadzone: deadzone.clamp(0.0, 0.99),
            axis_max: f64::from(axis_max),
            trigger_threshold,
            left: StickState::default(),
            right: StickState::default(),
            hat_x: 0,
            hat_y: 0,
            l2_down: false,
            r2_down: false,
        })
    }

    fn normalize_axis(&self, raw: i32) -> f64 {
        let norm = (f64::from(raw) / self.axis_max).clamp(-1.0, 1.0);
        if norm.abs() < self.deadzone || norm == 0.0 {
            0.0
        } else {
            norm
        }
    }

    fn flush_stick_inner(side_name: &str, st: &mut StickState) -> Option<String> {
        if !st.dirty[0] && !st.dirty[1] {
            return None;
        }
        st.dirty = [false, false];
        let nx = f64::from_bits(st.raw_bits[0]);
        let ny = f64::from_bits(st.raw_bits[1]);
        let rx = (nx * 10_000.0).round() / 10_000.0;
        let ry = (ny * 10_000.0).round() / 10_000.0;
        let qx = if rx == 0.0 { 0.0 } else { rx };
        let qy = if ry == 0.0 { 0.0 } else { ry };
        let cur = [qx.to_bits(), qy.to_bits()];
        if cur == st.emitted_bits {
            return None;
        }
        st.emitted_bits = cur;
        Some(format!("gamepad stick {side_name} {qx:.4} {qy:.4}"))
    }

    pub fn flush(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(l) = Self::flush_stick_inner("left", &mut self.left) {
            out.push(l);
        }
        if let Some(r) = Self::flush_stick_inner("right", &mut self.right) {
            out.push(r);
        }
        out
    }

    fn update_hat(old: i8, new: i8, neg_btn: &str, pos_btn: &str) -> Vec<String> {
        let mut lines = Vec::new();
        if old == new {
            return lines;
        }
        if old < 0 {
            lines.push(format!("gamepad {neg_btn} up"));
        } else if old > 0 {
            lines.push(format!("gamepad {pos_btn} up"));
        }
        if new < 0 {
            lines.push(format!("gamepad {neg_btn} down"));
        } else if new > 0 {
            lines.push(format!("gamepad {pos_btn} down"));
        }
        lines
    }

    fn update_trigger(name: &str, state: &mut bool, threshold: i32, raw: i32) -> Option<String> {
        let pressed = raw > threshold;
        if pressed == *state {
            return None;
        }
        *state = pressed;
        Some(format!(
            "gamepad {name} {}",
            if pressed { "down" } else { "up" }
        ))
    }

    pub fn feed(&mut self, ev_type: u16, code: u16, value: i32) -> Vec<String> {
        if ev_type == EV_SYN {
            if code == SYN_REPORT {
                return self.flush();
            }
            return Vec::new();
        }

        if ev_type == EV_KEY {
            let mut lines = self.flush();
            if let Some(btn) = ev_key_button_name(code) {
                if value == 1 {
                    lines.push(format!("gamepad {btn} down"));
                } else if value == 0 {
                    lines.push(format!("gamepad {btn} up"));
                }
            }
            return lines;
        }

        if ev_type == EV_ABS {
            match code {
                ABS_X | ABS_Y | ABS_RX | ABS_RY => {
                    let is_left = matches!(code, ABS_X | ABS_Y);
                    let axis_idx = if matches!(code, ABS_X | ABS_RX) { 0 } else { 1 };
                    let norm = self.normalize_axis(value);
                    let mut lines = Vec::new();
                    let (side_name, stick) = if is_left {
                        ("left", &mut self.left)
                    } else {
                        ("right", &mut self.right)
                    };
                    if stick.dirty[axis_idx]
                        && let Some(flushed) = Self::flush_stick_inner(side_name, stick)
                    {
                        lines.push(flushed);
                    }
                    stick.raw_bits[axis_idx] = norm.to_bits();
                    stick.dirty[axis_idx] = true;
                    return lines;
                }
                ABS_HAT0X => {
                    let mut lines = self.flush();
                    let new_val = if value < 0 {
                        -1
                    } else if value > 0 {
                        1
                    } else {
                        0
                    };
                    lines.extend(Self::update_hat(self.hat_x, new_val, "left", "right"));
                    self.hat_x = new_val;
                    return lines;
                }
                ABS_HAT0Y => {
                    let mut lines = self.flush();
                    let new_val = if value < 0 {
                        -1
                    } else if value > 0 {
                        1
                    } else {
                        0
                    };
                    lines.extend(Self::update_hat(self.hat_y, new_val, "up", "down"));
                    self.hat_y = new_val;
                    return lines;
                }
                ABS_Z => {
                    let mut lines = self.flush();
                    if let Some(l) =
                        Self::update_trigger("l2", &mut self.l2_down, self.trigger_threshold, value)
                    {
                        lines.push(l);
                    }
                    return lines;
                }
                ABS_RZ => {
                    let mut lines = self.flush();
                    if let Some(l) =
                        Self::update_trigger("r2", &mut self.r2_down, self.trigger_threshold, value)
                    {
                        lines.push(l);
                    }
                    return lines;
                }
                _ => {}
            }
        }

        Vec::new()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct InputEventTuple {
    pub ev_type: u16,
    pub code: u16,
    pub value: i32,
    pub delay_sec: f64,
}

fn unpack_input_event(chunk: &[u8], record_size: usize) -> (u16, u16, i32) {
    let off = record_size - 8;
    let ev_type = u16::from_le_bytes([chunk[off], chunk[off + 1]]);
    let code = u16::from_le_bytes([chunk[off + 2], chunk[off + 3]]);
    let value = i32::from_le_bytes([chunk[off + 4], chunk[off + 5], chunk[off + 6], chunk[off + 7]]);
    (ev_type, code, value)
}

fn parse_int_radixed(s: &str) -> Result<i64, String> {
    let trimmed = s.trim();
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).map_err(|e| e.to_string())
    } else if let Some(bin) = trimmed.strip_prefix("0b").or_else(|| trimmed.strip_prefix("0B")) {
        i64::from_str_radix(bin, 2).map_err(|e| e.to_string())
    } else if let Some(oct) = trimmed.strip_prefix("0o").or_else(|| trimmed.strip_prefix("0O")) {
        i64::from_str_radix(oct, 8).map_err(|e| e.to_string())
    } else {
        trimmed.parse::<i64>().map_err(|e| e.to_string())
    }
}

fn parse_ev_field(
    val: &Value,
    lookup: fn(&str) -> Option<u16>,
    field_name: &str,
) -> Result<u16, String> {
    if let Some(n) = val.as_i64() {
        return u16::try_from(n).map_err(|_| format!("invalid evdev {field_name}: {val}"));
    }
    if let Some(s) = val.as_str() {
        let upper = s.trim().to_ascii_uppercase();
        if let Some(code) = lookup(&upper) {
            return Ok(code);
        }
        if let Ok(n) = parse_int_radixed(s)
            && let Ok(u) = u16::try_from(n)
        {
            return Ok(u);
        }
        return Err(format!("invalid evdev {field_name}: {val}"));
    }
    Err(format!("invalid evdev {field_name}: {val}"))
}

fn detect_synthetic_is_jsonl(data: &[u8]) -> bool {
    if data.is_empty() {
        return true;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return false;
    };
    for line in text.lines() {
        let stripped = line.trim();
        if stripped.is_empty() || stripped.starts_with('#') {
            continue;
        }
        if stripped.starts_with('{') {
            return serde_json::from_str::<Value>(stripped).is_ok_and(|v| v.is_object());
        }
        return false;
    }
    true
}

pub fn load_synthetic_events(path: &Path) -> Result<Vec<InputEventTuple>, String> {
    let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if data.is_empty() {
        return Ok(Vec::new());
    }

    if detect_synthetic_is_jsonl(&data) {
        let text =
            String::from_utf8(data).map_err(|e| format!("{}: invalid UTF-8: {e}", path.display()))?;
        let mut out = Vec::new();
        for (idx, raw_line) in text.lines().enumerate() {
            let lineno = idx + 1;
            let stripped = raw_line.trim();
            if stripped.is_empty() || stripped.starts_with('#') {
                continue;
            }
            let obj: Value = serde_json::from_str(stripped)
                .map_err(|e| format!("{}:{lineno}: invalid JSONL: {e}", path.display()))?;
            let Some(map) = obj.as_object() else {
                return Err(format!("{}:{lineno}: expected JSON object", path.display()));
            };
            let raw_type = map.get("type").or_else(|| map.get("ev_type")).ok_or_else(|| {
                format!("{}:{lineno}: missing 'type' or 'code'", path.display())
            })?;
            let raw_code = map.get("code").ok_or_else(|| {
                format!("{}:{lineno}: missing 'type' or 'code'", path.display())
            })?;
            let ev_type = parse_ev_field(raw_type, lookup_ev_type_name, "type")?;
            let code = parse_ev_field(raw_code, lookup_ev_code_name, "code")?;
            let value = match map.get("value") {
                None => 0i32,
                Some(v) => v
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(|| format!("{}:{lineno}: invalid 'value': {v}", path.display()))?,
            };
            let delay_ms = map
                .get("delay_ms")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            out.push(InputEventTuple {
                ev_type,
                code,
                value,
                delay_sec: (delay_ms / 1000.0).max(0.0),
            });
        }
        Ok(out)
    } else {
        if data.len() < INPUT_EVENT_SIZE || !data.len().is_multiple_of(INPUT_EVENT_SIZE) {
            return Err(format!(
                "{}: binary synthetic file size {} is not a multiple of struct input_event ({INPUT_EVENT_SIZE} bytes)",
                path.display(),
                data.len()
            ));
        }
        let mut out = Vec::with_capacity(data.len() / INPUT_EVENT_SIZE);
        for chunk in data.as_chunks::<INPUT_EVENT_SIZE>().0 {
            let (ev_type, code, value) = unpack_input_event(chunk, INPUT_EVENT_SIZE);
            out.push(InputEventTuple {
                ev_type,
                code,
                value,
                delay_sec: 0.0,
            });
        }
        Ok(out)
    }
}

fn probe_evdev_trigger_threshold(path: &Path, default_threshold: i32) -> i32 {
    let Ok(meta) = fs::metadata(path) else {
        return default_threshold;
    };
    if !meta.file_type().is_char_device() {
        return default_threshold;
    }
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return default_threshold;
    };
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK) };
    if fd < 0 {
        return default_threshold;
    }
    let mut absinfo = [0i32; 6];
    let req = (EVIOCGABS_BASE + libc::c_ulong::from(ABS_Z)) as libc::Ioctl;
    let rc = unsafe { libc::ioctl(fd, req, absinfo.as_mut_ptr()) };
    unsafe {
        libc::close(fd);
    }
    if rc == 0 {
        let minimum = absinfo[1];
        let maximum = absinfo[2];
        if maximum > minimum {
            return (f64::from(minimum) + f64::from(maximum - minimum) * 0.25) as i32;
        }
    }
    default_threshold
}

fn stream_evdev_binary<F>(path: &Path, mut on_event: F) -> io::Result<()>
where
    F: FnMut(u16, u16, i32) -> io::Result<()>,
{
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }

    let result = (|| -> io::Result<()> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mode_type = st.st_mode & libc::S_IFMT;
        let is_reg = mode_type == libc::S_IFREG;
        let record_size = if mode_type == libc::S_IFCHR {
            NATIVE_INPUT_EVENT_SIZE
        } else {
            INPUT_EVENT_SIZE
        };

        let mut buf: Vec<u8> = Vec::new();
        let mut read_buf = vec![0u8; record_size * 64];

        while !signal_stop_requested() {
            if !is_reg {
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                let prc = unsafe { libc::poll(&mut pfd, 1, 200) };
                if prc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                if prc == 0 {
                    continue;
                }
            }

            let n = unsafe {
                libc::read(
                    fd,
                    read_buf.as_mut_ptr().cast::<libc::c_void>(),
                    read_buf.len(),
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&read_buf[..n as usize]);
            let mut consumed = 0usize;
            while buf.len() - consumed >= record_size {
                let (ev_type, code, value) =
                    unpack_input_event(&buf[consumed..consumed + record_size], record_size);
                consumed += record_size;
                on_event(ev_type, code, value)?;
                if signal_stop_requested() {
                    break;
                }
            }
            if consumed > 0 {
                buf.drain(..consumed);
            }
        }
        Ok(())
    })();

    unsafe {
        libc::close(fd);
    }
    result
}

pub struct GamepadArgs {
    pub hid_sock: Option<String>,
    pub evdev: Option<String>,
    pub synthetic_events: Option<String>,
    pub deadzone: f64,
    pub axis_max: i32,
    pub trigger_threshold: Option<i32>,
    pub list_devices: bool,
    pub dev_dir: String,
    pub sys_dir: String,
    pub emit_json: bool,
}

pub fn cmd_gamepad(args: &GamepadArgs) -> Result<i32, String> {
    if args.list_devices {
        let devices = discover_input_devices(Path::new(&args.dev_dir), Path::new(&args.sys_dir));
        let gamepads: Vec<Value> = devices
            .iter()
            .filter(|d| d.get("is_gamepad").and_then(Value::as_bool).unwrap_or(false))
            .cloned()
            .collect();
        let doc = json!({
            "ok": true,
            "schema": GAMEPAD_SCHEMA,
            "devices": devices,
            "gamepads": gamepads,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("serializable JSON")
        );
        return Ok(0);
    }

    let Some(ref hid_sock) = args.hid_sock else {
        eprintln!(
            "onix-ios-hw-bridge gamepad: --hid-sock is required unless --list-devices is set"
        );
        return Ok(2);
    };

    if args.evdev.is_some() == args.synthetic_events.is_some() {
        eprintln!(
            "onix-ios-hw-bridge gamepad: specify exactly one of --evdev <PATH> or --synthetic-events <PATH>"
        );
        return Ok(2);
    }

    let trigger_threshold = match args.trigger_threshold {
        Some(t) => t,
        None => {
            if let Some(ref evdev_path) = args.evdev {
                probe_evdev_trigger_threshold(Path::new(evdev_path), DEFAULT_TRIGGER_THRESHOLD)
            } else {
                DEFAULT_TRIGGER_THRESHOLD
            }
        }
    };

    let mut translator = GamepadTranslator::new(args.deadzone, args.axis_max, trigger_threshold)?;
    let hid = SimHidClient::new(Path::new(hid_sock), 5, Duration::from_millis(50));
    install_signal_handlers();

    let mut events_read: u64 = 0;
    let mut commands_emitted: u64 = 0;

    let run_res: Result<(), String> = (|| {
        if let Some(ref syn_path) = args.synthetic_events {
            let events = load_synthetic_events(Path::new(syn_path))?;
            for ev in events {
                if signal_stop_requested() {
                    break;
                }
                events_read += 1;
                if ev.delay_sec > 0.0 {
                    thread::sleep(Duration::from_secs_f64(ev.delay_sec));
                }
                let lines = translator.feed(ev.ev_type, ev.code, ev.value);
                if !lines.is_empty() {
                    hid.send_lines(&lines).map_err(|e| e.to_string())?;
                    commands_emitted += lines.len() as u64;
                }
            }
        } else if let Some(ref evdev_path) = args.evdev {
            stream_evdev_binary(Path::new(evdev_path), |ev_type, code, value| {
                events_read += 1;
                let lines = translator.feed(ev_type, code, value);
                if !lines.is_empty() {
                    hid.send_lines(&lines)?;
                    commands_emitted += lines.len() as u64;
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        }

        let tail = translator.flush();
        if !tail.is_empty() {
            hid.send_lines(&tail).map_err(|e| e.to_string())?;
            commands_emitted += tail.len() as u64;
        }
        Ok(())
    })();

    hid.close();
    run_res?;

    if args.emit_json {
        let doc = json!({
            "ok": true,
            "schema": GAMEPAD_SCHEMA,
            "events_read": events_read,
            "commands_sent": commands_emitted,
            "hid_sock": hid_sock,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("serializable JSON")
        );
    }

    Ok(0)
}
