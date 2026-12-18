// SPDX-License-Identifier: Apache-2.0

//! SFBR v3 shared-memory ring reader & synthetic writer, crop/chrome-trim
//! geometry, dynamic `onix-ios-scenes-v1` region file watcher, clockwise BGRA
//! rotation, inverse rotation coordinate/delta remapping, and RGB PNG encoder.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::atomic::{Ordering, fence};
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use onix_darwin_core::proto::{clamp01, round_nonneg_double};
use onix_darwin_core::time::now_realtime_ns;
use onix_darwin_core::{
    DEFAULT_TRIM_BOT_PCT_LANDSCAPE, DEFAULT_TRIM_BOT_PCT_PORTRAIT, DEFAULT_TRIM_BOT_PCT_TABLET,
    DEFAULT_TRIM_TOP_PCT_LANDSCAPE, DEFAULT_TRIM_TOP_PCT_PORTRAIT, DEFAULT_TRIM_TOP_PCT_TABLET,
    SFBR_HEADER_SIZE, SFBR_OFF_LATEST, SFBR_OFF_SEQ, SFBR_OFF_SLOT_BYTES, SFBR_OFF_SLOT_DESCS,
    SFBR_OFF_SLOTS, SFBR_OFF_VERSION, SFBR_OFF_WANT_NS, SFBR_SLOT_DESC_SIZE, SFBR_WANT_HORIZON_NS,
    SFBR_WANT_VERSION,
};
use serde_json::{Value, json};

pub const SFBR_MAGIC: [u8; 4] = *b"SFBR";
pub const SFBR_WANT_RENEW_SEC: f64 = 0.25;
pub const SCENES_SCHEMA: &str = "onix-ios-scenes-v1";
pub const REGION_POLL_INTERVAL_SEC: f64 = 0.1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl CropRect {
    #[must_use]
    pub fn to_json(self) -> Value {
        json!({ "x": self.x, "y": self.y, "w": self.w, "h": self.h })
    }
}

pub fn parse_crop_spec(spec: Option<&str>) -> Result<Option<CropRect>, String> {
    let Some(raw) = spec.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(format!("--crop must be X,Y,W,H (got {raw:?})"));
    }
    let vals: Vec<i64> = parts
        .iter()
        .map(|p| p.parse::<i64>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| format!("--crop must contain 4 integers X,Y,W,H (got {raw:?})"))?;
    let (cx, cy, cw, ch) = (vals[0], vals[1], vals[2], vals[3]);
    if cx < 0 || cy < 0 || cw <= 0 || ch <= 0 {
        return Err(format!(
            "--crop requires X>=0, Y>=0, W>0, H>0 (got {raw:?})"
        ));
    }
    Ok(Some(CropRect {
        x: cx as u32,
        y: cy as u32,
        w: cw as u32,
        h: ch as u32,
    }))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CropConfig {
    pub crop: Option<CropRect>,
    pub trim_chrome: bool,
    pub trim_top_pct: Option<f64>,
    pub trim_bottom_pct: Option<f64>,
}

impl CropConfig {
    pub fn new(
        crop: Option<CropRect>,
        trim_chrome: bool,
        trim_top_pct: Option<f64>,
        trim_bottom_pct: Option<f64>,
    ) -> Result<Self, String> {
        if let Some(t) = trim_top_pct
            && !(0.0..100.0).contains(&t)
        {
            return Err(format!("--trim-top-pct must be in [0, 100), got {t}"));
        }
        if let Some(b) = trim_bottom_pct
            && !(0.0..100.0).contains(&b)
        {
            return Err(format!("--trim-bottom-pct must be in [0, 100), got {b}"));
        }
        Ok(Self {
            crop,
            trim_chrome,
            trim_top_pct,
            trim_bottom_pct,
        })
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.crop.is_some() || self.trim_chrome
    }

    #[must_use]
    pub fn resolve(&self, src_w: u32, src_h: u32) -> CropRect {
        let sw = src_w.max(1);
        let sh = src_h.max(1);
        if let Some(c) = self.crop {
            let x = c.x.min(sw - 1);
            let y = c.y.min(sh - 1);
            let w = c.w.min(sw - x).max(1);
            let h = c.h.min(sh - y).max(1);
            return CropRect { x, y, w, h };
        }
        if self.trim_chrome {
            let is_portrait = sh > sw;
            let is_tablet_portrait = is_portrait && ((sh as f64) / (sw as f64)) < 1.8;
            let (default_top, default_bot) = if is_tablet_portrait {
                (DEFAULT_TRIM_TOP_PCT_TABLET, DEFAULT_TRIM_BOT_PCT_TABLET)
            } else if is_portrait {
                (DEFAULT_TRIM_TOP_PCT_PORTRAIT, DEFAULT_TRIM_BOT_PCT_PORTRAIT)
            } else {
                (
                    DEFAULT_TRIM_TOP_PCT_LANDSCAPE,
                    DEFAULT_TRIM_BOT_PCT_LANDSCAPE,
                )
            };
            let top_pct = self.trim_top_pct.unwrap_or(default_top);
            let bot_pct = self.trim_bottom_pct.unwrap_or(default_bot);
            let mut top_px = round_nonneg_double((sh as f64) * (top_pct / 100.0)) as u32;
            let mut bot_px = round_nonneg_double((sh as f64) * (bot_pct / 100.0)) as u32;
            if top_px.saturating_add(bot_px) >= sh {
                top_px = top_px.min(sh.saturating_sub(1));
                bot_px = bot_px.min(sh.saturating_sub(1).saturating_sub(top_px));
            }
            return CropRect {
                x: 0,
                y: top_px,
                w: sw,
                h: sh - top_px - bot_px,
            };
        }
        CropRect {
            x: 0,
            y: 0,
            w: sw,
            h: sh,
        }
    }

    #[must_use]
    pub fn format_crop_json(&self, rect: Option<CropRect>) -> Value {
        if !self.is_active() {
            return Value::Null;
        }
        match rect.or(self.crop) {
            Some(r) => r.to_json(),
            None => Value::Null,
        }
    }
}

fn parse_scene_rect(entry: &Value) -> Option<CropRect> {
    let obj = entry.as_object()?;
    let mut vals = [0i64; 4];
    for (i, k) in ["x", "y", "w", "h"].iter().enumerate() {
        let v = obj.get(*k)?;
        if v.is_boolean() {
            return None;
        }
        let f = v.as_f64()?;
        if !f.is_finite() {
            return None;
        }
        vals[i] = f.round_ties_even() as i64;
    }
    if vals[0] < 0 || vals[1] < 0 || vals[2] <= 0 || vals[3] <= 0 {
        return None;
    }
    Some(CropRect {
        x: vals[0] as u32,
        y: vals[1] as u32,
        w: vals[2] as u32,
        h: vals[3] as u32,
    })
}

/// Lightweight mtime/inode-based watcher for `onix-ios-scenes-v1` JSON files.
pub struct RegionFileWatcher {
    pub region_file: PathBuf,
    pub scene_id: String,
    poll_interval: Duration,
    last_check: Option<Instant>,
    last_stat_sig: Option<(u64, u64, i64, u64)>,
    pub current_rect: Option<CropRect>,
    pub scene_title: Option<String>,
    pub valid_reads: u64,
    pub parse_errors: u64,
}

impl RegionFileWatcher {
    #[must_use]
    pub fn new(region_file: impl Into<PathBuf>, scene_id: impl Into<String>) -> Self {
        Self::with_interval(region_file, scene_id, REGION_POLL_INTERVAL_SEC)
    }

    #[must_use]
    pub fn with_interval(
        region_file: impl Into<PathBuf>,
        scene_id: impl Into<String>,
        poll_interval_sec: f64,
    ) -> Self {
        Self {
            region_file: region_file.into(),
            scene_id: scene_id.into(),
            poll_interval: Duration::from_secs_f64(poll_interval_sec.max(0.01)),
            last_check: None,
            last_stat_sig: None,
            current_rect: None,
            scene_title: None,
            valid_reads: 0,
            parse_errors: 0,
        }
    }

    /// Check whether `region_file` changed on disk and update `current_rect` if valid.
    pub fn poll(&mut self, force: bool) -> (bool, Option<CropRect>) {
        let now = Instant::now();
        if !force
            && let Some(prev) = self.last_check
            && now.duration_since(prev) < self.poll_interval
        {
            return (false, self.current_rect);
        }
        self.last_check = Some(now);

        let Ok(meta) = fs::metadata(&self.region_file) else {
            return (false, self.current_rect);
        };
        let sig = (
            meta.dev(),
            meta.ino(),
            meta.mtime()
                .saturating_mul(1_000_000_000)
                .saturating_add(meta.mtime_nsec()),
            meta.size(),
        );
        if !force && self.last_stat_sig == Some(sig) {
            return (false, self.current_rect);
        }

        let Ok(content) = fs::read_to_string(&self.region_file) else {
            self.parse_errors += 1;
            return (false, self.current_rect);
        };
        let Ok(doc) = serde_json::from_str::<Value>(&content) else {
            self.parse_errors += 1;
            return (false, self.current_rect);
        };
        let Some(obj) = doc.as_object() else {
            self.parse_errors += 1;
            return (false, self.current_rect);
        };

        if let Some(schema) = obj.get("schema")
            && !schema.is_null()
            && schema.as_str() != Some(SCENES_SCHEMA)
        {
            self.parse_errors += 1;
            return (false, self.current_rect);
        }

        let Some(scenes) = obj.get("scenes").and_then(Value::as_object) else {
            self.parse_errors += 1;
            return (false, self.current_rect);
        };

        let Some(entry) = scenes.get(&self.scene_id) else {
            self.last_stat_sig = Some(sig);
            return (false, self.current_rect);
        };
        let Some(rect) = parse_scene_rect(entry) else {
            self.last_stat_sig = Some(sig);
            return (false, self.current_rect);
        };

        self.last_stat_sig = Some(sig);
        self.valid_reads += 1;
        if let Some(title) = entry.get("title").and_then(Value::as_str) {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                self.scene_title = Some(trimmed.to_string());
            }
        }
        let changed = self.current_rect != Some(rect);
        self.current_rect = Some(rect);
        (changed, self.current_rect)
    }
}

#[must_use]
pub fn is_valid_rotation(deg: i32) -> bool {
    matches!(deg, 0 | 90 | 180 | 270)
}

pub fn resolve_rotation(
    rotate: Option<i32>,
    landscape: bool,
    crop_w: u32,
    crop_h: u32,
) -> Result<i32, String> {
    if let Some(deg) = rotate {
        if !is_valid_rotation(deg) {
            return Err(format!(
                "--rotate must be one of 0, 90, 180, 270 (got {deg})"
            ));
        }
        return Ok(deg);
    }
    if landscape && crop_h > crop_w {
        return Ok(90);
    }
    Ok(0)
}

pub fn rotated_dimensions(width: u32, height: u32, deg: i32) -> Result<(u32, u32), String> {
    match deg {
        90 | 270 => Ok((height, width)),
        0 | 180 => Ok((width, height)),
        _ => Err(format!("unsupported rotation angle: {deg}")),
    }
}

#[must_use]
pub fn inverse_rotate_point(wx: f64, wy: f64, deg: i32) -> (f64, f64) {
    let nx = clamp01(wx);
    let ny = clamp01(wy);
    match deg {
        90 => (ny, clamp01(1.0 - nx)),
        180 => (clamp01(1.0 - nx), clamp01(1.0 - ny)),
        270 => (clamp01(1.0 - ny), nx),
        _ => (nx, ny),
    }
}

#[must_use]
pub fn inverse_rotate_delta(dx: f64, dy: f64, deg: i32) -> (f64, f64) {
    match deg {
        90 => (dy, -dx),
        180 => (-dx, -dy),
        270 => (-dy, dx),
        _ => (dx, dy),
    }
}

pub fn crop_bgra(bgra: &[u8], src_w: u32, src_h: u32, rect: CropRect) -> Vec<u8> {
    if rect.x == 0 && rect.y == 0 && rect.w == src_w && rect.h == src_h {
        return bgra.to_vec();
    }
    let src_stride = (src_w as usize) * 4;
    let dst_stride = (rect.w as usize) * 4;
    let x_off = (rect.x as usize) * 4;
    let mut out = vec![0u8; dst_stride * (rect.h as usize)];
    for row in 0..(rect.h as usize) {
        let s_off = ((rect.y as usize) + row) * src_stride + x_off;
        let d_off = row * dst_stride;
        out[d_off..d_off + dst_stride].copy_from_slice(&bgra[s_off..s_off + dst_stride]);
    }
    out
}

/// Rotate tightly packed BGRA8888 pixels clockwise by 0, 90, 180, or 270 degrees.
pub fn rotate_bgra(bgra: &[u8], width: u32, height: u32, deg: i32) -> Result<(u32, u32, Vec<u8>), String> {
    if !is_valid_rotation(deg) {
        return Err(format!("unsupported rotation angle: {deg}"));
    }
    if deg == 0 || width == 0 || height == 0 {
        return Ok((width, height, bgra.to_vec()));
    }
    let w = width as usize;
    let h = height as usize;
    let expected = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| format!("BGRA size overflow for {width}x{height}"))?;
    if bgra.len() != expected {
        return Err(format!(
            "expected {expected} BGRA bytes for {width}x{height}, got {}",
            bgra.len()
        ));
    }

    let mut out = vec![0u8; expected];
    let (out_w, out_h) = match deg {
        180 => {
            let total_px = w * h;
            for i in 0..total_px {
                let s = (total_px - 1 - i) * 4;
                let d = i * 4;
                out[d..d + 4].copy_from_slice(&bgra[s..s + 4]);
            }
            (width, height)
        }
        90 => {
            // (dx, dy) <- src(dy, h - 1 - dx); out_w = h, out_h = w
            for dy in 0..w {
                let d_row = dy * h;
                for dx in 0..h {
                    let sy = h - 1 - dx;
                    let s = (sy * w + dy) * 4;
                    let d = (d_row + dx) * 4;
                    out[d..d + 4].copy_from_slice(&bgra[s..s + 4]);
                }
            }
            (height, width)
        }
        270 => {
            // (dx, dy) <- src(w - 1 - dy, dx); out_w = h, out_h = w
            for dy in 0..w {
                let sx = w - 1 - dy;
                let d_row = dy * h;
                for dx in 0..h {
                    let s = (dx * w + sx) * 4;
                    let d = (d_row + dx) * 4;
                    out[d..d + 4].copy_from_slice(&bgra[s..s + 4]);
                }
            }
            (height, width)
        }
        _ => unreachable!(),
    };
    Ok((out_w, out_h, out))
}

/* ---------- RGB PNG encoder (color_type=2, zlib deflate via flate2) ---------- */

const fn make_crc32_table() -> [u32; 256] {
    ::onix_darwin_core::vein_shared::make_crc32_table()
}

const PNG_CRC32_TABLE: [u32; 256] = make_crc32_table();

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = PNG_CRC32_TABLE[((crc ^ (b as u32)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc = 0xFFFF_FFFFu32;
    crc = crc32_update(crc, chunk_type);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(crc ^ 0xFFFF_FFFFu32).to_be_bytes());
}

/// Encode tightly packed BGRA8888 pixels to a valid 8-bit RGB PNG (color_type=2)
/// matching Python `bgra_to_png(width, height, bgra, compress_level=1)`.
pub fn bgra_to_png(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err(format!("invalid PNG dimensions: {width}x{height}"));
    }
    let w = width as usize;
    let h = height as usize;
    let expected = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| format!("invalid PNG dimensions: {width}x{height}"))?;
    if bgra.len() != expected {
        return Err(format!(
            "expected {expected} BGRA bytes for {width}x{height}, got {}",
            bgra.len()
        ));
    }

    let row_rgb = w * 3;
    let row_png = row_rgb + 1;
    let mut raw = vec![0u8; row_png * h];
    for y in 0..h {
        let s_row = &bgra[y * w * 4..(y + 1) * w * 4];
        let d_row = &mut raw[y * row_png..(y + 1) * row_png];
        d_row[0] = 0; // filter None
        for x in 0..w {
            d_row[1 + x * 3] = s_row[x * 4 + 2]; // R
            d_row[1 + x * 3 + 1] = s_row[x * 4 + 1]; // G
            d_row[1 + x * 3 + 2] = s_row[x * 4]; // B
        }
    }

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&raw)
        .map_err(|e| format!("zlib write failed: {e}"))?;
    let idat = enc
        .finish()
        .map_err(|e| format!("zlib finish failed: {e}"))?;

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // color type RGB

    let mut png = Vec::with_capacity(8 + 25 + 12 + idat.len() + 12);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &idat);
    push_png_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

/* ---------- Synthetic SFBR v3 writer ---------- */

#[must_use]
pub fn make_synthetic_bgra(width: u32, height: u32, frame_idx: u64) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let shift = ((frame_idx.wrapping_mul(11)) & 0xFF) as u8;
    let mut row = vec![0u8; w * 4];
    for x in 0..w {
        let b = (x as u8).wrapping_add(shift);
        let g = (x.wrapping_mul(3) as u8) ^ shift;
        let r = 255u8.wrapping_sub(b);
        let off = x * 4;
        row[off] = b;
        row[off + 1] = g;
        row[off + 2] = r;
        row[off + 3] = 0xFF;
    }

    let stride = w * 4;
    let mut out = vec![0u8; stride * h];
    let bar = ((frame_idx.wrapping_mul(7)) % (h.max(1) as u64)) as isize;
    let mut bar_row = vec![0u8; stride];
    for px in bar_row.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&[0x20, 0xE0, 0xFF, 0xFF]);
    }
    for y in 0..h {
        let dst = &mut out[y * stride..(y + 1) * stride];
        if ((y as isize) - bar).abs() < 3 {
            dst.copy_from_slice(&bar_row);
        } else {
            dst.copy_from_slice(&row);
        }
    }
    out
}

pub struct SyntheticSfbrWriter {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub slots: u32,
    pub stride: u32,
    pub slot_bytes: u32,
    total_size: usize,
    pub seq: u64,
    _file: File,
    mm_ptr: *mut u8,
}

unsafe impl Send for SyntheticSfbrWriter {}

impl Drop for SyntheticSfbrWriter {
    fn drop(&mut self) {
        if !self.mm_ptr.is_null() && self.total_size > 0 {
            unsafe {
                libc::munmap(self.mm_ptr.cast::<libc::c_void>(), self.total_size);
            }
            self.mm_ptr = std::ptr::null_mut();
        }
    }
}

impl SyntheticSfbrWriter {
    pub fn create(
        path: impl Into<PathBuf>,
        width: u32,
        height: u32,
        slots: u32,
    ) -> Result<Self, String> {
        let path = path.into();
        let w = width.max(1);
        let h = height.max(1);
        let slots = slots.max(1);
        let stride = (w * 4).div_ceil(64) * 64 + 64;
        let slot_bytes = stride * h;
        let total_size = SFBR_HEADER_SIZE + (slots as usize) * (slot_bytes as usize);

        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create parent dir for {}: {e}", path.display()))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("open synthetic SFBR {}: {e}", path.display()))?;
        file.set_len(total_size as u64)
            .map_err(|e| format!("truncate synthetic SFBR {}: {e}", path.display()))?;

        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                total_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(format!("mmap synthetic SFBR {} failed", path.display()));
        }

        let mm_ptr = mapped as *mut u8;
        unsafe {
            volatile_copy_to_shm(mm_ptr, 0, &SFBR_MAGIC);
            volatile_write_u32_le(mm_ptr, SFBR_OFF_VERSION, SFBR_WANT_VERSION);
            volatile_write_u32_le(mm_ptr, SFBR_OFF_SLOTS, slots);
            volatile_write_u32_le(mm_ptr, SFBR_OFF_SLOT_BYTES, slot_bytes);
            volatile_write_u64_le(mm_ptr, SFBR_OFF_SEQ, 0);
            volatile_write_u32_le(mm_ptr, SFBR_OFF_LATEST, 0);
            volatile_write_u64_le(mm_ptr, SFBR_OFF_WANT_NS, 0);
            volatile_write_u64_le(mm_ptr, 56, 0);
        }
        fence(Ordering::Release);

        Ok(Self {
            path,
            width: w,
            height: h,
            slots,
            stride,
            slot_bytes,
            total_size,
            seq: 0,
            _file: file,
            mm_ptr,
        })
    }

    pub fn publish_next(&mut self) -> u64 {
        let next_seq = self.seq + 1;
        let slot_idx = ((next_seq - 1) % (self.slots as u64)) as u32;
        let tight = make_synthetic_bgra(self.width, self.height, next_seq);

        let desc_off = SFBR_OFF_SLOT_DESCS + SFBR_SLOT_DESC_SIZE * (slot_idx as usize);
        // Mark the target slot in-progress (seq=0) BEFORE overwriting pixels so
        // concurrent readers detect any race and retry.
        unsafe {
            volatile_write_u64_le(self.mm_ptr, desc_off, 0);
        }
        fence(Ordering::Release);

        let base = SFBR_HEADER_SIZE + (slot_idx as usize) * (self.slot_bytes as usize);
        let tight_stride = (self.width as usize) * 4;
        let stride = self.stride as usize;
        for y in 0..(self.height as usize) {
            let s_off = y * tight_stride;
            let d_off = base + y * stride;
            unsafe {
                volatile_copy_to_shm(self.mm_ptr, d_off, &tight[s_off..s_off + tight_stride]);
            }
        }

        unsafe {
            volatile_write_u64_le(self.mm_ptr, desc_off + 8, now_realtime_ns());
            volatile_write_u32_le(self.mm_ptr, desc_off + 16, self.width);
            volatile_write_u32_le(self.mm_ptr, desc_off + 20, self.height);
            volatile_write_u32_le(self.mm_ptr, desc_off + 24, self.stride);
            volatile_write_u32_le(self.mm_ptr, desc_off + 28, 0);
        }

        fence(Ordering::Release);
        unsafe {
            volatile_write_u64_le(self.mm_ptr, desc_off, next_seq);
            fence(Ordering::Release);
            volatile_write_u32_le(self.mm_ptr, SFBR_OFF_LATEST, slot_idx);
            volatile_write_u64_le(self.mm_ptr, SFBR_OFF_SEQ, next_seq);
        }
        self.seq = next_seq;
        next_seq
    }
}

/* ---------- SFBR v3 shared-memory ring reader ---------- */

pub struct CroppedFrame {
    pub seq: u64,
    pub src_w: u32,
    pub src_h: u32,
    pub rect: CropRect,
    pub bgra: Vec<u8>,
}

pub struct SfbrRingReader {
    pub path: PathBuf,
    ro_fd: Option<OwnedFd>,
    rw_fd: Option<OwnedFd>,
    mm_ptr: *const u8,
    mm_size: usize,
    file_id: Option<(u64, u64, u64)>,
    last_stamp: Option<Instant>,
    pub want_stamps: u64,
}

unsafe impl Send for SfbrRingReader {}

impl Drop for SfbrRingReader {
    fn drop(&mut self) {
        self.close();
    }
}

impl SfbrRingReader {
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            ro_fd: None,
            rw_fd: None,
            mm_ptr: std::ptr::null(),
            mm_size: 0,
            file_id: None,
            last_stamp: None,
            want_stamps: 0,
        }
    }

    pub fn close(&mut self) {
        if !self.mm_ptr.is_null() && self.mm_size > 0 {
            unsafe {
                libc::munmap(self.mm_ptr as *mut libc::c_void, self.mm_size);
            }
        }
        self.mm_ptr = std::ptr::null();
        self.mm_size = 0;
        self.ro_fd = None;
        self.rw_fd = None;
        self.file_id = None;
        self.last_stamp = None;
    }

    fn ensure_open(&mut self) -> bool {
        if self.path.as_os_str().is_empty() {
            return false;
        }
        if !self.mm_ptr.is_null() {
            let Ok(meta) = fs::metadata(&self.path) else {
                self.close();
                return false;
            };
            let fid = (meta.dev(), meta.ino(), meta.size());
            if self.file_id == Some(fid) {
                return true;
            }
        }
        self.close();
        let Ok(file) = OpenOptions::new().read(true).open(&self.path) else {
            return false;
        };
        let Ok(fmeta) = file.metadata() else {
            return false;
        };
        let fsize = fmeta.size();
        if fsize < SFBR_HEADER_SIZE as u64 {
            return false;
        }
        let Ok(size) = usize::try_from(fsize) else {
            return false;
        };
        let fid = (fmeta.dev(), fmeta.ino(), fsize);
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return false;
        }
        let mm_ptr = mapped as *const u8;
        let mut magic = [0u8; 4];
        unsafe {
            volatile_copy_from_shm(mm_ptr, 0, &mut magic);
        }
        if magic != SFBR_MAGIC {
            unsafe {
                libc::munmap(mapped, size);
            }
            return false;
        }
        self.ro_fd = Some(file.into());
        self.mm_ptr = mm_ptr;
        self.mm_size = size;
        self.file_id = Some(fid);
        self.last_stamp = None;
        true
    }

    pub fn stamp_want(&mut self, force: bool) {
        if self.mm_ptr.is_null() && !self.ensure_open() {
            return;
        }
        if self.mm_size < SFBR_HEADER_SIZE {
            return;
        }
        let version = unsafe { volatile_read_u32_le(self.mm_ptr, SFBR_OFF_VERSION) };
        if version < SFBR_WANT_VERSION {
            return;
        }
        let now = Instant::now();
        if !force
            && let Some(prev) = self.last_stamp
            && now.duration_since(prev) < Duration::from_secs_f64(SFBR_WANT_RENEW_SEC)
        {
            return;
        }
        if self.rw_fd.is_none() {
            let Ok(file) = OpenOptions::new().write(true).open(&self.path) else {
                return;
            };
            self.rw_fd = Some(file.into());
        }
        let Some(ref rw_fd) = self.rw_fd else {
            return;
        };
        let until_ns = now_realtime_ns().saturating_add(SFBR_WANT_HORIZON_NS);
        let raw = until_ns.to_le_bytes();
        let w = unsafe {
            libc::pwrite(
                rw_fd.as_raw_fd(),
                raw.as_ptr().cast::<libc::c_void>(),
                raw.len(),
                SFBR_OFF_WANT_NS as libc::off_t,
            )
        };
        if w == raw.len() as isize {
            self.last_stamp = Some(now);
            self.want_stamps += 1;
        }
    }

    pub fn current_seq(&mut self) -> u64 {
        if !self.ensure_open() {
            return 0;
        }
        self.stamp_want(false);
        let seq = unsafe { volatile_read_u64_le(self.mm_ptr, SFBR_OFF_SEQ) };
        fence(Ordering::Acquire);
        seq
    }

    pub fn peek_dimensions(&mut self) -> Option<(u32, u32)> {
        if !self.ensure_open() {
            return None;
        }
        self.stamp_want(false);
        let slots = unsafe { volatile_read_u32_le(self.mm_ptr, SFBR_OFF_SLOTS) };
        let slot_bytes = unsafe { volatile_read_u32_le(self.mm_ptr, SFBR_OFF_SLOT_BYTES) };
        if slots == 0 || slot_bytes == 0 {
            return None;
        }
        let seq = unsafe { volatile_read_u64_le(self.mm_ptr, SFBR_OFF_SEQ) };
        fence(Ordering::Acquire);
        let latest = unsafe { volatile_read_u32_le(self.mm_ptr, SFBR_OFF_LATEST) };
        if seq == 0 || latest >= slots {
            return None;
        }
        let desc_off = SFBR_OFF_SLOT_DESCS + SFBR_SLOT_DESC_SIZE * (latest as usize);
        if desc_off + SFBR_SLOT_DESC_SIZE > SFBR_HEADER_SIZE {
            return None;
        }
        let sseq = unsafe { volatile_read_u64_le(self.mm_ptr, desc_off) };
        fence(Ordering::Acquire);
        let width = unsafe { volatile_read_u32_le(self.mm_ptr, desc_off + 16) };
        let height = unsafe { volatile_read_u32_le(self.mm_ptr, desc_off + 20) };
        let stride = unsafe { volatile_read_u32_le(self.mm_ptr, desc_off + 24) };
        if sseq == 0 || width == 0 || height == 0 || (stride as u64) < (width as u64) * 4 {
            return None;
        }
        Some((width, height))
    }

    pub fn read_latest_cropped(&mut self, crop_config: Option<&CropConfig>) -> Option<CroppedFrame> {
        if !self.ensure_open() {
            return None;
        }
        self.stamp_want(false);
        let slots = unsafe { volatile_read_u32_le(self.mm_ptr, SFBR_OFF_SLOTS) };
        let slot_bytes = unsafe { volatile_read_u32_le(self.mm_ptr, SFBR_OFF_SLOT_BYTES) };
        if slots == 0 || slot_bytes == 0 {
            return None;
        }

        for _ in 0..4 {
            let seq = unsafe { volatile_read_u64_le(self.mm_ptr, SFBR_OFF_SEQ) };
            fence(Ordering::Acquire);
            let latest = unsafe { volatile_read_u32_le(self.mm_ptr, SFBR_OFF_LATEST) };
            if seq == 0 || latest >= slots {
                return None;
            }
            let desc_off = SFBR_OFF_SLOT_DESCS + SFBR_SLOT_DESC_SIZE * (latest as usize);
            if desc_off + SFBR_SLOT_DESC_SIZE > SFBR_HEADER_SIZE {
                return None;
            }
            let sseq = unsafe { volatile_read_u64_le(self.mm_ptr, desc_off) };
            fence(Ordering::Acquire);
            let width = unsafe { volatile_read_u32_le(self.mm_ptr, desc_off + 16) };
            let height = unsafe { volatile_read_u32_le(self.mm_ptr, desc_off + 20) };
            let stride = unsafe { volatile_read_u32_le(self.mm_ptr, desc_off + 24) };
            fence(Ordering::Acquire);

            let tight_stride = (width as u64).checked_mul(4)?;
            let slot_need = (stride as u64).checked_mul(height as u64)?;
            let base = (SFBR_HEADER_SIZE as u64) + (latest as u64) * (slot_bytes as u64);
            if sseq == 0
                || width == 0
                || height == 0
                || (stride as u64) < tight_stride
                || slot_need > (slot_bytes as u64)
                || base + slot_need > (self.mm_size as u64)
            {
                continue;
            }

            let rect = match crop_config {
                Some(cfg) => cfg.resolve(width, height),
                None => CropRect {
                    x: 0,
                    y: 0,
                    w: width,
                    h: height,
                },
            };

            let base_usize = base as usize;
            let bgra = if rect.x == 0
                && rect.y == 0
                && rect.w == width
                && rect.h == height
                && (stride as u64) == tight_stride
            {
                let total = (tight_stride as usize) * (height as usize);
                let mut out = vec![0u8; total];
                unsafe {
                    volatile_copy_from_shm(self.mm_ptr, base_usize, &mut out);
                }
                out
            } else {
                let row_bytes = (rect.w as usize) * 4;
                let x_off = (rect.x as usize) * 4;
                let mut out = vec![0u8; row_bytes * (rect.h as usize)];
                for row in 0..(rect.h as usize) {
                    let s_off = base_usize + ((rect.y as usize) + row) * (stride as usize) + x_off;
                    let d_off = row * row_bytes;
                    unsafe {
                        volatile_copy_from_shm(
                            self.mm_ptr,
                            s_off,
                            &mut out[d_off..d_off + row_bytes],
                        );
                    }
                }
                out
            };

            fence(Ordering::Acquire);
            let after_sseq = unsafe { volatile_read_u64_le(self.mm_ptr, desc_off) };
            let after_seq = unsafe { volatile_read_u64_le(self.mm_ptr, SFBR_OFF_SEQ) };
            if after_sseq == sseq && after_seq.wrapping_sub(sseq) < slots as u64 {
                return Some(CroppedFrame {
                    seq: sseq,
                    src_w: width,
                    src_h: height,
                    rect,
                    bgra,
                });
            }
        }
        None
    }
}

unsafe fn volatile_read_u32_le(base: *const u8, off: usize) -> u32 {
    let p = unsafe { base.add(off) };
    if (p as usize).is_multiple_of(4) {
        u32::from_le(unsafe { std::ptr::read_volatile(p.cast::<u32>()) })
    } else {
        u32::from_le_bytes(unsafe { std::ptr::read_volatile(p.cast::<[u8; 4]>()) })
    }
}

unsafe fn volatile_read_u64_le(base: *const u8, off: usize) -> u64 {
    let p = unsafe { base.add(off) };
    if (p as usize).is_multiple_of(8) {
        u64::from_le(unsafe { std::ptr::read_volatile(p.cast::<u64>()) })
    } else {
        u64::from_le_bytes(unsafe { std::ptr::read_volatile(p.cast::<[u8; 8]>()) })
    }
}

unsafe fn volatile_write_u32_le(base: *mut u8, off: usize, v: u32) {
    let p = unsafe { base.add(off) };
    if (p as usize).is_multiple_of(4) {
        unsafe { std::ptr::write_volatile(p.cast::<u32>(), v.to_le()) };
    } else {
        unsafe { std::ptr::write_volatile(p.cast::<[u8; 4]>(), v.to_le_bytes()) };
    }
}

unsafe fn volatile_write_u64_le(base: *mut u8, off: usize, v: u64) {
    let p = unsafe { base.add(off) };
    if (p as usize).is_multiple_of(8) {
        unsafe { std::ptr::write_volatile(p.cast::<u64>(), v.to_le()) };
    } else {
        unsafe { std::ptr::write_volatile(p.cast::<[u8; 8]>(), v.to_le_bytes()) };
    }
}

unsafe fn volatile_copy_from_shm(base: *const u8, off: usize, dst: &mut [u8]) {
    let mut i = 0usize;
    let len = dst.len();
    while i + 8 <= len {
        let chunk = unsafe { std::ptr::read_volatile(base.add(off + i).cast::<[u8; 8]>()) };
        dst[i..i + 8].copy_from_slice(&chunk);
        i += 8;
    }
    while i < len {
        dst[i] = unsafe { std::ptr::read_volatile(base.add(off + i)) };
        i += 1;
    }
}

unsafe fn volatile_copy_to_shm(base: *mut u8, off: usize, src: &[u8]) {
    let mut i = 0usize;
    let len = src.len();
    while i + 8 <= len {
        let mut chunk = [0u8; 8];
        chunk.copy_from_slice(&src[i..i + 8]);
        unsafe { std::ptr::write_volatile(base.add(off + i).cast::<[u8; 8]>(), chunk) };
        i += 8;
    }
    while i < len {
        unsafe { std::ptr::write_volatile(base.add(off + i), src[i]) };
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    #[test]
    fn crop_and_trim_chrome_dimensions() {
        assert_eq!(
            parse_crop_spec(Some("20,40,120,80")).expect("parse"),
            Some(CropRect {
                x: 20,
                y: 40,
                w: 120,
                h: 80
            })
        );
        assert!(parse_crop_spec(Some("20,40,0,80")).is_err());

        // Portrait iPhone 200x400 -> top=25, bot=14 -> 200x361
        let cfg = CropConfig::new(None, true, None, None).expect("cfg");
        assert_eq!(
            cfg.resolve(200, 400),
            CropRect {
                x: 0,
                y: 25,
                w: 200,
                h: 361
            }
        );

        // Tablet portrait 200x300 -> top=7, bot=7 -> 200x286
        assert_eq!(
            cfg.resolve(200, 300),
            CropRect {
                x: 0,
                y: 7,
                w: 200,
                h: 286
            }
        );

        // Explicit percentages 10 / 5 on 200x400 -> top=40, bot=20 -> 200x340
        let cfg_pct = CropConfig::new(None, true, Some(10.0), Some(5.0)).expect("cfg pct");
        assert_eq!(
            cfg_pct.resolve(200, 400),
            CropRect {
                x: 0,
                y: 40,
                w: 200,
                h: 340
            }
        );
    }

    #[test]
    fn rotate_bgra_pixel_exact_and_4x90_identity() {
        let (w0, h0) = (7u32, 5u32);
        let mut raw = vec![0u8; (w0 * h0 * 4) as usize];
        for y in 0..h0 {
            for x in 0..w0 {
                let off = ((y * w0 + x) * 4) as usize;
                raw[off] = x as u8;
                raw[off + 1] = y as u8;
                raw[off + 2] = ((x * 13 + y) & 0xFF) as u8;
                raw[off + 3] = 0xFF;
            }
        }
        let get_px = |buf: &[u8], bw: u32, x: u32, y: u32| -> [u8; 4] {
            let o = ((y * bw + x) * 4) as usize;
            [buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]
        };

        let (ow90, oh90, r90) = rotate_bgra(&raw, w0, h0, 90).expect("90");
        assert_eq!((ow90, oh90), (h0, w0));
        for dy in 0..oh90 {
            for dx in 0..ow90 {
                assert_eq!(get_px(&r90, ow90, dx, dy), get_px(&raw, w0, dy, h0 - 1 - dx));
            }
        }

        let (ow180, oh180, r180) = rotate_bgra(&raw, w0, h0, 180).expect("180");
        assert_eq!((ow180, oh180), (w0, h0));
        for dy in 0..oh180 {
            for dx in 0..ow180 {
                assert_eq!(
                    get_px(&r180, ow180, dx, dy),
                    get_px(&raw, w0, w0 - 1 - dx, h0 - 1 - dy)
                );
            }
        }

        let (ow270, oh270, r270) = rotate_bgra(&raw, w0, h0, 270).expect("270");
        assert_eq!((ow270, oh270), (h0, w0));
        for dy in 0..oh270 {
            for dx in 0..ow270 {
                assert_eq!(
                    get_px(&r270, ow270, dx, dy),
                    get_px(&raw, w0, w0 - 1 - dy, dx)
                );
            }
        }

        let (mut cw, mut ch, mut buf) = (w0, h0, raw.clone());
        for _ in 0..4 {
            let next = rotate_bgra(&buf, cw, ch, 90).expect("rot");
            cw = next.0;
            ch = next.1;
            buf = next.2;
        }
        assert_eq!((cw, ch), (w0, h0));
        assert_eq!(buf, raw);
    }

    #[test]
    fn bgra_to_png_produces_valid_rgb_png() {
        let bgra = make_synthetic_bgra(16, 12, 1);
        let png = bgra_to_png(16, 12, &bgra).expect("encode png");
        assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
        let ihdr_len = u32::from_be_bytes([png[8], png[9], png[10], png[11]]) as usize;
        assert_eq!(ihdr_len, 13);
        assert_eq!(&png[12..16], b"IHDR");
        let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
        let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
        assert_eq!((w, h), (16, 12));
        assert_eq!(&png[24..29], &[8, 2, 0, 0, 0]);

        let idat_pos = 8 + 12 + 13;
        let idat_len = u32::from_be_bytes([
            png[idat_pos],
            png[idat_pos + 1],
            png[idat_pos + 2],
            png[idat_pos + 3],
        ]) as usize;
        assert_eq!(&png[idat_pos + 4..idat_pos + 8], b"IDAT");
        let idat_data = &png[idat_pos + 8..idat_pos + 8 + idat_len];
        let mut dec = ZlibDecoder::new(idat_data);
        let mut raw = Vec::new();
        dec.read_to_end(&mut raw).expect("zlib decompress");
        assert_eq!(raw.len(), 12 * (1 + 16 * 3));
    }

    #[test]
    fn synthetic_sfbr_writer_and_reader_roundtrip() {
        let dir = std::env::temp_dir().join(format!("onix-sfbr-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let ring = dir.join("simfb.ring");
        let mut writer = SyntheticSfbrWriter::create(&ring, 64, 48, 3).expect("create writer");
        let seq1 = writer.publish_next();
        assert_eq!(seq1, 1);

        let mut reader = SfbrRingReader::new(&ring);
        assert_eq!(reader.current_seq(), 1);
        assert_eq!(reader.peek_dimensions(), Some((64, 48)));
        let crop = CropConfig::new(
            Some(CropRect {
                x: 8,
                y: 4,
                w: 32,
                h: 24,
            }),
            false,
            None,
            None,
        )
        .expect("crop");
        let frame = reader.read_latest_cropped(Some(&crop)).expect("read frame");
        assert_eq!(frame.seq, 1);
        assert_eq!((frame.src_w, frame.src_h), (64, 48));
        assert_eq!(frame.bgra.len(), 32 * 24 * 4);
        assert!(reader.want_stamps >= 1);

        reader.close();
        drop(writer);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn region_watcher_handles_valid_and_malformed_json() {
        let dir = std::env::temp_dir().join(format!("onix-region-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("scenes.json");
        fs::write(
            &path,
            r#"{"schema":"onix-ios-scenes-v1","scenes":{"app":{"x":10,"y":20,"w":100,"h":200,"title":"Demo"}}}"#,
        )
        .expect("write");

        let mut watcher = RegionFileWatcher::new(&path, "app");
        let (changed, rect) = watcher.poll(true);
        assert!(changed);
        assert_eq!(
            rect,
            Some(CropRect {
                x: 10,
                y: 20,
                w: 100,
                h: 200
            })
        );
        assert_eq!(watcher.scene_title.as_deref(), Some("Demo"));

        // Malformed JSON preserves previous rect
        fs::write(&path, r#"{"schema":"onix-ios-scenes-v1","scenes":{"app":{"x": "#)
            .expect("write bad");
        let (changed2, rect2) = watcher.poll(true);
        assert!(!changed2);
        assert_eq!(rect2, rect);
        assert_eq!(watcher.parse_errors, 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sfbr_rejects_stale_overwritten_slot_and_survives_concurrent_publish() {
        let dir = std::env::temp_dir().join(format!(
            "onix-sfbr-tear-test-{}-{}",
            std::process::id(),
            now_realtime_ns()
        ));
        let _ = fs::create_dir_all(&dir);
        let ring = dir.join("simfb.ring");

        // 1. Stale slot rejection: SFBR_OFF_SEQ advanced by >= slots ahead of slot desc seq.
        let mut writer = SyntheticSfbrWriter::create(&ring, 32, 24, 3).expect("create writer");
        writer.publish_next();
        unsafe {
            // Simulate ring head racing 3 slots ahead of slot 0 (sseq=1, seq=4 -> 4-1=3 >= slots).
            volatile_write_u64_le(writer.mm_ptr, SFBR_OFF_SEQ, 4);
        }
        let mut reader = SfbrRingReader::new(&ring);
        assert!(
            reader.read_latest_cropped(None).is_none(),
            "stale slot with after_seq - sseq >= slots must be rejected"
        );
        // Restore seq to 1 -> readable again.
        unsafe {
            volatile_write_u64_le(writer.mm_ptr, SFBR_OFF_SEQ, 1);
        }
        assert_eq!(reader.read_latest_cropped(None).expect("valid").seq, 1);

        // 2. Concurrent writer/reader tear-freedom stress test.
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_w = std::sync::Arc::clone(&done);
        let writer_handle = std::thread::spawn(move || {
            for _ in 0..400 {
                writer.publish_next();
            }
            done_w.store(true, Ordering::SeqCst);
            writer
        });

        let mut verified = 0usize;
        while !done.load(Ordering::Relaxed) || verified < 5 {
            if let Some(frame) = reader.read_latest_cropped(None) {
                let expected = make_synthetic_bgra(32, 24, frame.seq);
                assert_eq!(
                    frame.bgra, expected,
                    "torn SFBR frame observed for seq {}",
                    frame.seq
                );
                verified += 1;
            }
            if done.load(Ordering::Relaxed) && verified >= 5 {
                break;
            }
        }
        assert!(verified >= 5);

        reader.close();
        let _writer = writer_handle.join().expect("writer join");
        let _ = fs::remove_dir_all(&dir);
    }
}
