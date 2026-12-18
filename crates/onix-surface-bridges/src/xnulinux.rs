// SPDX-License-Identifier: Apache-2.0

//! `onix-xnulinux-surface-bridge` — Approach 1 ("Waydroid for iOS") surface & HID
//! bridge connecting xnu.ko `fb_dump` / `input_in` to the `onix-ios-window-v1`
//! wire protocol (`MSG_FRAME_BGRA`, `MSG_META_JSON`, `MSG_FRAME_DMABUF_FD`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use onix_darwin_core::proto::MsgType;
use serde_json::{Value, json};

use crate::keymaps::{
    ABS_X, ABS_Y, EV_ABS, EV_KEY, EV_REL, EV_SYN, KEY_LEFTSHIFT, REL_WHEEL, SYN_REPORT,
    ascii_to_evdev, button_to_evdev, kvk_to_evdev,
};
use crate::{
    BoundUnixListener, ParseOutcome, SessionWriter, StopSignal, clamp_int, ensure_parent_dir,
    install_signal_handlers, is_disconnect_err, json_as_f64, json_as_i64, pack_frame, pack_meta,
    signal_stop_requested, split_long_opt,
};

/// Maximum accepted framebuffer width/height (prevents `width * 4` and allocation overflows).
pub const MAX_FB_DIM: u32 = 16_384;

/// Minimum interval between repeated `fb_dump_missing` warnings during one missing stretch.
const FB_MISSING_WARN_INTERVAL: Duration = Duration::from_secs(5);

/// 8-byte little-endian Linux evdev record (`<HHi`) expected by `kexts/XnuInput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvdevRecord {
    pub ev_type: u16,
    pub code: u16,
    pub value: i32,
}

impl EvdevRecord {
    #[must_use]
    pub const fn new(ev_type: u16, code: u16, value: i32) -> Self {
        Self {
            ev_type,
            code,
            value,
        }
    }

    #[must_use]
    pub fn encode(&self) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[0..2].copy_from_slice(&self.ev_type.to_le_bytes());
        out[2..4].copy_from_slice(&self.code.to_le_bytes());
        out[4..8].copy_from_slice(&self.value.to_le_bytes());
        out
    }

    #[must_use]
    pub fn decode(raw: &[u8; 8]) -> Self {
        Self {
            ev_type: u16::from_le_bytes([raw[0], raw[1]]),
            code: u16::from_le_bytes([raw[2], raw[3]]),
            value: i32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
        }
    }
}

/// Single-window crop rectangle within the framebuffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl CropRect {
    #[must_use]
    pub fn to_json(self) -> Value {
        json!([self.x, self.y, self.w, self.h])
    }
}

/// Parse `--crop X,Y,W,H` and validate bounds against `fb_w x fb_h`.
pub fn parse_crop(spec: &str, fb_w: u32, fb_h: u32) -> Result<CropRect, String> {
    let parts: Vec<i64> = spec
        .split(',')
        .map(|p| {
            p.trim()
                .parse::<i64>()
                .map_err(|_| format!("invalid integer in --crop: {p:?}"))
        })
        .collect::<Result<_, _>>()?;
    if parts.len() != 4 {
        return Err("--crop must be X,Y,W,H".to_string());
    }
    let (cx, cy, cw, ch) = (parts[0], parts[1], parts[2], parts[3]);
    if cx < 0
        || cy < 0
        || cw <= 0
        || ch <= 0
        || cx + cw > i64::from(fb_w)
        || cy + ch > i64::from(fb_h)
    {
        return Err(format!("--crop {parts:?} out of bounds for {fb_w}x{fb_h}"));
    }
    Ok(CropRect {
        x: cx as u32,
        y: cy as u32,
        w: cw as u32,
        h: ch as u32,
    })
}

/// Fast deterministic animated BGRA8888 test pattern (exact match to xnu.ko `fb_dump` layout).
#[must_use]
pub fn make_synthetic_bgra(width: u32, height: u32, frame_idx: u64) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let stride = w * 4;
    let shift = ((frame_idx.wrapping_mul(7)) & 0xFF) as u8;

    let mut row = vec![0u8; stride];
    for x in 0..w {
        let b = ((x as u64).wrapping_add(u64::from(shift)) & 0xFF) as u8;
        let g = (((x as u64).wrapping_mul(2) ^ u64::from(shift)) & 0xFF) as u8;
        let r = 255u8.wrapping_sub(b);
        let off = x * 4;
        row[off] = b;
        row[off + 1] = g;
        row[off + 2] = r;
        row[off + 3] = 0xFF;
    }

    let mut bar_row = vec![0u8; stride];
    for x in 0..w {
        let off = x * 4;
        bar_row[off] = 0x20;
        bar_row[off + 1] = 0xE0;
        bar_row[off + 2] = 0xFF;
        bar_row[off + 3] = 0xFF;
    }

    let bar = ((frame_idx.wrapping_mul(9)) % (h.max(1) as u64)) as usize;
    let mut out = vec![0u8; stride * h];
    for y in 0..h {
        let dst = &mut out[y * stride..(y + 1) * stride];
        if y.abs_diff(bar) < 4 {
            dst.copy_from_slice(&bar_row);
        } else {
            dst.copy_from_slice(&row);
        }
    }
    out
}

/// Slice a crop rectangle from a tightly packed BGRA8888 framebuffer.
#[must_use]
pub fn crop_bgra(raw: &[u8], fb_w: u32, fb_h: u32, crop: CropRect) -> Vec<u8> {
    let src_stride = (fb_w as usize) * 4;
    let dst_stride = (crop.w as usize) * 4;
    let mut out = vec![0u8; dst_stride * (crop.h as usize)];
    for row_idx in 0..(crop.h as usize) {
        let sy = (crop.y as usize) + row_idx;
        if sy < (fb_h as usize) {
            let s_off = sy * src_stride + (crop.x as usize) * 4;
            let d_off = row_idx * dst_stride;
            if s_off < raw.len() {
                let avail = (raw.len() - s_off).min(dst_stride);
                out[d_off..d_off + avail].copy_from_slice(&raw[s_off..s_off + avail]);
            }
        }
    }
    out
}

/// Translates `onix-ios-window-v1` NDJSON events into xnu.ko `input_in` 8-byte evdev records.
pub struct XnuInputSink {
    fb_w: u32,
    fb_h: u32,
    crop: Option<CropRect>,
    inner: Mutex<XnuInputSinkState>,
}

struct XnuInputSinkState {
    input_file: Option<File>,
    log_file: Option<File>,
    events_received: u64,
    evdev_records_written: u64,
}

impl XnuInputSink {
    pub fn open(
        input_path: Option<&Path>,
        fb_w: u32,
        fb_h: u32,
        crop: Option<CropRect>,
        log_path: Option<&Path>,
    ) -> io::Result<Self> {
        let input_file = match input_path {
            Some(p) => {
                ensure_parent_dir(p)?;
                Some(OpenOptions::new().create(true).append(true).open(p)?)
            }
            None => None,
        };
        let log_file = match log_path {
            Some(p) => {
                ensure_parent_dir(p)?;
                Some(OpenOptions::new().create(true).append(true).open(p)?)
            }
            None => None,
        };
        Ok(Self {
            fb_w: fb_w.max(1),
            fb_h: fb_h.max(1),
            crop,
            inner: Mutex::new(XnuInputSinkState {
                input_file,
                log_file,
                events_received: 0,
                evdev_records_written: 0,
            }),
        })
    }

    #[must_use]
    pub fn norm_to_abs(&self, nx: f64, ny: f64) -> (i32, i32) {
        let nx = if nx.is_finite() {
            nx.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let ny = if ny.is_finite() {
            ny.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (fx, fy) = if let Some(c) = self.crop {
            let px = f64::from(c.x) + nx * f64::from(c.w.saturating_sub(1));
            let py = f64::from(c.y) + ny * f64::from(c.h.saturating_sub(1));
            (
                px / f64::from(self.fb_w.saturating_sub(1).max(1)),
                py / f64::from(self.fb_h.saturating_sub(1).max(1)),
            )
        } else {
            (nx, ny)
        };
        (
            clamp_int(fx * 32767.0, 0, 32767),
            clamp_int(fy * 32767.0, 0, 32767),
        )
    }

    /// Translate one NDJSON event to evdev records without performing I/O.
    /// Returns `None` when the event is `"quit"`.
    #[must_use]
    pub fn translate_event(&self, ev: &Value) -> Option<Vec<EvdevRecord>> {
        let etype = ev.get("type").and_then(Value::as_str).unwrap_or("");
        if etype == "quit" {
            return None;
        }
        let mut recs = Vec::new();
        match etype {
            "mouse_move" => {
                let x = ev.get("x").and_then(json_as_f64).unwrap_or(0.0);
                let y = ev.get("y").and_then(json_as_f64).unwrap_or(0.0);
                let (ax, ay) = self.norm_to_abs(x, y);
                recs.push(EvdevRecord::new(EV_ABS, ABS_X, ax));
                recs.push(EvdevRecord::new(EV_ABS, ABS_Y, ay));
                recs.push(EvdevRecord::new(EV_SYN, SYN_REPORT, 0));
            }
            "mouse_down" | "mouse_up" => {
                if let (Some(xv), Some(yv)) = (ev.get("x"), ev.get("y")) {
                    let (ax, ay) = self.norm_to_abs(
                        json_as_f64(xv).unwrap_or(0.0),
                        json_as_f64(yv).unwrap_or(0.0),
                    );
                    recs.push(EvdevRecord::new(EV_ABS, ABS_X, ax));
                    recs.push(EvdevRecord::new(EV_ABS, ABS_Y, ay));
                }
                let btn = button_to_evdev(ev.get("button").and_then(json_as_i64).unwrap_or(1));
                let val = i32::from(etype == "mouse_down");
                recs.push(EvdevRecord::new(EV_KEY, btn, val));
                recs.push(EvdevRecord::new(EV_SYN, SYN_REPORT, 0));
            }
            "scroll" => {
                if let (Some(xv), Some(yv)) = (ev.get("x"), ev.get("y")) {
                    let (ax, ay) = self.norm_to_abs(
                        json_as_f64(xv).unwrap_or(0.0),
                        json_as_f64(yv).unwrap_or(0.0),
                    );
                    recs.push(EvdevRecord::new(EV_ABS, ABS_X, ax));
                    recs.push(EvdevRecord::new(EV_ABS, ABS_Y, ay));
                }
                let dy = ev.get("dy").and_then(json_as_f64).unwrap_or(0.0);
                let mut notches = clamp_int(dy, -127, 127);
                if notches == 0 && dy != 0.0 {
                    notches = if dy > 0.0 { 1 } else { -1 };
                }
                if notches != 0 {
                    recs.push(EvdevRecord::new(EV_REL, REL_WHEEL, notches));
                }
                recs.push(EvdevRecord::new(EV_SYN, SYN_REPORT, 0));
            }
            "key_down" | "key_up" => {
                let down = i32::from(etype == "key_down");
                let kvk = ev.get("keycode").and_then(json_as_i64).unwrap_or(-1);
                if let Some(code) = kvk_to_evdev(kvk) {
                    recs.push(EvdevRecord::new(EV_KEY, code, down));
                    recs.push(EvdevRecord::new(EV_SYN, SYN_REPORT, 0));
                }
            }
            "text" => {
                let text = match ev.get("text") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) | None => String::new(),
                    Some(other) => other.to_string(),
                };
                for ch in text.chars() {
                    if let Some((shifted, code)) = ascii_to_evdev(ch) {
                        if shifted {
                            recs.push(EvdevRecord::new(EV_KEY, KEY_LEFTSHIFT, 1));
                            recs.push(EvdevRecord::new(EV_KEY, code, 1));
                            recs.push(EvdevRecord::new(EV_SYN, SYN_REPORT, 0));
                            recs.push(EvdevRecord::new(EV_KEY, code, 0));
                            recs.push(EvdevRecord::new(EV_KEY, KEY_LEFTSHIFT, 0));
                            recs.push(EvdevRecord::new(EV_SYN, SYN_REPORT, 0));
                        } else {
                            recs.push(EvdevRecord::new(EV_KEY, code, 1));
                            recs.push(EvdevRecord::new(EV_SYN, SYN_REPORT, 0));
                            recs.push(EvdevRecord::new(EV_KEY, code, 0));
                            recs.push(EvdevRecord::new(EV_SYN, SYN_REPORT, 0));
                        }
                    }
                }
            }
            "resize" => {}
            _ => {}
        }
        Some(recs)
    }

    /// Process one JSON event. Returns `false` if client requested `quit`.
    pub fn handle_event(&self, ev: &Value) -> bool {
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.events_received += 1;
            if let Some(ref mut log_fp) = guard.log_file
                && let Ok(line) = serde_json::to_string(ev)
            {
                let _ = writeln!(log_fp, "{line}");
                let _ = log_fp.flush();
            }
        }

        let Some(recs) = self.translate_event(ev) else {
            return false;
        };

        if !recs.is_empty() {
            let mut buf = Vec::with_capacity(recs.len() * 8);
            for r in &recs {
                buf.extend_from_slice(&r.encode());
            }
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut f) = guard.input_file
                && f.write_all(&buf).is_ok()
            {
                guard.evdev_records_written += recs.len() as u64;
            }
        }
        true
    }

    #[must_use]
    pub fn counts(&self) -> (u64, u64) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (guard.events_received, guard.evdev_records_written)
    }

    pub fn close(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.input_file = None;
        guard.log_file = None;
    }
}

/// Frame producer reading xnu.ko `fb_dump` or synthesizing animated BGRA frames.
pub struct FrameProducer {
    fb_dump: String,
    synthetic_fb: bool,
    fb_w: u32,
    fb_h: u32,
    crop: Option<CropRect>,
    pub out_w: u32,
    pub out_h: u32,
    expected_fb_bytes: usize,
    frame_idx: u64,
}

impl FrameProducer {
    #[must_use]
    pub fn new(args: &XnulinuxArgs, crop: Option<CropRect>) -> Self {
        let out_w = crop.map_or(args.width, |c| c.w);
        let out_h = crop.map_or(args.height, |c| c.h);
        let expected_fb_bytes = (args.width as usize) * (args.height as usize) * 4;
        Self {
            fb_dump: args.fb_dump.clone(),
            synthetic_fb: args.synthetic_fb,
            fb_w: args.width,
            fb_h: args.height,
            crop,
            out_w,
            out_h,
            expected_fb_bytes,
            frame_idx: 0,
        }
    }

    pub fn next_frame(&mut self) -> io::Result<Vec<u8>> {
        let idx = self.frame_idx;
        self.frame_idx += 1;
        let raw = if self.synthetic_fb {
            let synthetic = make_synthetic_bgra(self.fb_w, self.fb_h, idx);
            if !self.fb_dump.is_empty() {
                let p = Path::new(&self.fb_dump);
                ensure_parent_dir(p)?;
                fs::write(p, &synthetic)?;
                read_fb_prefix(p, self.expected_fb_bytes)?
            } else {
                synthetic
            }
        } else {
            let mut buf = read_fb_prefix(Path::new(&self.fb_dump), self.expected_fb_bytes)?;
            if buf.len() < self.expected_fb_bytes {
                buf.resize(self.expected_fb_bytes, 0);
            }
            buf
        };
        if let Some(c) = self.crop {
            Ok(crop_bgra(&raw, self.fb_w, self.fb_h, c))
        } else {
            Ok(raw)
        }
    }
}

fn read_fb_prefix(path: &Path, max_bytes: usize) -> io::Result<Vec<u8>> {
    let f = File::open(path)?;
    let mut buf = Vec::with_capacity(max_bytes);
    f.take(max_bytes as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

/// Emit `MSG_FRAME_DMABUF_FD` (msg_type=4) over an `AF_UNIX` socket with a
/// `memfd` file descriptor attached via `SCM_RIGHTS`.
#[cfg(target_os = "linux")]
pub fn send_dmabuf_frame(sock_fd: RawFd, width: u32, height: u32, bgra: &[u8]) -> io::Result<()> {
    use std::ffi::CStr;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let name: &CStr = c"onix-xnulinux-scanout";
    let raw_mfd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw_mfd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mfd = unsafe { OwnedFd::from_raw_fd(raw_mfd) };

    crate::write_all_fd(mfd.as_raw_fd(), bgra, false)?;
    let seek_rc = unsafe { libc::lseek(mfd.as_raw_fd(), 0, libc::SEEK_SET) };
    if seek_rc < 0 {
        return Err(io::Error::last_os_error());
    }

    let meta_json = json!({
        "stride": u64::from(width) * 4,
        "format": "XR24",
        "offset": 0,
        "modifier": 0,
        "size": bgra.len(),
    });
    let meta_bytes = serde_json::to_vec(&meta_json).unwrap_or_else(|_| b"{}".to_vec());
    let pkt = pack_frame(MsgType::FrameDmabufFd, width, height, &meta_bytes);

    #[repr(C)]
    union CtrlBuf {
        buf: [u8; 64],
        _align: libc::cmsghdr,
    }
    let fd_size = std::mem::size_of::<RawFd>() as u32;
    let cmsg_space = unsafe { libc::CMSG_SPACE(fd_size) } as usize;
    let mut ctrl = CtrlBuf { buf: [0u8; 64] };

    let mut iov = libc::iovec {
        iov_base: pkt.as_ptr().cast_mut().cast::<libc::c_void>(),
        iov_len: pkt.len(),
    };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = unsafe { ctrl.buf.as_mut_ptr().cast::<libc::c_void>() };
    msg.msg_controllen = cmsg_space as _;

    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() {
            return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(fd_size) as _;
        let fd_val = mfd.as_raw_fd();
        std::ptr::copy_nonoverlapping(
            (&fd_val as *const RawFd).cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            std::mem::size_of::<RawFd>(),
        );
    }

    let sent = loop {
        let rc = unsafe { libc::sendmsg(sock_fd, &msg, libc::MSG_NOSIGNAL) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        break rc as usize;
    };

    if sent == 0 {
        return Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "sendmsg returned 0 for MSG_FRAME_DMABUF_FD",
        ));
    }
    if sent < pkt.len() {
        crate::write_all_fd(sock_fd, &pkt[sent..], true)?;
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn send_dmabuf_frame(_sock_fd: RawFd, _width: u32, _height: u32, _bgra: &[u8]) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "memfd_create / dmabuf SCM_RIGHTS requires Linux",
    ))
}

/// Parsed command-line arguments for `onix-xnulinux-surface-bridge`.
#[derive(Debug, Clone, PartialEq)]
pub struct XnulinuxArgs {
    pub socket: Option<PathBuf>,
    pub stdio: bool,
    pub fb_dump: String,
    pub input_in: Option<PathBuf>,
    pub input_log: Option<PathBuf>,
    pub width: u32,
    pub height: u32,
    pub crop: Option<String>,
    pub fps: f64,
    pub max_frames: i64,
    pub once: bool,
    pub synthetic_fb: bool,
    pub dmabuf_test: bool,
}

pub fn xnulinux_usage(prog: &str) -> String {
    format!(
        "usage: {prog} [-h] (--socket SOCKET | --stdio) [--fb-dump FB_DUMP] [--input-in INPUT_IN] [--input-log INPUT_LOG] [--width WIDTH] [--height HEIGHT] [--crop CROP] [--fps FPS] [--max-frames MAX_FRAMES] [--once] [--synthetic-fb] [--dmabuf-test]\n\
\n\
xnulinux fb_dump/XnuInput <-> onix-ios-window-v1 surface bridge\n\
\n\
options:\n\
  -h, --help            show this help message and exit\n\
  --socket SOCKET       Unix domain socket path to listen on\n\
  --stdio               Stream framed video to stdout and read JSON input from stdin\n\
  --fb-dump FB_DUMP     Path to xnu.ko raw BGRA fb_dump file (default: /var/tmp/xnu-fb)\n\
  --input-in INPUT_IN   Path to xnu.ko 8-byte evdev input_in file\n\
  --input-log INPUT_LOG Optional NDJSON log of received input events\n\
  --width WIDTH         xnu.ko framebuffer width (default: 1280)\n\
  --height HEIGHT       xnu.ko framebuffer height (default: 800)\n\
  --crop CROP           Optional single-window crop rect X,Y,W,H within framebuffer\n\
  --fps FPS             Target frame rate (default: 30.0)\n\
  --max-frames MAX_FRAMES\n\
                        Stop after N video frames (0 = unlimited)\n\
  --once                Exit after serving one Unix socket client\n\
  --synthetic-fb        Generate synthetic animated BGRA8888 frames (writes --fb-dump if set)\n\
  --dmabuf-test         Emit MSG_FRAME_DMABUF_FD via SCM_RIGHTS over Unix socket\n"
    )
}

pub fn parse_xnulinux_args<I, S>(prog: &str, args: I) -> Result<ParseOutcome<XnulinuxArgs>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    let mut out = XnulinuxArgs {
        socket: None,
        stdio: false,
        fb_dump: "/var/tmp/xnu-fb".to_string(),
        input_in: None,
        input_log: None,
        width: 1280,
        height: 800,
        crop: None,
        fps: 30.0,
        max_frames: 0,
        once: false,
        synthetic_fb: false,
        dmabuf_test: false,
    };

    let mut i = 0usize;
    while i < items.len() {
        let raw = &items[i];
        let (flag, inline_val) = split_long_opt(raw);
        let take_val = |idx: &mut usize, name: &str| -> Result<String, String> {
            if let Some(v) = inline_val {
                return Ok(v.to_string());
            }
            *idx += 1;
            items
                .get(*idx)
                .cloned()
                .ok_or_else(|| format!("argument {name}: expected one argument"))
        };

        match flag {
            "-h" | "--help" => return Ok(ParseOutcome::Help(xnulinux_usage(prog))),
            "--socket" => out.socket = Some(PathBuf::from(take_val(&mut i, "--socket")?)),
            "--stdio" => {
                if inline_val.is_some() {
                    return Err("argument --stdio: ignored explicit argument".to_string());
                }
                out.stdio = true;
            }
            "--fb-dump" => out.fb_dump = take_val(&mut i, "--fb-dump")?,
            "--input-in" => out.input_in = Some(PathBuf::from(take_val(&mut i, "--input-in")?)),
            "--input-log" => out.input_log = Some(PathBuf::from(take_val(&mut i, "--input-log")?)),
            "--width" => {
                let s = take_val(&mut i, "--width")?;
                let w = s
                    .parse::<u32>()
                    .map_err(|_| format!("argument --width: invalid int value: {s:?}"))?;
                if !(1..=MAX_FB_DIM).contains(&w) {
                    return Err(format!(
                        "argument --width: must be between 1 and {MAX_FB_DIM} (got {w})"
                    ));
                }
                out.width = w;
            }
            "--height" => {
                let s = take_val(&mut i, "--height")?;
                let h = s
                    .parse::<u32>()
                    .map_err(|_| format!("argument --height: invalid int value: {s:?}"))?;
                if !(1..=MAX_FB_DIM).contains(&h) {
                    return Err(format!(
                        "argument --height: must be between 1 and {MAX_FB_DIM} (got {h})"
                    ));
                }
                out.height = h;
            }
            "--crop" => out.crop = Some(take_val(&mut i, "--crop")?),
            "--fps" => {
                let s = take_val(&mut i, "--fps")?;
                out.fps = s
                    .parse::<f64>()
                    .map_err(|_| format!("argument --fps: invalid float value: {s:?}"))?;
            }
            "--max-frames" => {
                let s = take_val(&mut i, "--max-frames")?;
                out.max_frames = s
                    .parse::<i64>()
                    .map_err(|_| format!("argument --max-frames: invalid int value: {s:?}"))?;
            }
            "--once" => out.once = true,
            "--synthetic-fb" => out.synthetic_fb = true,
            "--dmabuf-test" => out.dmabuf_test = true,
            other => return Err(format!("unrecognized arguments: {other}")),
        }
        i += 1;
    }

    if out.socket.is_some() && out.stdio {
        return Err("argument --stdio: not allowed with argument --socket".to_string());
    }
    if out.socket.is_none() && !out.stdio {
        return Err("one of the arguments --socket --stdio is required".to_string());
    }
    Ok(ParseOutcome::Args(out))
}

/// Run one connected session over either a Unix socket or stdin/stdout.
pub fn run_session<R>(args: &XnulinuxArgs, writer: &mut SessionWriter, recv_reader: R) -> i32
where
    R: Read + Send + 'static,
{
    if !(1..=MAX_FB_DIM).contains(&args.width) || !(1..=MAX_FB_DIM).contains(&args.height) {
        eprintln!(
            "[xnulinux-bridge] invalid framebuffer dimensions {}x{} (must be 1..={MAX_FB_DIM})",
            args.width, args.height
        );
        return 1;
    }

    let crop = match args.crop.as_deref() {
        Some(spec) => match parse_crop(spec, args.width, args.height) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("[xnulinux-bridge] {e}");
                return 1;
            }
        },
        None => None,
    };

    let mut producer = FrameProducer::new(args, crop);
    let sink = match XnuInputSink::open(
        args.input_in.as_deref(),
        args.width,
        args.height,
        crop,
        args.input_log.as_deref(),
    ) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("[xnulinux-bridge] failed opening input sink: {e}");
            return 1;
        }
    };

    let stop_event = StopSignal::new();
    let reader_done = StopSignal::new();

    let reader_sink = Arc::clone(&sink);
    let reader_stop = Arc::clone(&stop_event);
    let reader_done_clone = Arc::clone(&reader_done);
    let reader_handle = std::thread::spawn(move || {
        let mut buf_reader = BufReader::new(recv_reader);
        let mut raw_line = Vec::new();
        loop {
            if reader_stop.is_set() {
                break;
            }
            match buf_reader.read_until(b'\n', &mut raw_line) {
                Ok(0) => break,
                Ok(_) => {
                    let line_str = String::from_utf8_lossy(&raw_line);
                    let trimmed = line_str.trim();
                    let should_stop = if trimmed.is_empty() {
                        false
                    } else {
                        match serde_json::from_str::<Value>(trimmed) {
                            Ok(ev) => ev.is_object() && !reader_sink.handle_event(&ev),
                            Err(exc) => {
                                eprintln!("[xnulinux-bridge] bad JSON event: {exc}");
                                false
                            }
                        }
                    };
                    raw_line.clear();
                    if should_stop {
                        reader_stop.set();
                        break;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(_) => break,
            }
        }
        reader_stop.set();
        reader_done_clone.set();
    });

    let mut frames_sent = 0u64;
    let dmabuf_active = args.dmabuf_test && writer.raw_socket_fd().is_some();

    let session_result: io::Result<()> = (|| {
        let meta = json!({
            "event": "ready",
            "backend": "xnulinux",
            "protocol": "onix-ios-window-v1",
            "width": producer.out_w,
            "height": producer.out_h,
            "fb_width": args.width,
            "fb_height": args.height,
            "crop": crop.map(CropRect::to_json),
            "fb_dump": args.fb_dump,
            "input_in": args.input_in.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "synthetic_fb": args.synthetic_fb,
            "dmabuf_scm_rights": dmabuf_active,
        });
        writer.send_all(&pack_meta(&meta))?;

        let fps = if args.fps.is_finite() {
            args.fps.max(1.0)
        } else {
            30.0
        };
        let interval = Duration::from_secs_f64(1.0 / fps);

        let mut last_fb_missing_warn: Option<Instant> = None;

        while !stop_event.is_set() && !signal_stop_requested() {
            let t0 = Instant::now();
            if !args.synthetic_fb && (args.fb_dump.is_empty() || !Path::new(&args.fb_dump).exists())
            {
                let should_warn = last_fb_missing_warn
                    .is_none_or(|prev| t0.duration_since(prev) >= FB_MISSING_WARN_INTERVAL);
                if should_warn {
                    let warn = json!({
                        "event": "warning",
                        "code": "fb_dump_missing",
                        "message": format!("Waiting for xnu.ko fb_dump at {}", args.fb_dump),
                    });
                    writer.send_all(&pack_meta(&warn))?;
                    last_fb_missing_warn = Some(t0);
                }
                stop_event.wait_timeout(Duration::from_millis(250));
                continue;
            }
            last_fb_missing_warn = None;

            let bgra = producer.next_frame()?;
            if dmabuf_active && let Some(raw_fd) = writer.raw_socket_fd() {
                send_dmabuf_frame(raw_fd, producer.out_w, producer.out_h, &bgra)?;
            } else {
                writer.send_all(&pack_frame(
                    MsgType::FrameBgra,
                    producer.out_w,
                    producer.out_h,
                    &bgra,
                ))?;
            }
            frames_sent += 1;

            if args.max_frames > 0 && frames_sent >= args.max_frames as u64 {
                break;
            }

            let dt = t0.elapsed();
            if dt < interval {
                stop_event.wait_timeout(interval - dt);
            }
        }
        Ok(())
    })();

    if let Err(err) = session_result
        && !is_disconnect_err(&err)
    {
        eprintln!("[xnulinux-bridge] session error: {err}");
    }

    stop_event.set();
    writer.shutdown_read_if_socket();
    let wait_dur = if writer.raw_socket_fd().is_some() {
        Duration::from_millis(500)
    } else if signal_stop_requested() {
        Duration::from_millis(10)
    } else {
        Duration::from_millis(100)
    };
    let finished = reader_done.wait_timeout(wait_dur);

    let (events_received, evdev_records_written) = sink.counts();
    let summary = json!({
        "event": "closed",
        "frames_sent": frames_sent,
        "input_events_received": events_received,
        "evdev_records_written": evdev_records_written,
    });
    let _ = writer.send_all(&pack_meta(&summary));

    if finished || writer.raw_socket_fd().is_some() {
        let _ = reader_handle.join();
    }

    sink.close();
    if let Ok(s) = serde_json::to_string(&summary) {
        eprintln!("[xnulinux-bridge] session summary: {s}");
    }
    0
}

pub fn serve_unix_socket(args: &XnulinuxArgs) -> i32 {
    let Some(sock_path) = args.socket.as_deref() else {
        eprintln!("[xnulinux-bridge] --socket path missing");
        return 2;
    };
    let listener = match BoundUnixListener::bind(sock_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "[xnulinux-bridge] failed to bind unix://{}: {e}",
                sock_path.display()
            );
            return 1;
        }
    };
    eprintln!(
        "[xnulinux-bridge] listening on unix://{}",
        sock_path.display()
    );
    install_signal_handlers();

    while !signal_stop_requested() {
        let conn = match listener.accept_interruptible() {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(_) => break,
        };
        let reader_conn = match conn.try_clone() {
            Ok(c) => {
                let _ = c.set_read_timeout(Some(Duration::from_millis(50)));
                c
            }
            Err(e) => {
                eprintln!("[xnulinux-bridge] failed to clone socket: {e}");
                continue;
            }
        };
        let mut writer = SessionWriter::Socket(conn);
        run_session(args, &mut writer, reader_conn);
        if args.once {
            break;
        }
    }
    0
}

pub fn serve_stdio(args: &XnulinuxArgs) -> i32 {
    install_signal_handlers();
    let mut writer = SessionWriter::Stdout(io::stdout());
    run_session(args, &mut writer, io::stdin())
}

pub fn run_cli<I, S>(prog: &str, args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    match parse_xnulinux_args(prog, args) {
        Ok(ParseOutcome::Help(text)) => {
            print!("{text}");
            0
        }
        Ok(ParseOutcome::Args(parsed)) => {
            if parsed.socket.is_some() {
                serve_unix_socket(&parsed)
            } else {
                serve_stdio(&parsed)
            }
        }
        Err(msg) => {
            eprintln!("usage: {prog} [-h] (--socket SOCKET | --stdio) ...");
            eprintln!("{prog}: error: {msg}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onix_darwin_core::ONIX_HEADER_SIZE;
    use onix_darwin_core::proto::{OnixHeader, hash_dmabuf_fd_pixels, parse_dmabuf_meta};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "onix-xnulinux-test-{}-{}-{id}",
            label,
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn cli_parsing_valid_and_errors() {
        let help = parse_xnulinux_args("onix-xnulinux-surface-bridge", ["--help"]).expect("help");
        match help {
            ParseOutcome::Help(s) => {
                assert!(s.contains("--socket"));
                assert!(s.contains("--synthetic-fb"));
                assert!(s.contains("--dmabuf-test"));
            }
            ParseOutcome::Args(_) => panic!("expected help"),
        }

        let parsed = parse_xnulinux_args(
            "onix-xnulinux-surface-bridge",
            [
                "--socket=/tmp/x.sock",
                "--width",
                "320",
                "--height=240",
                "--crop",
                "16,12,160,120",
                "--fps",
                "120",
                "--max-frames",
                "20",
                "--once",
                "--synthetic-fb",
                "--dmabuf-test",
            ],
        )
        .expect("valid args");
        match parsed {
            ParseOutcome::Args(a) => {
                assert_eq!(a.socket, Some(PathBuf::from("/tmp/x.sock")));
                assert!(!a.stdio);
                assert_eq!(a.width, 320);
                assert_eq!(a.height, 240);
                assert_eq!(a.crop.as_deref(), Some("16,12,160,120"));
                assert_eq!(a.fps, 120.0);
                assert_eq!(a.max_frames, 20);
                assert!(a.once);
                assert!(a.synthetic_fb);
                assert!(a.dmabuf_test);
            }
            ParseOutcome::Help(_) => panic!("expected args"),
        }

        assert!(parse_xnulinux_args("prog", Vec::<&str>::new()).is_err());
        assert!(parse_xnulinux_args("prog", ["--stdio", "--socket", "/tmp/a"]).is_err());
        assert!(parse_xnulinux_args("prog", ["--stdio", "--unknown"]).is_err());
    }

    #[test]
    fn crop_parsing_and_slicing() {
        let c = parse_crop("16, 12, 160, 120", 320, 240).expect("valid crop");
        assert_eq!(
            c,
            CropRect {
                x: 16,
                y: 12,
                w: 160,
                h: 120
            }
        );
        assert!(parse_crop("16,12,160", 320, 240).is_err());
        assert!(parse_crop("-1,0,10,10", 320, 240).is_err());
        assert!(parse_crop("300,0,30,10", 320, 240).is_err());

        let full = make_synthetic_bgra(320, 240, 2);
        assert_eq!(full.len(), 320 * 240 * 4);
        let cropped = crop_bgra(&full, 320, 240, c);
        assert_eq!(cropped.len(), 160 * 120 * 4);
        let src_off = (12 * 320 + 16) * 4;
        assert_eq!(&cropped[0..4], &full[src_off..src_off + 4]);
    }

    #[test]
    fn synthetic_bgra_matches_python_pattern() {
        let frame = make_synthetic_bgra(8, 12, 1);
        assert_eq!(frame.len(), 8 * 12 * 4);
        assert_eq!(&frame[0..4], &[7, 7, 248, 0xFF]);
        let bar_off = 9 * 8 * 4;
        assert_eq!(&frame[bar_off..bar_off + 4], &[0x20, 0xE0, 0xFF, 0xFF]);
    }

    #[test]
    fn evdev_encoding_and_input_sink() {
        let dir = temp_dir("evdev");
        let input_path = dir.join("in.evdev");
        let log_path = dir.join("in.ndjson");
        let crop = Some(CropRect {
            x: 16,
            y: 12,
            w: 160,
            h: 120,
        });
        let sink = XnuInputSink::open(Some(&input_path), 320, 240, crop, Some(&log_path))
            .expect("open sink");

        assert!(sink.handle_event(&json!({"type": "mouse_move", "x": 0.5, "y": 0.5})));
        assert!(sink.handle_event(&json!({"type": "mouse_down", "button": 1, "x": 0.0, "y": 0.0})));
        assert!(sink.handle_event(&json!({"type": "mouse_up", "button": 3})));
        assert!(sink.handle_event(&json!({"type": "scroll", "dy": -0.2})));
        assert!(sink.handle_event(&json!({"type": "key_down", "keycode": 0x24})));
        assert!(sink.handle_event(&json!({"type": "key_up", "keycode": 0x24})));
        assert!(sink.handle_event(&json!({"type": "text", "text": "A!"})));
        assert!(!sink.handle_event(&json!({"type": "quit"})));

        let (events, records_written) = sink.counts();
        assert_eq!(events, 8);
        sink.close();

        let bytes = fs::read(&input_path).expect("read evdev");
        assert_eq!(bytes.len(), (records_written as usize) * 8);
        let recs: Vec<EvdevRecord> = bytes
            .as_chunks::<8>()
            .0
            .iter()
            .map(EvdevRecord::decode)
            .collect();

        assert_eq!(recs[0], EvdevRecord::new(EV_ABS, ABS_X, 9810));
        assert_eq!(recs[2], EvdevRecord::new(EV_SYN, SYN_REPORT, 0));
        assert!(recs.contains(&EvdevRecord::new(EV_REL, REL_WHEEL, -1)));
        assert!(recs.contains(&EvdevRecord::new(EV_KEY, 28, 1)));
        assert!(recs.contains(&EvdevRecord::new(EV_KEY, KEY_LEFTSHIFT, 1)));
        assert!(recs.contains(&EvdevRecord::new(EV_KEY, 30, 1)));
        assert!(recs.contains(&EvdevRecord::new(EV_KEY, 2, 1)));

        let log_lines: Vec<String> = fs::read_to_string(&log_path)
            .expect("read log")
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(log_lines.len(), 8);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn frame_producer_pads_short_fb_dump() {
        let dir = temp_dir("short-fb");
        let fb_path = dir.join("short.bgra");
        fs::write(&fb_path, [1u8, 2, 3, 4, 5, 6]).expect("write short fb");
        let args = XnulinuxArgs {
            socket: None,
            stdio: true,
            fb_dump: fb_path.to_string_lossy().into_owned(),
            input_in: None,
            input_log: None,
            width: 4,
            height: 2,
            crop: None,
            fps: 30.0,
            max_frames: 1,
            once: false,
            synthetic_fb: false,
            dmabuf_test: false,
        };
        let mut prod = FrameProducer::new(&args, None);
        let frame = prod.next_frame().expect("next frame");
        assert_eq!(frame.len(), 4 * 2 * 4);
        assert_eq!(&frame[0..6], &[1, 2, 3, 4, 5, 6]);
        assert!(frame[6..].iter().all(|&b| b == 0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dmabuf_scm_rights_roundtrip_with_core_transport() {
        let dir = temp_dir("dmabuf");
        let sock_path = dir.join("dmabuf.sock");
        let listener = BoundUnixListener::bind(&sock_path).expect("bind");

        let bgra = make_synthetic_bgra(16, 12, 3);
        let expected_hash = onix_darwin_core::proto::fnv1a_64(&bgra);
        let bgra_clone = bgra.clone();

        let srv = std::thread::spawn(move || {
            let conn = listener.accept_interruptible().expect("accept").expect("conn");
            send_dmabuf_frame(conn.as_raw_fd(), 16, 12, &bgra_clone).expect("send dmabuf");
        });

        let client = onix_darwin_core::proto::Transport::open(Some(&sock_path)).expect("connect");
        let (hdr, fd_opt) = client
            .read_header(None)
            .expect("read header")
            .expect("header present");
        assert_eq!(hdr.msg_type, MsgType::FrameDmabufFd);
        assert_eq!(hdr.width, 16);
        assert_eq!(hdr.height, 12);
        let fd = fd_opt.expect("SCM_RIGHTS fd received");

        let mut payload = vec![0u8; hdr.payload_len as usize];
        client.read_exact(&mut payload, None).expect("read meta");
        let meta_str = std::str::from_utf8(&payload).expect("utf8 meta");
        let meta = parse_dmabuf_meta(meta_str, 16);
        assert_eq!(meta.stride, 64);

        let mut copy = Vec::new();
        let got_hash = hash_dmabuf_fd_pixels(fd.as_raw_fd(), 16, 12, &meta, Some(&mut copy))
            .expect("hash pixels");
        assert_eq!(got_hash, expected_hash);
        assert_eq!(copy, bgra);

        srv.join().expect("server join");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn socket_session_end_to_end() {
        let dir = temp_dir("e2e");
        let sock_path = dir.join("xnu.sock");
        let fb_path = dir.join("xnu-fb");
        let input_path = dir.join("in.evdev");
        let args = XnulinuxArgs {
            socket: Some(sock_path.clone()),
            stdio: false,
            fb_dump: fb_path.to_string_lossy().into_owned(),
            input_in: Some(input_path.clone()),
            input_log: None,
            width: 64,
            height: 48,
            crop: Some("8,6,32,24".to_string()),
            fps: 240.0,
            max_frames: 10,
            once: true,
            synthetic_fb: true,
            dmabuf_test: false,
        };
        let srv_args = args.clone();
        let srv = std::thread::spawn(move || serve_unix_socket(&srv_args));

        for _ in 0..100 {
            if sock_path.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let mut client = UnixStream::connect(&sock_path).expect("connect");
        let mut hdr_buf = [0u8; ONIX_HEADER_SIZE];
        let mut ready_seen = false;
        let mut bgra_frames = 0u32;

        loop {
            if client.read_exact(&mut hdr_buf).is_err() {
                break;
            }
            let hdr = OnixHeader::decode(&hdr_buf).expect("valid header");
            let mut payload = vec![0u8; hdr.payload_len as usize];
            client.read_exact(&mut payload).expect("payload");
            match hdr.msg_type {
                MsgType::MetaJson => {
                    let v: Value = serde_json::from_slice(&payload).expect("meta json");
                    if v["event"] == "ready" {
                        ready_seen = true;
                        assert_eq!(v["backend"], "xnulinux");
                        assert_eq!(v["width"], 32);
                        assert_eq!(v["height"], 24);
                        assert_eq!(v["crop"], json!([8, 6, 32, 24]));
                    }
                }
                MsgType::FrameBgra => {
                    assert_eq!(hdr.width, 32);
                    assert_eq!(hdr.height, 24);
                    assert_eq!(payload.len(), 32 * 24 * 4);
                    bgra_frames += 1;
                    if bgra_frames == 3 {
                        client
                            .write_all(b"{\"type\":\"mouse_move\",\"x\":0.5,\"y\":0.5}\n{\"type\":\"quit\"}\n")
                            .expect("send input");
                        let _ = client.flush();
                        break;
                    }
                }
                other => panic!("unexpected msg type {other:?}"),
            }
        }
        drop(client);

        assert_eq!(srv.join().expect("server join"), 0);
        assert!(ready_seen);
        assert_eq!(bgra_frames, 3);
        assert!(fb_path.exists());
        let evdev = fs::read(&input_path).expect("evdev written");
        assert_eq!(evdev.len(), 3 * 8);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dmabuf_socket_session_end_to_end() {
        let dir = temp_dir("dmabuf-e2e");
        let sock_path = dir.join("xnu-dmabuf.sock");
        let args = XnulinuxArgs {
            socket: Some(sock_path.clone()),
            stdio: false,
            fb_dump: String::new(),
            input_in: None,
            input_log: None,
            width: 32,
            height: 24,
            crop: None,
            fps: 240.0,
            max_frames: 4,
            once: true,
            synthetic_fb: true,
            dmabuf_test: true,
        };
        let srv = std::thread::spawn(move || serve_unix_socket(&args));
        for _ in 0..100 {
            if sock_path.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let transport = onix_darwin_core::proto::Transport::open(Some(&sock_path)).expect("open");
        let mut ready_dmabuf = false;
        let mut dmabuf_frames = 0u32;
        while let Some((hdr, fd_opt)) = transport.read_header(None).expect("header") {
            let mut payload = vec![0u8; hdr.payload_len as usize];
            transport.read_exact(&mut payload, None).expect("payload");
            match hdr.msg_type {
                MsgType::MetaJson => {
                    let v: Value = serde_json::from_slice(&payload).expect("json");
                    if v["event"] == "ready" {
                        ready_dmabuf = v["dmabuf_scm_rights"] == json!(true);
                    }
                }
                MsgType::FrameDmabufFd => {
                    let fd = fd_opt.expect("fd attached");
                    let meta = parse_dmabuf_meta(
                        std::str::from_utf8(&payload).expect("utf8"),
                        hdr.width,
                    );
                    let hash = hash_dmabuf_fd_pixels(
                        fd.as_raw_fd(),
                        hdr.width,
                        hdr.height,
                        &meta,
                        None,
                    );
                    assert!(hash.is_some());
                    dmabuf_frames += 1;
                    if dmabuf_frames == 2 {
                        transport
                            .write_line("{\"type\":\"quit\"}\n")
                            .expect("send quit");
                        break;
                    }
                }
                other => panic!("unexpected msg {other:?}"),
            }
        }
        drop(transport);

        assert_eq!(srv.join().expect("join"), 0);
        assert!(ready_dmabuf);
        assert_eq!(dmabuf_frames, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_finite_scroll_dimension_bounds_and_evdev_counter() {
        // 1. Non-finite scroll strings must not emit REL_WHEEL bursts.
        let sink_no_file = XnuInputSink::open(None, 320, 240, None, None).expect("open");
        for bad in ["NaN", "inf", "-inf", "Infinity"] {
            let recs = sink_no_file
                .translate_event(&json!({"type": "scroll", "dy": bad}))
                .expect("some");
            assert!(
                !recs.iter().any(|r| r.ev_type == EV_REL && r.code == REL_WHEEL),
                "unexpected wheel record for dy={bad}: {recs:?}"
            );
        }

        // 2. evdev_records_written only increments when input_file write actually succeeds.
        assert!(sink_no_file.handle_event(&json!({"type": "mouse_move", "x": 0.5, "y": 0.5})));
        assert_eq!(sink_no_file.counts(), (1, 0));

        // 3. --width / --height validation in 1..=16384.
        assert!(parse_xnulinux_args("prog", ["--stdio", "--width", "0"]).is_err());
        assert!(parse_xnulinux_args("prog", ["--stdio", "--width", "16385"]).is_err());
        assert!(parse_xnulinux_args("prog", ["--stdio", "--height", "0"]).is_err());
        assert!(parse_xnulinux_args("prog", ["--stdio", "--height", "16385"]).is_err());
        assert!(
            parse_xnulinux_args("prog", ["--stdio", "--width", "1", "--height", "16384"]).is_ok()
        );
    }

    #[test]
    fn fb_dump_missing_warning_rate_limited_and_fast_max_frames_exit() {
        let dir = temp_dir("warn-rate");
        let sock_path = dir.join("xnu.sock");
        let missing_fb = dir.join("does-not-exist.bgra");

        let args = XnulinuxArgs {
            socket: Some(sock_path.clone()),
            stdio: false,
            fb_dump: missing_fb.to_string_lossy().into_owned(),
            input_in: None,
            input_log: None,
            width: 32,
            height: 24,
            crop: None,
            fps: 60.0,
            max_frames: 0,
            once: true,
            synthetic_fb: false,
            dmabuf_test: false,
        };
        let srv = std::thread::spawn(move || serve_unix_socket(&args));
        for _ in 0..100 {
            if sock_path.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let mut client = UnixStream::connect(&sock_path).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_millis(700)))
            .unwrap();
        let start = Instant::now();
        let mut warnings = 0u32;
        let mut hdr_buf = [0u8; ONIX_HEADER_SIZE];
        while start.elapsed() < Duration::from_millis(650) {
            match client.read_exact(&mut hdr_buf) {
                Ok(()) => {
                    let hdr = OnixHeader::decode(&hdr_buf).expect("hdr");
                    let mut payload = vec![0u8; hdr.payload_len as usize];
                    client.read_exact(&mut payload).expect("payload");
                    if hdr.msg_type == MsgType::MetaJson {
                        let v: Value = serde_json::from_slice(&payload).expect("json");
                        if v["code"] == "fb_dump_missing" {
                            warnings += 1;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        let _ = client.write_all(b"{\"type\":\"quit\"}\n");
        let _ = client.flush();
        drop(client);
        assert_eq!(srv.join().expect("join"), 0);
        assert_eq!(
            warnings, 1,
            "fb_dump_missing must be rate-limited to 1 warning in 650ms, got {warnings}"
        );

        // Also verify --max-frames 1 exits promptly without a 500ms shutdown stall.
        let sock2 = dir.join("fast.sock");
        let args2 = XnulinuxArgs {
            socket: Some(sock2.clone()),
            stdio: false,
            fb_dump: String::new(),
            input_in: None,
            input_log: None,
            width: 32,
            height: 24,
            crop: None,
            fps: 120.0,
            max_frames: 1,
            once: true,
            synthetic_fb: true,
            dmabuf_test: false,
        };
        let srv2 = std::thread::spawn(move || serve_unix_socket(&args2));
        for _ in 0..100 {
            if sock2.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut c2 = UnixStream::connect(&sock2).expect("connect2");
        c2.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let t0 = Instant::now();
        let mut sink_buf = Vec::new();
        let _ = c2.read_to_end(&mut sink_buf);
        assert_eq!(srv2.join().expect("join2"), 0);
        assert!(
            t0.elapsed() < Duration::from_millis(400),
            "expected fast exit on --max-frames without 500ms stall, took {:?}",
            t0.elapsed()
        );
        drop(c2);
        let _ = fs::remove_dir_all(&dir);
    }
}
