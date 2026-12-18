// SPDX-License-Identifier: Apache-2.0

//! `x86Sim` + `agent-sim` DeviceBackend (strictly out-of-process IPC & CLI).
//!
//! License Firewall:
//!   - NEVER links or references `x86sim` (`GPL-3.0-or-later`) Nix store paths.
//!   - Display capture: maps `simfb` v3 "SFBR" shared-memory ring (`--ring` / `ONIX_X86SIM_RING`).
//!   - Input injection: writes line commands to `simhid.sock` (`--hid-sock` / `ONIX_X86SIM_HID_SOCK`).
//!   - App operations: delegates out-of-process to `agent-sim` or `x86sim` discovered on PATH
//!     or configured via explicit runtime path.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{Ordering, fence};
use std::time::Duration;

use serde_json::{Value, json};

use crate::ctl::codec::{encode_bgra, infer_image_format, write_image_bytes};
use crate::ctl::{
    BackendError, BackendOptions, DeviceBackend, clamp01, host_platform_info, is_executable_path,
    is_readable_file, is_unix_socket, parse_int_auto, which_bin,
};

pub const SFBR_MAGIC: &[u8; 4] = b"SFBR";
pub const SFBR_HEADER_SIZE: usize = 4096;
pub const SFBR_WANT_VERSION: u32 = 3;
pub const SFBR_WANT_HORIZON_NS: u64 = 3_000_000_000;

pub const SFBR_OFF_VERSION: usize = 4;
pub const SFBR_OFF_SLOTS: usize = 8;
pub const SFBR_OFF_SLOT_BYTES: usize = 12;
pub const SFBR_OFF_SEQ: usize = 32;
pub const SFBR_OFF_LATEST: usize = 40;
pub const SFBR_OFF_WANT_NS: usize = 48;
pub const SFBR_OFF_SLOT_DESCS: usize = 64;
pub const SFBR_SLOT_DESC_SIZE: usize = 32;

pub const EDGE_MARGIN: f64 = 0.04;
pub const HID_LEFT_SHIFT: u32 = 225;

fn edge_name(x: f64, y: f64) -> &'static str {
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

fn is_simhid_button(name: &str) -> bool {
    matches!(name, "home" | "lock" | "volup" | "voldown")
}

fn key_name_to_hid(name: &str) -> Option<u32> {
    let code = match name {
        "return" | "enter" => 0x28,
        "escape" | "esc" => 0x29,
        "backspace" | "delete" => 0x2A,
        "tab" => 0x2B,
        "space" | "spc" => 0x2C,
        "capslock" => 0x39,
        "f1" => 0x3A,
        "f2" => 0x3B,
        "f3" => 0x3C,
        "f4" => 0x3D,
        "f5" => 0x3E,
        "f6" => 0x3F,
        "f7" => 0x40,
        "f8" => 0x41,
        "f9" => 0x42,
        "f10" => 0x43,
        "f11" => 0x44,
        "f12" => 0x45,
        "pageup" => 0x4B,
        "forwarddelete" => 0x4C,
        "end" => 0x4D,
        "pagedown" => 0x4E,
        "right" => 0x4F,
        "left" => 0x50,
        "down" => 0x51,
        "up" => 0x52,
        "lctrl" => 0xE0,
        "lshift" => 0xE1,
        "lalt" => 0xE2,
        "lmeta" => 0xE3,
        "rctrl" => 0xE4,
        "rshift" => 0xE5,
        "ralt" => 0xE6,
        "rmeta" => 0xE7,
        "0" => 0x27,
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_lowercase() {
                0x04 + u32::from(b - b'a')
            } else if matches!(b, b'1'..=b'9') {
                0x1E + u32::from(b - b'1')
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(code)
}

fn ascii_to_hid(ch: char) -> Option<(u32, bool)> {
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
        '1'..='9' => Some((0x1E + u32::from(ch as u8 - b'1'), false)),
        'a'..='z' => Some((0x04 + u32::from(ch as u8 - b'a'), false)),
        'A'..='Z' => Some((0x04 + u32::from(ch as u8 - b'A'), true)),
        _ => None,
    }
}

fn is_valid_sfbr_ring(path: &str) -> bool {
    if !is_readable_file(Some(path)) {
        return false;
    }
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() < SFBR_HEADER_SIZE as u64 {
        return false;
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && &magic == SFBR_MAGIC
}

fn read_u32_le(s: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([s[off], s[off + 1], s[off + 2], s[off + 3]])
}

fn read_u64_le(s: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        s[off],
        s[off + 1],
        s[off + 2],
        s[off + 3],
        s[off + 4],
        s[off + 5],
        s[off + 6],
        s[off + 7],
    ])
}

struct MmapGuard {
    ptr: *mut libc::c_void,
    len: usize,
}

impl Drop for MmapGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                libc::munmap(self.ptr, self.len);
            }
        }
    }
}

/// Read the latest consistent BGRA8888 frame from a `simfb` v3 SFBR ring.
pub fn read_sfbr_latest(path: &str) -> Result<(u64, u32, u32, Vec<u8>), BackendError> {
    let meta = fs::metadata(path).map_err(|e| {
        BackendError::new(
            "x86sim",
            format!("SFBR ring not found at {path}: {e}"),
            "sfbr_missing",
        )
    })?;
    if meta.len() < SFBR_HEADER_SIZE as u64 {
        return Err(BackendError::new(
            "x86sim",
            format!(
                "SFBR ring truncated ({} < {SFBR_HEADER_SIZE}): {path}",
                meta.len()
            ),
            "sfbr_invalid",
        ));
    }

    let size = usize::try_from(meta.len()).map_err(|_| {
        BackendError::new(
            "x86sim",
            format!("SFBR ring size overflow: {path}"),
            "sfbr_invalid",
        )
    })?;

    let ro_file = File::open(path).map_err(|e| {
        BackendError::new(
            "x86sim",
            format!("Failed opening SFBR ring {path}: {e}"),
            "sfbr_missing",
        )
    })?;

    let mapped = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ,
            libc::MAP_SHARED,
            ro_file.as_raw_fd(),
            0,
        )
    };
    if mapped == libc::MAP_FAILED {
        return Err(BackendError::new(
            "x86sim",
            format!("Failed mmap on SFBR ring {path}"),
            "sfbr_invalid",
        ));
    }
    let _guard = MmapGuard {
        ptr: mapped,
        len: size,
    };
    let mm = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), size) };

    if &mm[0..4] != SFBR_MAGIC {
        return Err(BackendError::new(
            "x86sim",
            format!("Invalid SFBR magic in {path}: {:?}", &mm[0..4]),
            "sfbr_invalid",
        ));
    }

    let version = read_u32_le(mm, SFBR_OFF_VERSION);
    let slots = read_u32_le(mm, SFBR_OFF_SLOTS);
    let slot_bytes = read_u32_le(mm, SFBR_OFF_SLOT_BYTES) as usize;

    if version >= SFBR_WANT_VERSION
        && let Ok(rw_file) = OpenOptions::new().write(true).open(path)
    {
        let until_ns = onix_darwin_core::time::now_realtime_ns()
            .saturating_add(SFBR_WANT_HORIZON_NS);
        let raw = until_ns.to_le_bytes();
        unsafe {
            let _ = libc::pwrite(
                rw_file.as_raw_fd(),
                raw.as_ptr().cast::<libc::c_void>(),
                raw.len(),
                SFBR_OFF_WANT_NS as libc::off_t,
            );
        }
    }

    if slots == 0 || slot_bytes == 0 {
        return Err(BackendError::new(
            "x86sim",
            format!("SFBR ring has zero slots or slot_bytes: {path}"),
            "sfbr_invalid",
        ));
    }

    for _ in 0..4 {
        let seq = read_u64_le(mm, SFBR_OFF_SEQ);
        let latest = read_u32_le(mm, SFBR_OFF_LATEST);
        if seq == 0 || latest >= slots {
            return Err(BackendError::new(
                "x86sim",
                format!("SFBR ring has no published frames yet (seq={seq}): {path}"),
                "sfbr_empty",
            ));
        }

        let desc_off = SFBR_OFF_SLOT_DESCS + SFBR_SLOT_DESC_SIZE * (latest as usize);
        if desc_off + SFBR_SLOT_DESC_SIZE > SFBR_HEADER_SIZE {
            return Err(BackendError::new(
                "x86sim",
                "SFBR slot descriptor out of header bounds",
                "sfbr_invalid",
            ));
        }

        let sseq = read_u64_le(mm, desc_off);
        let width = read_u32_le(mm, desc_off + 16);
        let height = read_u32_le(mm, desc_off + 20);
        let stride = read_u32_le(mm, desc_off + 24) as usize;
        fence(Ordering::Acquire);

        let Some(tight_stride) = (width as usize).checked_mul(4) else {
            continue;
        };
        let Some(stride_total) = stride.checked_mul(height as usize) else {
            continue;
        };
        let Some(slot_off) = (latest as usize).checked_mul(slot_bytes) else {
            continue;
        };
        let Some(base) = SFBR_HEADER_SIZE.checked_add(slot_off) else {
            continue;
        };
        let Some(end) = base.checked_add(stride_total) else {
            continue;
        };

        if sseq == 0
            || width == 0
            || height == 0
            || stride < tight_stride
            || stride_total > slot_bytes
            || end > mm.len()
        {
            continue;
        }

        let bgra = if stride == tight_stride {
            mm[base..base + tight_stride * (height as usize)].to_vec()
        } else {
            let mut out = vec![0u8; tight_stride * (height as usize)];
            for y in 0..(height as usize) {
                let src = base + y * stride;
                let dst = y * tight_stride;
                out[dst..dst + tight_stride].copy_from_slice(&mm[src..src + tight_stride]);
            }
            out
        };

        fence(Ordering::Acquire);
        let after_sseq = read_u64_le(mm, desc_off);
        if after_sseq == sseq {
            return Ok((sseq, width, height, bgra));
        }
    }

    Err(BackendError::new(
        "x86sim",
        format!("Could not read consistent frame from SFBR ring {path}"),
        "sfbr_torn",
    ))
}

#[derive(Debug, Clone)]
pub struct X86SimBackend {
    pub ring_path: String,
    pub hid_sock: String,
    pub agent_sim_bin: Option<String>,
    pub x86sim_bin: Option<String>,
    pub timeout: Duration,
    explicit: bool,
}

impl X86SimBackend {
    pub const DISPLAY_NAME: &'static str = "x86Sim (Darling + dynarmic iOS Simulator)";
    pub const ISOLATION_BOUNDARY: &'static str = "out_of_process_ipc:sfbr_shm+simhid_unix+cli";

    #[must_use]
    pub fn from_options(opts: &BackendOptions) -> Self {
        let xdg_rt = env::var("XDG_RUNTIME_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut default_ring = "/dev/shm/x86sim-fb".to_string();
        if let Some(ref rt) = xdg_rt {
            let cand = Path::new(rt).join("x86sim-simfb.ring");
            if cand.exists() {
                default_ring = cand.to_string_lossy().into_owned();
            }
        }
        let default_hid = match &xdg_rt {
            Some(rt) => Path::new(rt)
                .join("simhid.sock")
                .to_string_lossy()
                .into_owned(),
            None => "/tmp/simhid.sock".to_string(),
        };

        let env_ring = env::var("ONIX_X86SIM_RING").ok().filter(|s| !s.is_empty());
        let env_hid = env::var("ONIX_X86SIM_HID_SOCK")
            .ok()
            .filter(|s| !s.is_empty());
        let env_agent = env::var("ONIX_AGENT_SIM_BIN")
            .ok()
            .filter(|s| !s.is_empty());
        let env_cli = env::var("ONIX_X86SIM_CLI").ok().filter(|s| !s.is_empty());

        let explicit = opts.ring.is_some()
            || opts.hid_sock.is_some()
            || opts.agent_sim_bin.is_some()
            || opts.x86sim_bin.is_some()
            || env_ring.is_some()
            || env_hid.is_some()
            || env_agent.is_some()
            || env_cli.is_some();

        let ring_path = opts
            .ring
            .clone()
            .or(env_ring)
            .unwrap_or(default_ring);
        let hid_sock = opts
            .hid_sock
            .clone()
            .or(env_hid)
            .unwrap_or(default_hid);
        let agent_sim_bin = opts
            .agent_sim_bin
            .clone()
            .or(env_agent)
            .or_else(|| which_bin("agent-sim"));
        let x86sim_bin = opts
            .x86sim_bin
            .clone()
            .or(env_cli)
            .or_else(|| which_bin("x86sim"));

        Self {
            ring_path,
            hid_sock,
            agent_sim_bin,
            x86sim_bin,
            timeout: Duration::from_secs(15),
            explicit,
        }
    }

    fn active_cli(&self) -> Option<(&'static str, &str)> {
        if let Some(ref p) = self.agent_sim_bin
            && is_executable_path(p)
        {
            return Some(("agent-sim", p.as_str()));
        }
        if let Some(ref p) = self.x86sim_bin
            && is_executable_path(p)
        {
            return Some(("x86sim", p.as_str()));
        }
        None
    }

    fn send_simhid_lines(&self, lines: &[String]) -> Result<usize, BackendError> {
        if !is_unix_socket(Some(&self.hid_sock)) {
            return Err(BackendError::new(
                "x86sim",
                format!("simhid.sock not reachable at {}", self.hid_sock),
                "simhid_unavailable",
            ));
        }
        let mut payload = String::new();
        for line in lines {
            payload.push_str(line);
            payload.push('\n');
        }
        let target = fs::canonicalize(&self.hid_sock)
            .unwrap_or_else(|_| Path::new(&self.hid_sock).to_path_buf());
        let mut stream = UnixStream::connect(&target).map_err(|e| {
            BackendError::new(
                "x86sim",
                format!("Failed writing to simhid.sock ({}): {e}", self.hid_sock),
                "simhid_io",
            )
        })?;
        let _ = stream.set_write_timeout(Some(self.timeout));
        stream.write_all(payload.as_bytes()).map_err(|e| {
            BackendError::new(
                "x86sim",
                format!("Failed writing to simhid.sock ({}): {e}", self.hid_sock),
                "simhid_io",
            )
        })?;
        Ok(lines.len())
    }
}

impl DeviceBackend for X86SimBackend {
    fn name(&self) -> &'static str {
        "x86sim"
    }

    fn capabilities(&self) -> Value {
        let cli_kind = self.active_cli().map(|(k, _)| k);
        json!({
            "backend": "x86sim",
            "display_name": Self::DISPLAY_NAME,
            "isolation_boundary": Self::ISOLATION_BOUNDARY,
            "supported_hosts": ["x86_64-linux"],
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
            "byo_assets_required": true,
            "cli_driver": cli_kind,
            "protocol": "sfbr-v3+simhid",
        })
    }

    fn probe(&self) -> Value {
        let (os_name, arch) = host_platform_info();
        let arch_supported = os_name == "linux" && arch == "x86_64";
        let ring_live = is_valid_sfbr_ring(&self.ring_path);
        let hid_live = is_unix_socket(Some(&self.hid_sock));
        let cli = self.active_cli();
        let cli_kind = cli.map(|(k, _)| k);
        let cli_available = cli.is_some();

        let ready = ring_live || hid_live;
        let available = ready || (cli_available && (arch_supported || self.explicit));

        let reason = if ready {
            let mut parts: Vec<String> = Vec::new();
            if ring_live {
                parts.push(format!("SFBR ring at {}", self.ring_path));
            }
            if hid_live {
                parts.push(format!("simhid socket at {}", self.hid_sock));
            }
            if let Some(k) = cli_kind {
                parts.push(format!("{k} CLI"));
            }
            format!("Live x86sim endpoints detected: {}", parts.join(", "))
        } else if available {
            let k = cli_kind.unwrap_or("x86sim");
            format!("{k} CLI available on host ({os_name}/{arch}); no live SFBR/simhid endpoint yet")
        } else if !arch_supported && !self.explicit {
            format!("Host {os_name}/{arch} is not x86_64-linux (x86sim requires x86_64-linux)")
        } else {
            "Neither live SFBR/simhid endpoints nor agent-sim/x86sim CLI found".to_string()
        };

        json!({
            "backend": "x86sim",
            "display_name": Self::DISPLAY_NAME,
            "ready": ready,
            "available": available,
            "reason": reason,
            "host_os": os_name,
            "host_arch": arch,
            "endpoints": {
                "ring_path": self.ring_path,
                "ring_live": ring_live,
                "hid_sock": self.hid_sock,
                "hid_live": hid_live,
                "agent_sim_bin": self.agent_sim_bin,
                "x86sim_bin": self.x86sim_bin,
            },
            "capabilities": self.capabilities(),
            "license_isolation": "GPL-3.0-or-later x86sim isolated out-of-process via SFBR shm, simhid.sock, and CLI",
        })
    }

    fn screenshot(&self, out_path: &str, fmt: Option<&str>) -> Result<Value, BackendError> {
        let target_fmt = infer_image_format(Some(out_path), fmt);
        let (seq, width, height, bgra) = read_sfbr_latest(&self.ring_path)?;
        let payload = encode_bgra(width, height, &bgra, &target_fmt)
            .map_err(|e| BackendError::new("x86sim", e, "encode_error"))?;
        let mut meta = write_image_bytes(out_path, width, height, &payload, &target_fmt)
            .map_err(|e| BackendError::new("x86sim", e, "io_error"))?;
        meta.insert("ok".to_string(), json!(true));
        meta.insert("backend".to_string(), json!("x86sim"));
        meta.insert("sfbr_seq".to_string(), json!(seq));
        meta.insert("ring_path".to_string(), json!(self.ring_path));
        Ok(Value::Object(meta))
    }

    fn input_tap(&self, x: f64, y: f64, button: i32) -> Result<Value, BackendError> {
        let nx = clamp01(x);
        let ny = clamp01(y);
        let lines = match button {
            2 => vec!["button home down".to_string(), "button home up".to_string()],
            3 => vec!["button lock down".to_string(), "button lock up".to_string()],
            _ => vec![
                format!("touch down {nx:.5} {ny:.5} {}", edge_name(nx, ny)),
                format!("touch up {nx:.5} {ny:.5}"),
            ],
        };
        let sent = self.send_simhid_lines(&lines)?;
        Ok(json!({
            "ok": true,
            "backend": "x86sim",
            "action": "tap",
            "x": nx,
            "y": ny,
            "button": button,
            "commands_sent": sent,
            "commands": lines,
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
        let sx = clamp01(x1);
        let sy = clamp01(y1);
        let ex = clamp01(x2);
        let ey = clamp01(y2);
        let nsteps = steps.max(1);
        let mut lines = vec![format!("touch down {sx:.5} {sy:.5} {}", edge_name(sx, sy))];
        for i in 1..=nsteps {
            let frac = f64::from(i) / f64::from(nsteps);
            let cx = sx + (ex - sx) * frac;
            let cy = sy + (ey - sy) * frac;
            lines.push(format!("touch move {cx:.5} {cy:.5}"));
        }
        lines.push(format!("touch up {ex:.5} {ey:.5}"));
        let sent = self.send_simhid_lines(&lines)?;
        Ok(json!({
            "ok": true,
            "backend": "x86sim",
            "action": "swipe",
            "x1": sx,
            "y1": sy,
            "x2": ex,
            "y2": ey,
            "duration_ms": duration_ms,
            "steps": nsteps,
            "commands_sent": sent,
        }))
    }

    fn input_text(&self, text: &str) -> Result<Value, BackendError> {
        let mut lines: Vec<String> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        for ch in text.chars() {
            if let Some((usage, shift)) = ascii_to_hid(ch) {
                if shift {
                    lines.push(format!("key down {HID_LEFT_SHIFT}"));
                }
                lines.push(format!("key down {usage}"));
                lines.push(format!("key up {usage}"));
                if shift {
                    lines.push(format!("key up {HID_LEFT_SHIFT}"));
                }
            } else {
                skipped.push(ch.to_string());
            }
        }
        if lines.is_empty() {
            return Err(BackendError::new(
                "x86sim",
                "No mappable ASCII characters in text input",
                "invalid_input",
            ));
        }
        let sent = self.send_simhid_lines(&lines)?;
        Ok(json!({
            "ok": true,
            "backend": "x86sim",
            "action": "text",
            "length": text.chars().count(),
            "skipped": skipped,
            "commands_sent": sent,
        }))
    }

    fn input_key(&self, key: &str, action: &str) -> Result<Value, BackendError> {
        let norm = key.trim().to_ascii_lowercase();
        let act = action.trim().to_ascii_lowercase();
        let phases: &[&str] = match act.as_str() {
            "press" => &["down", "up"],
            "down" => &["down"],
            "up" => &["up"],
            _ => {
                return Err(BackendError::new(
                    "x86sim",
                    format!("Invalid key action '{action}' (expected press, down, or up)"),
                    "invalid_input",
                ));
            }
        };

        let mut lines: Vec<String> = Vec::new();
        if is_simhid_button(&norm) {
            for ph in phases {
                lines.push(format!("button {norm} {ph}"));
            }
        } else {
            let usage = key_name_to_hid(&norm).or_else(|| {
                parse_int_auto(&norm).and_then(|v| u32::try_from(v).ok())
            });
            let Some(u) = usage else {
                return Err(BackendError::new(
                    "x86sim",
                    format!("Unknown x86sim key '{key}'"),
                    "invalid_input",
                ));
            };
            for ph in phases {
                lines.push(format!("key {ph} {u}"));
            }
        }

        let sent = self.send_simhid_lines(&lines)?;
        Ok(json!({
            "ok": true,
            "backend": "x86sim",
            "action": "key",
            "key": norm,
            "key_action": act,
            "commands_sent": sent,
            "commands": lines,
        }))
    }

    fn list_apps(&self, ios_only: bool) -> Result<Value, BackendError> {
        let Some((cli_kind, cli_path)) = self.active_cli() else {
            return Err(BackendError::new(
                "x86sim",
                "Neither agent-sim nor x86sim CLI found on PATH (pass --agent-sim-bin or --x86sim-bin)",
                "cli_unavailable",
            ));
        };
        let out = Command::new(cli_path)
            .args(["apps", "list", "--json"])
            .output()
            .map_err(|e| {
                BackendError::new(
                    "x86sim",
                    format!("Failed invoking subprocess '{cli_path}': {e}"),
                    "subprocess_error",
                )
            })?;
        if !out.status.success() {
            let rc = out.status.code().unwrap_or(-1);
            let msg = if !out.stderr.is_empty() {
                String::from_utf8_lossy(&out.stderr).trim().to_string()
            } else {
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            };
            return Err(BackendError::new(
                "x86sim",
                format!("{cli_kind} apps list exited {rc}: {msg}"),
                "cli_failed",
            ));
        }

        let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let mut apps: Vec<Value> = Vec::new();
        if !raw.is_empty() {
            match serde_json::from_str::<Value>(&raw) {
                Ok(Value::Array(arr)) => {
                    for a in arr {
                        if a.is_object() {
                            apps.push(a);
                        } else {
                            apps.push(json!({"bundle_id": a.to_string()}));
                        }
                    }
                }
                Ok(Value::Object(ref obj)) if obj.get("apps").is_some_and(Value::is_array) => {
                    if let Some(arr) = obj.get("apps").and_then(Value::as_array) {
                        for a in arr {
                            if a.is_object() {
                                apps.push(a.clone());
                            } else {
                                apps.push(json!({"bundle_id": a.to_string()}));
                            }
                        }
                    }
                }
                Ok(parsed) => {
                    apps.push(json!({"raw": parsed}));
                }
                Err(_) => {
                    for ln in raw.lines() {
                        let t = ln.trim();
                        if !t.is_empty() {
                            apps.push(json!({"bundle_id": t}));
                        }
                    }
                }
            }
        }

        let count = apps.len();
        Ok(json!({
            "ok": true,
            "backend": "x86sim",
            "driver": cli_kind,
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
        let Some((cli_kind, cli_path)) = self.active_cli() else {
            return Err(BackendError::new(
                "x86sim",
                "Neither agent-sim nor x86sim CLI found on PATH (pass --agent-sim-bin or --x86sim-bin)",
                "cli_unavailable",
            ));
        };
        let mut cmd = Command::new(cli_path);
        cmd.args(["apps", "launch", bundle_id]);
        if let Some(ap) = app_path {
            cmd.args(["--app", ap]);
        }
        if let Some(extra) = args
            && !extra.is_empty()
        {
            cmd.arg("--");
            cmd.args(extra);
        }
        let out = cmd.output().map_err(|e| {
            BackendError::new(
                "x86sim",
                format!("Failed invoking subprocess '{cli_path}': {e}"),
                "subprocess_error",
            )
        })?;
        if !out.status.success() {
            let rc = out.status.code().unwrap_or(-1);
            let msg = if !out.stderr.is_empty() {
                String::from_utf8_lossy(&out.stderr).trim().to_string()
            } else {
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            };
            return Err(BackendError::new(
                "x86sim",
                format!("{cli_kind} apps launch exited {rc}: {msg}"),
                "cli_failed",
            ));
        }

        let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let result_payload = if raw.is_empty() {
            Value::String(String::new())
        } else {
            serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw))
        };

        Ok(json!({
            "ok": true,
            "backend": "x86sim",
            "driver": cli_kind,
            "bundle_id": bundle_id,
            "launched": true,
            "result": result_payload,
        }))
    }
}
