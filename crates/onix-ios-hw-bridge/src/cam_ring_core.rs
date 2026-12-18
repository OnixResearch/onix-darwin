// SPDX-License-Identifier: Apache-2.0

//! Zero-copy `ONIXCAM1` shared-memory camera ring producer (V4L2 MMAP + synthetic patterns)
//! and header/payload reader shared between `onix-ios-cam-ring` and `onix-ios-hw-bridge`.

use std::env;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::mem::{offset_of, size_of};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use onix_darwin_core::time::now_monotonic_ns;
use serde_json::{Value, json};

use crate::fnv1a_64;
use crate::util::{expand_and_abs, is_executable_file, signal_stop_requested, which};

pub const ONIXCAM_MAGIC: &[u8; 8] = b"ONIXCAM1";
pub const ONIXCAM_HEADER_VER: u32 = 1;
pub const ONIXCAM_HEADER_SIZE: u32 = 64;

pub const ONIXCAM_FLAG_V4L2: u32 = 1 << 0;
pub const ONIXCAM_FLAG_PATTERN: u32 = 1 << 1;
pub const ONIXCAM_FLAG_RUNNING: u32 = 1 << 2;

pub const ONIXCAM_DEFAULT_WIDTH: u32 = 1280;
pub const ONIXCAM_DEFAULT_HEIGHT: u32 = 720;
pub const ONIXCAM_DEFAULT_FPS: u32 = 30;
pub const ONIXCAM_DEFAULT_SLOTS: u32 = 3;
pub const ONIXCAM_MAX_SLOTS: u32 = 8;
const ONIXCAM_V4L2_BUFFERS: usize = 4;

#[repr(C)]
pub struct OnixCamRingHeader {
    pub magic: [u8; 8],
    pub version: u32,
    pub header_size: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub fourcc: [u8; 4],
    pub ring_slots: u32,
    pub frame_bytes: u32,
    pub seq: AtomicU64,
    pub timestamp_ns: AtomicU64,
    pub active_slot: AtomicU32,
    pub flags: u32,
}

const _: () = assert!(size_of::<OnixCamRingHeader>() == 64);
const _: () = assert!(offset_of!(OnixCamRingHeader, seq) == 40);
const _: () = assert!(offset_of!(OnixCamRingHeader, timestamp_ns) == 48);
const _: () = assert!(offset_of!(OnixCamRingHeader, active_slot) == 56);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternKind {
    Colorbars,
    Gradient,
}

impl PatternKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Colorbars => "colorbars",
            Self::Gradient => "gradient",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FourccKind {
    Bgra,
    Yuyv,
}

impl FourccKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bgra => "BGRA",
            Self::Yuyv => "YUYV",
        }
    }

    #[must_use]
    pub fn as_bytes(self) -> &'static [u8; 4] {
        match self {
            Self::Bgra => b"BGRA",
            Self::Yuyv => b"YUYV",
        }
    }

    #[must_use]
    pub fn bpp(self) -> u32 {
        match self {
            Self::Bgra => 4,
            Self::Yuyv => 2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CamRingConfig {
    pub device: Option<String>,
    pub pattern: Option<PatternKind>,
    pub ring_path: String,
    pub summary_path: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub slots: u32,
    pub max_frames: u64,
    pub fourcc: FourccKind,
    pub emit_json: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CaptureOutcome {
    pub frames_written: u64,
    pub last_seq: u64,
    pub last_slot: u32,
    pub last_ts_ns: u64,
    pub last_checksum: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub frame_bytes: u32,
    pub map_size: usize,
}

pub struct RingState {
    fd: libc::c_int,
    map: *mut libc::c_void,
    map_size: usize,
    stride: u32,
    frame_bytes: u32,
}

impl RingState {
    pub fn init(cfg: &CamRingConfig, flags: u32) -> Result<Self, String> {
        let bpp = cfg.fourcc.bpp();
        if cfg.width == 0 || cfg.height == 0 || cfg.slots == 0 || cfg.slots > ONIXCAM_MAX_SLOTS {
            return Err("invalid ring dimensions or slot count".to_string());
        }
        if cfg.fourcc == FourccKind::Yuyv && (cfg.width & 1) != 0 {
            return Err(format!("YUYV requires an even width (got {})", cfg.width));
        }

        let stride64 = u64::from(cfg.width) * u64::from(bpp);
        let frame_bytes64 = stride64 * u64::from(cfg.height);
        let total_size64 = u64::from(ONIXCAM_HEADER_SIZE) + frame_bytes64 * u64::from(cfg.slots);
        if stride64 > u64::from(u32::MAX)
            || frame_bytes64 > u64::from(u32::MAX)
            || total_size64 > (usize::MAX / 2) as u64
        {
            return Err("ring size overflow".to_string());
        }

        let stride = stride64 as u32;
        let frame_bytes = frame_bytes64 as u32;
        let map_size = total_size64 as usize;

        let cpath = CString::new(cfg.ring_path.as_bytes())
            .map_err(|e| format!("invalid ring path {}: {e}", cfg.ring_path))?;
        let fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC,
                0o644,
            )
        };
        if fd < 0 {
            return Err(format!(
                "open({}) failed: {}",
                cfg.ring_path,
                io::Error::last_os_error()
            ));
        }

        if unsafe { libc::ftruncate(fd, map_size as libc::off_t) } != 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(fd);
            }
            return Err(format!(
                "ftruncate({}, {map_size}) failed: {err}",
                cfg.ring_path
            ));
        }

        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if map == libc::MAP_FAILED {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(fd);
            }
            return Err(format!("mmap({}, {map_size}) failed: {err}", cfg.ring_path));
        }

        unsafe {
            std::ptr::write_bytes(map.cast::<u8>(), 0, ONIXCAM_HEADER_SIZE as usize);
            let hdr = &mut *map.cast::<OnixCamRingHeader>();
            hdr.version = ONIXCAM_HEADER_VER;
            hdr.header_size = ONIXCAM_HEADER_SIZE;
            hdr.width = cfg.width;
            hdr.height = cfg.height;
            hdr.stride = stride;
            hdr.fourcc = *cfg.fourcc.as_bytes();
            hdr.ring_slots = cfg.slots;
            hdr.frame_bytes = frame_bytes;
            hdr.active_slot.store(0, Ordering::Relaxed);
            hdr.timestamp_ns.store(0, Ordering::Relaxed);
            hdr.flags = flags | ONIXCAM_FLAG_RUNNING;
            hdr.seq.store(0, Ordering::Release);
            std::sync::atomic::fence(Ordering::Release);
            std::ptr::write_volatile(&mut hdr.magic, *ONIXCAM_MAGIC);
        }

        Ok(Self {
            fd,
            map,
            map_size,
            stride,
            frame_bytes,
        })
    }

    #[must_use]
    pub fn stride(&self) -> u32 {
        self.stride
    }

    #[must_use]
    pub fn frame_bytes(&self) -> u32 {
        self.frame_bytes
    }

    #[must_use]
    pub fn map_size(&self) -> usize {
        self.map_size
    }

    fn slot_slice_mut(&mut self, slot: u32) -> &mut [u8] {
        let off = ONIXCAM_HEADER_SIZE as usize + (slot as usize) * (self.frame_bytes as usize);
        let len = self.frame_bytes as usize;
        unsafe { std::slice::from_raw_parts_mut(self.map.cast::<u8>().add(off), len) }
    }

    pub fn publish_slot(&self, slot: u32, new_seq: u64, ts_ns: u64) -> u64 {
        let off = ONIXCAM_HEADER_SIZE as usize + (slot as usize) * (self.frame_bytes as usize);
        let len = self.frame_bytes as usize;
        let slice = unsafe { std::slice::from_raw_parts(self.map.cast::<u8>().add(off), len) };
        let checksum = fnv1a_64(slice);
        unsafe {
            let hdr = &*self.map.cast::<OnixCamRingHeader>();
            hdr.active_slot.store(slot, Ordering::Relaxed);
            hdr.timestamp_ns.store(ts_ns, Ordering::Relaxed);
            hdr.seq.store(new_seq, Ordering::Release);
        }
        checksum
    }

    pub fn close(&mut self) {
        if !self.map.is_null() && self.map != libc::MAP_FAILED {
            unsafe {
                let hdr = &mut *self.map.cast::<OnixCamRingHeader>();
                hdr.flags &= !ONIXCAM_FLAG_RUNNING;
                libc::msync(self.map, self.map_size, libc::MS_SYNC);
                libc::munmap(self.map, self.map_size);
            }
            self.map = libc::MAP_FAILED;
        }
        if self.fd >= 0 {
            unsafe {
                libc::close(self.fd);
            }
            self.fd = -1;
        }
    }
}

impl Drop for RingState {
    fn drop(&mut self) {
        self.close();
    }
}

#[inline]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

fn rgb_to_yuv_bt601(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let ri = i32::from(r);
    let gi = i32::from(g);
    let bi = i32::from(b);
    let yi = ((66 * ri + 129 * gi + 25 * bi + 128) >> 8) + 16;
    let ui = ((-38 * ri - 74 * gi + 112 * bi + 128) >> 8) + 128;
    let vi = ((112 * ri - 94 * gi - 18 * bi + 128) >> 8) + 128;
    (clamp_u8(yi), clamp_u8(ui), clamp_u8(vi))
}

fn yuv_to_bgra_pixel(y: u8, u: u8, v: u8, dst: &mut [u8]) {
    let c = i32::from(y) - 16;
    let d = i32::from(u) - 128;
    let e = i32::from(v) - 128;
    let r = (298 * c + 409 * e + 128) >> 8;
    let g = (298 * c - 100 * d - 208 * e + 128) >> 8;
    let b = (298 * c + 516 * d + 128) >> 8;
    dst[0] = clamp_u8(b);
    dst[1] = clamp_u8(g);
    dst[2] = clamp_u8(r);
    dst[3] = 0xFF;
}

pub fn convert_yuyv_to_bgra(
    src: &[u8],
    src_bytesperline: usize,
    dst: &mut [u8],
    width: u32,
    height: u32,
    dst_stride: u32,
) {
    let w = width as usize;
    let h = height as usize;
    let dstride = dst_stride as usize;
    let Some(min_src_row) = w.checked_mul(2) else {
        return;
    };
    let Some(min_dst_row) = w.checked_mul(4) else {
        return;
    };
    if w == 0 || h == 0 || src_bytesperline < min_src_row || dstride < min_dst_row {
        return;
    }
    for y in 0..h {
        let Some(src_off) = y.checked_mul(src_bytesperline) else {
            break;
        };
        let Some(src_end) = src_off.checked_add(min_src_row) else {
            break;
        };
        let Some(dst_off) = y.checked_mul(dstride) else {
            break;
        };
        let Some(dst_end) = dst_off.checked_add(min_dst_row) else {
            break;
        };
        if src_end > src.len() || dst_end > dst.len() {
            break;
        }
        let srow = &src[src_off..src_end];
        let drow = &mut dst[dst_off..dst_end];
        let mut x = 0usize;
        while x + 1 < w {
            let y0 = srow[x * 2];
            let u = srow[x * 2 + 1];
            let y1 = srow[x * 2 + 2];
            let v = srow[x * 2 + 3];
            yuv_to_bgra_pixel(y0, u, v, &mut drow[x * 4..x * 4 + 4]);
            yuv_to_bgra_pixel(y1, u, v, &mut drow[(x + 1) * 4..(x + 1) * 4 + 4]);
            x += 2;
        }
        if (w & 1) != 0 {
            let lx = w - 1;
            let y0 = srow[lx * 2];
            yuv_to_bgra_pixel(y0, 128, 128, &mut drow[lx * 4..lx * 4 + 4]);
        }
    }
}

/// Deterministic pattern renderer matching `onix-ios-cam-ring.c` bit-for-bit.
pub fn render_pattern_frame(
    dst: &mut [u8],
    width: u32,
    height: u32,
    stride: u32,
    fourcc: FourccKind,
    pattern: PatternKind,
    frame_idx: u64,
) {
    const BARS: [[u8; 3]; 8] = [
        [235, 235, 235], // White
        [235, 235, 16],  // Yellow
        [16, 235, 235],  // Cyan
        [16, 235, 16],   // Green
        [235, 16, 235],  // Magenta
        [235, 16, 16],   // Red
        [16, 16, 235],   // Blue
        [16, 16, 16],    // Black
    ];

    if width == 0 || height == 0 {
        return;
    }

    let w64 = u64::from(width);
    let h64 = u64::from(height);
    let scan_y = frame_idx.wrapping_mul(11) % h64;
    let shift_x = frame_idx.wrapping_mul(7) & 0xFF;
    let w_denom = if w64 > 1 { w64 - 1 } else { 1 };
    let h_denom = if h64 > 1 { h64 - 1 } else { 1 };
    let f5 = frame_idx.wrapping_mul(5);
    let f13 = frame_idx.wrapping_mul(13);

    match fourcc {
        FourccKind::Bgra => {
            for y in 0..height {
                let y64 = u64::from(y);
                let row = &mut dst[(y as usize) * (stride as usize)..];
                let in_scan = y64 >= scan_y && y64 < scan_y.saturating_add(4);
                for x in 0..width {
                    let x64 = u64::from(x);
                    let (mut r, mut g, mut b) = match pattern {
                        PatternKind::Colorbars => {
                            let bar = ((x64 * 8) / w64).min(7) as usize;
                            let rgb = BARS[bar];
                            (rgb[0], rgb[1], rgb[2])
                        }
                        PatternKind::Gradient => {
                            let r = (((x64 * 255) / w_denom).wrapping_add(shift_x) & 0xFF) as u8;
                            let g = (((y64 * 255) / h_denom).wrapping_add(f5) & 0xFF) as u8;
                            let b = ((x64 ^ y64).wrapping_add(f13) & 0xFF) as u8;
                            (r, g, b)
                        }
                    };
                    if pattern == PatternKind::Colorbars && in_scan {
                        r = (r ^ 0x5A).wrapping_add((frame_idx & 0x3F) as u8);
                        g = (g ^ 0xA5).wrapping_add((frame_idx.wrapping_mul(3) & 0x3F) as u8);
                        b = (b ^ 0x3C).wrapping_add((f5 & 0x3F) as u8);
                    }
                    let px = (x as usize) * 4;
                    row[px] = b;
                    row[px + 1] = g;
                    row[px + 2] = r;
                    row[px + 3] = 0xFF;
                }
            }
        }
        FourccKind::Yuyv => {
            for y in 0..height {
                let y64 = u64::from(y);
                let row = &mut dst[(y as usize) * (stride as usize)..];
                let in_scan = y64 >= scan_y && y64 < scan_y.saturating_add(4);
                let mut x = 0u32;
                while x + 1 < width {
                    let x64 = u64::from(x);
                    let x1_64 = x64 + 1;
                    let ((mut r0, mut g0, mut b0), (mut r1, mut g1, mut b1)) = match pattern {
                        PatternKind::Colorbars => {
                            let bar0 = ((x64 * 8) / w64).min(7) as usize;
                            let bar1 = ((x1_64 * 8) / w64).min(7) as usize;
                            let c0 = BARS[bar0];
                            let c1 = BARS[bar1];
                            ((c0[0], c0[1], c0[2]), (c1[0], c1[1], c1[2]))
                        }
                        PatternKind::Gradient => {
                            let r0 = (((x64 * 255) / w_denom).wrapping_add(shift_x) & 0xFF) as u8;
                            let g0 = (((y64 * 255) / h_denom).wrapping_add(f5) & 0xFF) as u8;
                            let b0 = ((x64 ^ y64).wrapping_add(f13) & 0xFF) as u8;
                            let r1 =
                                (((x1_64 * 255) / w_denom).wrapping_add(shift_x) & 0xFF) as u8;
                            let b1 = ((x1_64 ^ y64).wrapping_add(f13) & 0xFF) as u8;
                            ((r0, g0, b0), (r1, g0, b1))
                        }
                    };
                    if pattern == PatternKind::Colorbars && in_scan {
                        r0 ^= 0x5A;
                        g0 ^= 0xA5;
                        b0 ^= 0x3C;
                        r1 ^= 0x5A;
                        g1 ^= 0xA5;
                        b1 ^= 0x3C;
                    }
                    let (y0, u0, v0) = rgb_to_yuv_bt601(r0, g0, b0);
                    let (y1, u1, v1) = rgb_to_yuv_bt601(r1, g1, b1);
                    let px = (x as usize) * 2;
                    row[px] = y0;
                    row[px + 1] = ((i32::from(u0) + i32::from(u1)) / 2) as u8;
                    row[px + 2] = y1;
                    row[px + 3] = ((i32::from(v0) + i32::from(v1)) / 2) as u8;
                    x += 2;
                }
            }
        }
    }
}

fn sleep_ns_interruptible(ns: u64) {
    if ns == 0 {
        return;
    }
    let mut req = libc::timespec {
        tv_sec: (ns / 1_000_000_000) as libc::time_t,
        tv_nsec: (ns % 1_000_000_000) as libc::c_long,
    };
    while !signal_stop_requested() {
        let rc = unsafe { libc::nanosleep(&req, &mut req) };
        if rc == 0 {
            break;
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            break;
        }
    }
}

pub fn run_pattern_mode(cfg: &CamRingConfig) -> Result<CaptureOutcome, String> {
    let pattern = cfg
        .pattern
        .ok_or_else(|| "missing synthetic pattern".to_string())?;
    let mut ring = RingState::init(cfg, ONIXCAM_FLAG_PATTERN)?;

    let interval_ns = if cfg.fps > 0 {
        1_000_000_000u64 / u64::from(cfg.fps)
    } else {
        0
    };
    let mut seq: u64 = 0;
    let mut last_checksum: u64 = 0;
    let mut last_ts: u64 = 0;
    let mut last_slot: u32 = 0;
    let mut next_tick = now_monotonic_ns();
    let stride = ring.stride();

    while !signal_stop_requested() && (cfg.max_frames == 0 || seq < cfg.max_frames) {
        if seq > 0 && interval_ns > 0 {
            next_tick = next_tick.saturating_add(interval_ns);
            let now = now_monotonic_ns();
            if next_tick > now {
                sleep_ns_interruptible(next_tick - now);
            }
            if signal_stop_requested() {
                break;
            }
        }

        let slot = (seq % u64::from(cfg.slots)) as u32;
        render_pattern_frame(
            ring.slot_slice_mut(slot),
            cfg.width,
            cfg.height,
            stride,
            cfg.fourcc,
            pattern,
            seq,
        );

        seq += 1;
        last_slot = slot;
        last_ts = now_monotonic_ns();
        last_checksum = ring.publish_slot(slot, seq, last_ts);
    }

    let outcome = CaptureOutcome {
        frames_written: seq,
        last_seq: seq,
        last_slot,
        last_ts_ns: last_ts,
        last_checksum,
        width: cfg.width,
        height: cfg.height,
        stride: ring.stride(),
        frame_bytes: ring.frame_bytes(),
        map_size: ring.map_size(),
    };
    ring.close();
    Ok(outcome)
}

// ---------- Linux V4L2 MMAP Capture ABI (64-bit Linux x86_64 / aarch64) ----------

const VIDIOC_QUERYCAP: libc::c_ulong = 0x8068_5600;
const VIDIOC_S_FMT: libc::c_ulong = 0xc0d0_5605;
const VIDIOC_S_PARM: libc::c_ulong = 0xc0cc_5616;
const VIDIOC_REQBUFS: libc::c_ulong = 0xc014_5608;
const VIDIOC_QUERYBUF: libc::c_ulong = 0xc058_5609;
const VIDIOC_QBUF: libc::c_ulong = 0xc058_560f;
const VIDIOC_DQBUF: libc::c_ulong = 0xc058_5611;
const VIDIOC_STREAMON: libc::c_ulong = 0x4004_5612;
const VIDIOC_STREAMOFF: libc::c_ulong = 0x4004_5613;

const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
const V4L2_CAP_STREAMING: u32 = 0x0400_0000;
const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_FIELD_ANY: u32 = 0;
const V4L2_FIELD_NONE: u32 = 1;

const V4L2_PIX_FMT_YUYV: u32 = 0x5659_5559;
const V4L2_PIX_FMT_ABGR32: u32 = 0x3432_5241;
const V4L2_PIX_FMT_BGR32: u32 = 0x3452_4742;

#[repr(C)]
struct V4l2Capability {
    _head: [u8; 84],
    capabilities: u32,
    device_caps: u32,
    _reserved: [u32; 3],
}

#[repr(C, align(8))]
struct V4l2Format {
    type_: u32,
    _pad: u32,
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    _rest: [u8; 180],
}

#[repr(C)]
struct V4l2StreamParm {
    type_: u32,
    _cap_pad: [u32; 2],
    numerator: u32,
    denominator: u32,
    _rest: [u8; 184],
}

#[repr(C)]
struct V4l2RequestBuffers {
    count: u32,
    type_: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C, align(8))]
struct V4l2Buffer {
    index: u32,
    type_: u32,
    _mid: [u8; 52],
    memory: u32,
    m_offset: u32,
    _m_pad: u32,
    length: u32,
    _tail: [u8; 12],
}

const _: () = assert!(size_of::<V4l2Capability>() == 104);
const _: () = assert!(offset_of!(V4l2Capability, capabilities) == 84);
const _: () = assert!(offset_of!(V4l2Capability, device_caps) == 88);
const _: () = assert!(size_of::<V4l2Format>() == 208);
const _: () = assert!(offset_of!(V4l2Format, width) == 8);
const _: () = assert!(offset_of!(V4l2Format, bytesperline) == 24);
const _: () = assert!(size_of::<V4l2StreamParm>() == 204);
const _: () = assert!(offset_of!(V4l2StreamParm, numerator) == 12);
const _: () = assert!(size_of::<V4l2RequestBuffers>() == 20);
const _: () = assert!(size_of::<V4l2Buffer>() == 88);
const _: () = assert!(offset_of!(V4l2Buffer, memory) == 60);
const _: () = assert!(offset_of!(V4l2Buffer, m_offset) == 64);
const _: () = assert!(offset_of!(V4l2Buffer, length) == 72);

fn xioctl<T>(fd: libc::c_int, request: libc::c_ulong, arg: &mut T) -> libc::c_int {
    loop {
        let r = unsafe { libc::ioctl(fd, request as libc::Ioctl, (arg as *mut T).cast::<libc::c_void>()) };
        if r == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return r;
    }
}

struct MappedV4l2Buffer {
    start: *mut libc::c_void,
    length: usize,
}

impl Drop for MappedV4l2Buffer {
    fn drop(&mut self) {
        if !self.start.is_null() && self.start != libc::MAP_FAILED {
            unsafe {
                libc::munmap(self.start, self.length);
            }
        }
    }
}

struct V4l2DeviceGuard {
    fd: libc::c_int,
    streaming: bool,
    bufs: Vec<MappedV4l2Buffer>,
}

impl Drop for V4l2DeviceGuard {
    fn drop(&mut self) {
        if self.streaming {
            let mut off_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            let _ = xioctl(self.fd, VIDIOC_STREAMOFF, &mut off_type);
        }
        self.bufs.clear();
        if self.fd >= 0 {
            unsafe {
                libc::close(self.fd);
            }
        }
    }
}

pub fn run_v4l2_mode(cfg: &mut CamRingConfig) -> Result<CaptureOutcome, String> {
    let dev_path = cfg
        .device
        .clone()
        .ok_or_else(|| "missing V4L2 device path".to_string())?;
    let cdev = CString::new(dev_path.as_bytes())
        .map_err(|e| format!("invalid V4L2 device path {dev_path}: {e}"))?;
    let vfd = unsafe { libc::open(cdev.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
    if vfd < 0 {
        return Err(format!(
            "open V4L2 device {dev_path} failed: {}",
            io::Error::last_os_error()
        ));
    }

    let mut guard = V4l2DeviceGuard {
        fd: vfd,
        streaming: false,
        bufs: Vec::new(),
    };

    let mut cap: V4l2Capability = unsafe { std::mem::zeroed() };
    if xioctl(vfd, VIDIOC_QUERYCAP, &mut cap) != 0 {
        return Err(format!(
            "VIDIOC_QUERYCAP failed on {dev_path}: {}",
            io::Error::last_os_error()
        ));
    }
    let caps = if (cap.capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
        cap.device_caps
    } else {
        cap.capabilities
    };
    if (caps & V4L2_CAP_VIDEO_CAPTURE) == 0 || (caps & V4L2_CAP_STREAMING) == 0 {
        return Err(format!(
            "{dev_path} lacks V4L2 video capture + MMAP streaming"
        ));
    }

    let mut fmt: V4l2Format = unsafe { std::mem::zeroed() };
    fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    fmt.width = cfg.width;
    fmt.height = cfg.height;
    fmt.field = V4L2_FIELD_NONE;
    fmt.pixelformat = match cfg.fourcc {
        FourccKind::Yuyv => V4L2_PIX_FMT_YUYV,
        FourccKind::Bgra => V4L2_PIX_FMT_ABGR32,
    };

    let supported_pf = |pf: u32| {
        pf == V4L2_PIX_FMT_YUYV || pf == V4L2_PIX_FMT_ABGR32 || pf == V4L2_PIX_FMT_BGR32
    };
    if xioctl(vfd, VIDIOC_S_FMT, &mut fmt) != 0 || !supported_pf(fmt.pixelformat) {
        fmt = unsafe { std::mem::zeroed() };
        fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        fmt.width = cfg.width;
        fmt.height = cfg.height;
        fmt.field = V4L2_FIELD_ANY;
        fmt.pixelformat = V4L2_PIX_FMT_YUYV;
        if xioctl(vfd, VIDIOC_S_FMT, &mut fmt) != 0 {
            return Err(format!(
                "VIDIOC_S_FMT failed on {dev_path}: {}",
                io::Error::last_os_error()
            ));
        }
    }

    if !supported_pf(fmt.pixelformat) {
        return Err(format!(
            "unsupported negotiated V4L2 pixelformat 0x{:08x}",
            fmt.pixelformat
        ));
    }
    if cfg.fourcc == FourccKind::Yuyv && fmt.pixelformat != V4L2_PIX_FMT_YUYV {
        return Err(format!("device {dev_path} did not negotiate YUYV"));
    }

    cfg.width = fmt.width;
    cfg.height = fmt.height;
    let src_bpl = if fmt.bytesperline != 0 {
        fmt.bytesperline as usize
    } else {
        (cfg.width as usize) * if fmt.pixelformat == V4L2_PIX_FMT_YUYV { 2 } else { 4 }
    };

    if cfg.fps > 0 {
        let mut parm: V4l2StreamParm = unsafe { std::mem::zeroed() };
        parm.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        parm.numerator = 1;
        parm.denominator = cfg.fps;
        let _ = xioctl(vfd, VIDIOC_S_PARM, &mut parm);
    }

    let mut ring = RingState::init(cfg, ONIXCAM_FLAG_V4L2)?;

    let mut req: V4l2RequestBuffers = unsafe { std::mem::zeroed() };
    req.count = ONIXCAM_V4L2_BUFFERS as u32;
    req.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    req.memory = V4L2_MEMORY_MMAP;
    if xioctl(vfd, VIDIOC_REQBUFS, &mut req) != 0 || req.count < 2 {
        return Err(format!(
            "VIDIOC_REQBUFS failed on {dev_path}: {}",
            io::Error::last_os_error()
        ));
    }

    let num_bufs = (req.count as usize).min(ONIXCAM_V4L2_BUFFERS);
    for i in 0..num_bufs {
        let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
        buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        buf.index = i as u32;
        if xioctl(vfd, VIDIOC_QUERYBUF, &mut buf) != 0 {
            return Err(format!(
                "VIDIOC_QUERYBUF[{i}] failed: {}",
                io::Error::last_os_error()
            ));
        }
        let start = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                buf.length as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                vfd,
                libc::off_t::from(buf.m_offset),
            )
        };
        if start == libc::MAP_FAILED {
            return Err(format!(
                "mmap V4L2 buffer[{i}] failed: {}",
                io::Error::last_os_error()
            ));
        }
        guard.bufs.push(MappedV4l2Buffer {
            start,
            length: buf.length as usize,
        });
        if xioctl(vfd, VIDIOC_QBUF, &mut buf) != 0 {
            return Err(format!(
                "VIDIOC_QBUF[{i}] failed: {}",
                io::Error::last_os_error()
            ));
        }
    }

    let mut btype = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    if xioctl(vfd, VIDIOC_STREAMON, &mut btype) != 0 {
        return Err(format!(
            "VIDIOC_STREAMON failed: {}",
            io::Error::last_os_error()
        ));
    }
    guard.streaming = true;

    let mut seq: u64 = 0;
    let mut last_checksum: u64 = 0;
    let mut last_ts: u64 = 0;
    let mut last_slot: u32 = 0;
    let stride = ring.stride();

    while !signal_stop_requested() && (cfg.max_frames == 0 || seq < cfg.max_frames) {
        let mut pfd = libc::pollfd {
            fd: vfd,
            events: libc::POLLIN,
            revents: 0,
        };
        let prc = unsafe { libc::poll(&mut pfd, 1, 200) };
        if prc < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(format!(
                "poll({dev_path}) failed: {}",
                io::Error::last_os_error()
            ));
        }
        if prc == 0 {
            continue;
        }

        let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
        buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        if xioctl(vfd, VIDIOC_DQBUF, &mut buf) != 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EAGAIN) {
                continue;
            }
            return Err(format!(
                "VIDIOC_DQBUF failed: {}",
                io::Error::last_os_error()
            ));
        }

        if let Some(mapped) = guard.bufs.get(buf.index as usize) {
            let slot = (seq % u64::from(cfg.slots)) as u32;
            let src_slice =
                unsafe { std::slice::from_raw_parts(mapped.start.cast::<u8>(), mapped.length) };
            let dst_slice = ring.slot_slice_mut(slot);

            if cfg.fourcc == FourccKind::Bgra && fmt.pixelformat == V4L2_PIX_FMT_YUYV {
                convert_yuyv_to_bgra(src_slice, src_bpl, dst_slice, cfg.width, cfg.height, stride);
            } else {
                let copy_row = (stride as usize).min(src_bpl);
                for y in 0..cfg.height as usize {
                    let dst_off = y * (stride as usize);
                    let src_off = y * src_bpl;
                    if src_off + copy_row <= src_slice.len()
                        && dst_off + copy_row <= dst_slice.len()
                    {
                        dst_slice[dst_off..dst_off + copy_row]
                            .copy_from_slice(&src_slice[src_off..src_off + copy_row]);
                    }
                }
            }

            seq += 1;
            last_slot = slot;
            last_ts = now_monotonic_ns();
            last_checksum = ring.publish_slot(slot, seq, last_ts);
        }

        if xioctl(vfd, VIDIOC_QBUF, &mut buf) != 0 {
            return Err(format!(
                "re-queue VIDIOC_QBUF failed: {}",
                io::Error::last_os_error()
            ));
        }
    }

    let outcome = CaptureOutcome {
        frames_written: seq,
        last_seq: seq,
        last_slot,
        last_ts_ns: last_ts,
        last_checksum,
        width: cfg.width,
        height: cfg.height,
        stride: ring.stride(),
        frame_bytes: ring.frame_bytes(),
        map_size: ring.map_size(),
    };
    ring.close();
    Ok(outcome)
}

// ---------- ONIXCAM1 Header Inspection & Payload Reader ----------

#[must_use]
pub fn parse_cam_ring_header(ring_path: &Path) -> Value {
    let abs = expand_and_abs(&ring_path.to_string_lossy());
    let abs_str = abs.to_string_lossy().into_owned();
    if !abs.is_file() {
        return json!({
            "exists": false,
            "valid": false,
            "path": abs_str,
            "error": "ring file does not exist",
        });
    }

    let meta = match fs::metadata(&abs) {
        Ok(m) => m,
        Err(e) => {
            return json!({
                "exists": true,
                "valid": false,
                "path": abs_str,
                "error": e.to_string(),
            });
        }
    };
    let file_bytes = meta.len();
    if file_bytes < u64::from(ONIXCAM_HEADER_SIZE) {
        return json!({
            "exists": true,
            "valid": false,
            "path": abs_str,
            "file_bytes": file_bytes,
            "error": format!("ring file smaller than {ONIXCAM_HEADER_SIZE}-byte ONIXCAM1 header"),
        });
    }

    let mut raw = [0u8; 64];
    match File::open(&abs).and_then(|mut f| f.read_exact(&mut raw)) {
        Ok(()) => {}
        Err(e) => {
            return json!({
                "exists": true,
                "valid": false,
                "path": abs_str,
                "error": e.to_string(),
            });
        }
    }

    let magic = &raw[0..8];
    let version = u32::from_le_bytes(raw[8..12].try_into().expect("4 bytes"));
    let header_size = u32::from_le_bytes(raw[12..16].try_into().expect("4 bytes"));
    let width = u32::from_le_bytes(raw[16..20].try_into().expect("4 bytes"));
    let height = u32::from_le_bytes(raw[20..24].try_into().expect("4 bytes"));
    let stride = u32::from_le_bytes(raw[24..28].try_into().expect("4 bytes"));
    let fourcc_raw = &raw[28..32];
    let ring_slots = u32::from_le_bytes(raw[32..36].try_into().expect("4 bytes"));
    let frame_bytes = u32::from_le_bytes(raw[36..40].try_into().expect("4 bytes"));
    let seq = u64::from_le_bytes(raw[40..48].try_into().expect("8 bytes"));
    let timestamp_ns = u64::from_le_bytes(raw[48..56].try_into().expect("8 bytes"));
    let active_slot = u32::from_le_bytes(raw[56..60].try_into().expect("4 bytes"));
    let flags = u32::from_le_bytes(raw[60..64].try_into().expect("4 bytes"));

    let fourcc = String::from_utf8_lossy(fourcc_raw).into_owned();
    let expected_bpp: u64 = match fourcc.as_str() {
        "BGRA" => 4,
        "YUYV" => 2,
        _ => 0,
    };
    let expected_stride = u64::from(width) * expected_bpp;
    let expected_frame_bytes = u64::from(stride) * u64::from(height);
    let min_total_bytes =
        u64::from(header_size) + u64::from(frame_bytes) * u64::from(ring_slots);

    let mut errors: Vec<String> = Vec::new();
    if magic != ONIXCAM_MAGIC {
        errors.push(format!("bad magic {magic:?} (expected {ONIXCAM_MAGIC:?})"));
    }
    if version != 1 {
        errors.push(format!("unsupported version {version} (expected 1)"));
    }
    if header_size != ONIXCAM_HEADER_SIZE {
        errors.push(format!(
            "unexpected header_size {header_size} (expected {ONIXCAM_HEADER_SIZE})"
        ));
    }
    if width == 0 || height == 0 {
        errors.push(format!("invalid dimensions {width}x{height}"));
    }
    if expected_bpp == 0 {
        errors.push(format!("unsupported fourcc {fourcc:?}"));
    } else if u64::from(stride) != expected_stride {
        errors.push(format!("stride {stride} != expected {expected_stride}"));
    }
    if ring_slots == 0 || ring_slots > ONIXCAM_MAX_SLOTS {
        errors.push(format!("invalid ring_slots {ring_slots}"));
    }
    if u64::from(frame_bytes) != expected_frame_bytes || frame_bytes == 0 {
        errors.push(format!(
            "frame_bytes {frame_bytes} != stride*height ({expected_frame_bytes})"
        ));
    }
    if ring_slots > 0 && active_slot >= ring_slots {
        errors.push(format!(
            "active_slot {active_slot} out of range [0..{}]",
            ring_slots - 1
        ));
    }
    if file_bytes < min_total_bytes {
        errors.push(format!(
            "file_bytes {file_bytes} < required {min_total_bytes}"
        ));
    }

    json!({
        "exists": true,
        "valid": errors.is_empty(),
        "errors": errors,
        "path": abs_str,
        "magic": String::from_utf8_lossy(magic),
        "version": version,
        "header_size": header_size,
        "width": width,
        "height": height,
        "stride": stride,
        "fourcc": fourcc,
        "ring_slots": ring_slots,
        "frame_bytes": frame_bytes,
        "seq": seq,
        "timestamp_ns": timestamp_ns,
        "active_slot": active_slot,
        "flags": flags,
        "is_v4l2": (flags & ONIXCAM_FLAG_V4L2) != 0,
        "is_pattern": (flags & ONIXCAM_FLAG_PATTERN) != 0,
        "producer_running": (flags & ONIXCAM_FLAG_RUNNING) != 0,
        "file_bytes": file_bytes,
    })
}

const MAX_CAM_RING_PAYLOAD_BYTES: u64 = 64 * 1024 * 1024;

pub fn read_cam_ring_active_payload(ring_path: &Path, hdr: &Value) -> io::Result<Vec<u8>> {
    let header_size = hdr["header_size"].as_u64().unwrap_or(64);
    let active_slot = hdr["active_slot"].as_u64().unwrap_or(0);
    let frame_bytes = hdr["frame_bytes"].as_u64().unwrap_or(0);
    if frame_bytes == 0 || frame_bytes > MAX_CAM_RING_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "frame_bytes {frame_bytes} out of valid range (1..={MAX_CAM_RING_PAYLOAD_BYTES})"
            ),
        ));
    }
    let slot_offset = active_slot
        .checked_mul(frame_bytes)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "slot offset overflow"))?;
    let offset = header_size
        .checked_add(slot_offset)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "payload offset overflow"))?;
    let length = usize::try_from(frame_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame_bytes overflow"))?;
    let mut file = File::open(ring_path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut data = vec![0u8; length];
    file.read_exact(&mut data)?;
    Ok(data)
}

#[must_use]
pub fn find_cam_ring_bin(override_path: Option<&str>) -> Option<String> {
    if let Some(ov) = override_path {
        let abs = expand_and_abs(ov);
        return is_executable_file(&abs).then(|| abs.to_string_lossy().into_owned());
    }
    if let Ok(exe) = env::current_exe() {
        let resolved: PathBuf = fs::canonicalize(&exe).unwrap_or(exe);
        if let Some(parent) = resolved.parent() {
            let sibling = parent.join("onix-ios-cam-ring");
            if is_executable_file(&sibling) {
                return Some(sibling.to_string_lossy().into_owned());
            }
        }
    }
    which("onix-ios-cam-ring")
}
