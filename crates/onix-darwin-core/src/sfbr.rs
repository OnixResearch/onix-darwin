// SPDX-License-Identifier: Apache-2.0

//! SFBR v3 shared-memory framebuffer ring mmap/read/demand-stamp, crop/trim/
//! rotate geometry & pixel extraction, iPhone Duo pose & dual-ring resolution,
//! aspect-preserving canvas layout, edge color sampling, and crossfade blending.

use std::fs::OpenOptions;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{Ordering, fence};

use crate::proto::round_nonneg_double;
use crate::time::{now_monotonic_ns, now_realtime_ns};
use crate::{
    DEFAULT_TRIM_BOT_PCT_LANDSCAPE, DEFAULT_TRIM_BOT_PCT_PORTRAIT, DEFAULT_TRIM_BOT_PCT_TABLET,
    DEFAULT_TRIM_TOP_PCT_LANDSCAPE, DEFAULT_TRIM_TOP_PCT_PORTRAIT, DEFAULT_TRIM_TOP_PCT_TABLET,
    DUO_FOLD_ASPECT, DUO_UNFOLD_ASPECT, MAX_BGRA_PAYLOAD, MAX_DIMENSION, SFBR_HEADER_SIZE,
    SFBR_OFF_LATEST, SFBR_OFF_SEQ, SFBR_OFF_SLOT_BYTES, SFBR_OFF_SLOT_DESCS, SFBR_OFF_SLOTS,
    SFBR_OFF_VERSION, SFBR_OFF_WANT_NS, SFBR_SLOT_DESC_SIZE, SFBR_WANT_HORIZON_NS,
    SFBR_WANT_RENEW_NS, SFBR_WANT_VERSION,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SfbrCropOpts {
    pub crop: Option<CropRect>,
    pub trim_chrome: bool,
    pub trim_top_pct: Option<f64>,
    pub trim_bottom_pct: Option<f64>,
    pub rotate_deg: Option<i32>,
    pub landscape: bool,
    pub dynamic_landscape_270: bool,
    pub has_display_ctl: bool,
    pub min_display_scale: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SfbrGeom {
    pub src_w: u32,
    pub src_h: u32,
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_w: u32,
    pub crop_h: u32,
    pub rotate_deg: i32,
    pub ui_landscape_270: bool,
    pub out_w: u32,
    pub out_h: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuoPose {
    Folded,
    Unfolded,
}

impl DuoPose {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Folded => "folded",
            Self::Unfolded => "unfolded",
        }
    }
}

#[must_use]
pub fn parse_crop_spec(spec: &str) -> Option<CropRect> {
    let mut parts = spec.split(',');
    let x: u32 = parts.next()?.parse().ok()?;
    let y: u32 = parts.next()?.parse().ok()?;
    let w: u32 = parts.next()?.parse().ok()?;
    let h: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    if w == 0
        || h == 0
        || x > MAX_DIMENSION
        || y > MAX_DIMENSION
        || w > MAX_DIMENSION
        || h > MAX_DIMENSION
    {
        return None;
    }
    Some(CropRect { x, y, w, h })
}

fn compute_vertical_trim_px(opts: &SfbrCropOpts, sw: u32, sh: u32) -> (u32, u32) {
    let is_portrait = sh > sw;
    let is_tablet_portrait = is_portrait && ((sh as f64) / (sw as f64) < 1.8);
    let (default_top, default_bot) = if is_tablet_portrait {
        (DEFAULT_TRIM_TOP_PCT_TABLET, DEFAULT_TRIM_BOT_PCT_TABLET)
    } else if is_portrait {
        (DEFAULT_TRIM_TOP_PCT_PORTRAIT, DEFAULT_TRIM_BOT_PCT_PORTRAIT)
    } else {
        (DEFAULT_TRIM_TOP_PCT_LANDSCAPE, DEFAULT_TRIM_BOT_PCT_LANDSCAPE)
    };
    let top_pct = opts.trim_top_pct.unwrap_or(default_top);
    let bot_pct = opts.trim_bottom_pct.unwrap_or(default_bot);
    let mut top_px = round_nonneg_double((sh as f64) * (top_pct / 100.0)) as u32;
    let mut bot_px = round_nonneg_double((sh as f64) * (bot_pct / 100.0)) as u32;

    if opts.has_display_ctl && opts.trim_top_pct.is_none() {
        let trim_scale = if opts.min_display_scale > 0.0 {
            opts.min_display_scale
        } else {
            1.0
        };
        let min_top_px = round_nonneg_double(24.0 * trim_scale) as u32;
        if top_px < min_top_px {
            top_px = min_top_px;
        }
    }
    if top_px.saturating_add(bot_px) >= sh {
        if top_px >= sh {
            top_px = sh.saturating_sub(1);
        }
        if top_px.saturating_add(bot_px) >= sh {
            bot_px = sh.saturating_sub(1).saturating_sub(top_px);
        }
    }
    (top_px, bot_px)
}

#[must_use]
pub fn sfbr_expand_height_for_trim(
    opts: &SfbrCropOpts,
    phys_w: u32,
    target_vis_h: u32,
) -> u32 {
    if !opts.trim_chrome || opts.crop.is_some() || opts.dynamic_landscape_270 {
        return target_vis_h;
    }
    let mut h = target_vis_h;
    for _ in 0..3 {
        let (top_px, bot_px) = compute_vertical_trim_px(opts, phys_w, h);
        let next_h = (target_vis_h as u64) + (top_px as u64) + (bot_px as u64);
        h = next_h.min(MAX_DIMENSION as u64) as u32;
    }
    if opts.min_display_scale > 0.0 && (h & 1) != 0 && h < MAX_DIMENSION {
        h += 1;
    }
    h
}

#[must_use]
pub fn resolve_sfbr_geom(opts: &SfbrCropOpts, src_w: u32, src_h: u32) -> SfbrGeom {
    let sw = src_w.max(1);
    let sh = src_h.max(1);
    let mut cx = 0u32;
    let mut cy = 0u32;
    let mut cw = sw;
    let mut ch = sh;

    if let Some(crop) = opts.crop {
        cx = crop.x.min(sw - 1);
        cy = crop.y.min(sh - 1);
        cw = crop.w.min(sw - cx).max(1);
        ch = crop.h.min(sh - cy).max(1);
    } else if opts.trim_chrome {
        let dyn_land_portrait =
            opts.dynamic_landscape_270 && opts.rotate_deg.is_none() && !opts.landscape && sh > sw;
        if dyn_land_portrait {
            let top_pct = opts.trim_top_pct.unwrap_or(DEFAULT_TRIM_TOP_PCT_LANDSCAPE);
            let bot_pct = opts.trim_bottom_pct.unwrap_or(DEFAULT_TRIM_BOT_PCT_LANDSCAPE);
            let mut top_px = round_nonneg_double((sw as f64) * (top_pct / 100.0)) as u32;
            let mut bot_px = round_nonneg_double((sw as f64) * (bot_pct / 100.0)) as u32;
            if top_px.saturating_add(bot_px) >= sw {
                if top_px >= sw {
                    top_px = sw - 1;
                }
                if top_px.saturating_add(bot_px) >= sw {
                    bot_px = sw - 1 - top_px;
                }
            }
            cx = bot_px;
            cy = 0;
            cw = sw - top_px - bot_px;
            ch = sh;
        } else {
            let (top_px, bot_px) = compute_vertical_trim_px(opts, sw, sh);
            cx = 0;
            cy = top_px;
            cw = sw;
            ch = sh - top_px - bot_px;
        }
    }

    let rot = if let Some(deg) = opts.rotate_deg {
        deg
    } else if opts.landscape && ch > cw {
        90
    } else if opts.dynamic_landscape_270 && ch > cw {
        270
    } else {
        0
    };

    let (out_w, out_h) = if rot == 90 || rot == 270 {
        (ch, cw)
    } else {
        (cw, ch)
    };

    SfbrGeom {
        src_w: sw,
        src_h: sh,
        crop_x: cx,
        crop_y: cy,
        crop_w: cw,
        crop_h: ch,
        rotate_deg: rot,
        ui_landscape_270: opts.dynamic_landscape_270 && rot == 270,
        out_w,
        out_h,
    }
}

pub fn extract_crop_rotate_bgra(
    slot_base: &[u8],
    src_stride: u32,
    g: &SfbrGeom,
    dst: &mut [u8],
) {
    let cx = g.crop_x as usize;
    let cy = g.crop_y as usize;
    let cw = g.crop_w as usize;
    let ch = g.crop_h as usize;
    let out_w = g.out_w as usize;
    let stride = src_stride as usize;
    let x_off = cx * 4;

    match g.rotate_deg {
        0 => {
            let row_bytes = cw * 4;
            if cx == 0
                && cy == 0
                && g.crop_w == g.src_w
                && g.crop_h == g.src_h
                && stride == row_bytes
            {
                let total = row_bytes * ch;
                dst[..total].copy_from_slice(&slot_base[..total]);
            } else {
                for sy in 0..ch {
                    let s_off = (cy + sy) * stride + x_off;
                    let d_off = sy * row_bytes;
                    dst[d_off..d_off + row_bytes]
                        .copy_from_slice(&slot_base[s_off..s_off + row_bytes]);
                }
            }
        }
        90 => {
            for sy in 0..ch {
                let s_row = (cy + sy) * stride + x_off;
                let dx = (ch - 1) - sy;
                for sx in 0..cw {
                    let d_off = (sx * out_w + dx) * 4;
                    let s_off = s_row + sx * 4;
                    dst[d_off..d_off + 4].copy_from_slice(&slot_base[s_off..s_off + 4]);
                }
            }
        }
        180 => {
            for sy in 0..ch {
                let s_row = (cy + sy) * stride + x_off;
                let d_row = ((ch - 1) - sy) * out_w * 4;
                for sx in 0..cw {
                    let d_off = d_row + ((cw - 1) - sx) * 4;
                    let s_off = s_row + sx * 4;
                    dst[d_off..d_off + 4].copy_from_slice(&slot_base[s_off..s_off + 4]);
                }
            }
        }
        270 => {
            for sy in 0..ch {
                let s_row = (cy + sy) * stride + x_off;
                let dx = sy;
                for sx in 0..cw {
                    let dy = (cw - 1) - sx;
                    let d_off = (dy * out_w + dx) * 4;
                    let s_off = s_row + sx * 4;
                    dst[d_off..d_off + 4].copy_from_slice(&slot_base[s_off..s_off + 4]);
                }
            }
        }
        _ => {}
    }
}

unsafe fn extract_crop_rotate_bgra_ptr(
    slot_ptr: *const u8,
    src_stride: u32,
    g: &SfbrGeom,
    dst: &mut [u8],
) {
    let cx = g.crop_x as usize;
    let cy = g.crop_y as usize;
    let cw = g.crop_w as usize;
    let ch = g.crop_h as usize;
    let out_w = g.out_w as usize;
    let stride = src_stride as usize;
    let x_off = cx * 4;
    let dst_ptr = dst.as_mut_ptr();

    match g.rotate_deg {
        0 => {
            let row_bytes = cw * 4;
            if cx == 0
                && cy == 0
                && g.crop_w == g.src_w
                && g.crop_h == g.src_h
                && stride == row_bytes
            {
                let total = row_bytes * ch;
                unsafe {
                    std::ptr::copy_nonoverlapping(slot_ptr, dst_ptr, total);
                }
            } else {
                for sy in 0..ch {
                    let s_off = (cy + sy) * stride + x_off;
                    let d_off = sy * row_bytes;
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            slot_ptr.add(s_off),
                            dst_ptr.add(d_off),
                            row_bytes,
                        );
                    }
                }
            }
        }
        90 => {
            for sy in 0..ch {
                let s_row = (cy + sy) * stride + x_off;
                let dx = (ch - 1) - sy;
                for sx in 0..cw {
                    let d_off = (sx * out_w + dx) * 4;
                    let s_off = s_row + sx * 4;
                    unsafe {
                        std::ptr::copy_nonoverlapping(slot_ptr.add(s_off), dst_ptr.add(d_off), 4);
                    }
                }
            }
        }
        180 => {
            for sy in 0..ch {
                let s_row = (cy + sy) * stride + x_off;
                let d_row = ((ch - 1) - sy) * out_w * 4;
                for sx in 0..cw {
                    let d_off = d_row + ((cw - 1) - sx) * 4;
                    let s_off = s_row + sx * 4;
                    unsafe {
                        std::ptr::copy_nonoverlapping(slot_ptr.add(s_off), dst_ptr.add(d_off), 4);
                    }
                }
            }
        }
        270 => {
            for sy in 0..ch {
                let s_row = (cy + sy) * stride + x_off;
                let dx = sy;
                for sx in 0..cw {
                    let dy = (cw - 1) - sx;
                    let d_off = (dy * out_w + dx) * 4;
                    let s_off = s_row + sx * 4;
                    unsafe {
                        std::ptr::copy_nonoverlapping(slot_ptr.add(s_off), dst_ptr.add(d_off), 4);
                    }
                }
            }
        }
        _ => {}
    }
}

/* ---------- Direct SFBR v3 shared-memory ring reader ---------- */

pub struct SfbrReader {
    path: PathBuf,
    ro_fd: Option<OwnedFd>,
    rw_fd: Option<OwnedFd>,
    mm_ptr: *const u8,
    mm_size: usize,
    st_dev: u64,
    st_ino: u64,
    st_size: u64,
    pub last_stamp_mono_ns: u64,
    pub want_stamps: u64,
}

unsafe impl Send for SfbrReader {}

impl Drop for SfbrReader {
    fn drop(&mut self) {
        self.close();
    }
}

unsafe fn read_volatile_u32_le(base: *const u8, off: usize) -> u32 {
    let p = unsafe { base.add(off) };
    let typed = p.cast::<u32>();
    if typed.is_aligned() {
        u32::from_le(unsafe { std::ptr::read_volatile(typed) })
    } else {
        let mut bytes = [0u8; 4];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = unsafe { std::ptr::read_volatile(p.add(i)) };
        }
        u32::from_le_bytes(bytes)
    }
}

unsafe fn read_volatile_u64_le(base: *const u8, off: usize) -> u64 {
    let p = unsafe { base.add(off) };
    let typed = p.cast::<u64>();
    if typed.is_aligned() {
        u64::from_le(unsafe { std::ptr::read_volatile(typed) })
    } else {
        let mut bytes = [0u8; 8];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = unsafe { std::ptr::read_volatile(p.add(i)) };
        }
        u64::from_le_bytes(bytes)
    }
}

impl SfbrReader {
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            ro_fd: None,
            rw_fd: None,
            mm_ptr: std::ptr::null(),
            mm_size: 0,
            st_dev: 0,
            st_ino: 0,
            st_size: 0,
            last_stamp_mono_ns: 0,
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
        self.st_dev = 0;
        self.st_ino = 0;
        self.st_size = 0;
        self.last_stamp_mono_ns = 0;
    }

    pub fn switch_path(&mut self, next_path: impl Into<PathBuf>) {
        self.close();
        self.path = next_path.into();
    }

    fn ensure_open(&mut self) -> bool {
        if self.path.as_os_str().is_empty() {
            return false;
        }
        if !self.mm_ptr.is_null() {
            if let Ok(meta) = std::fs::metadata(&self.path)
                && meta.dev() == self.st_dev
                && meta.ino() == self.st_ino
                && meta.size() == self.st_size
            {
                return true;
            }
            self.close();
        }

        let Ok(file) = OpenOptions::new().read(true).open(&self.path) else {
            return false;
        };
        let Ok(meta) = file.metadata() else {
            return false;
        };
        if meta.size() < SFBR_HEADER_SIZE as u64 {
            return false;
        }
        let Ok(size) = usize::try_from(meta.size()) else {
            return false;
        };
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
        let magic = unsafe {
            [
                std::ptr::read_volatile(mm_ptr),
                std::ptr::read_volatile(mm_ptr.add(1)),
                std::ptr::read_volatile(mm_ptr.add(2)),
                std::ptr::read_volatile(mm_ptr.add(3)),
            ]
        };
        if &magic != b"SFBR" {
            unsafe {
                libc::munmap(mapped, size);
            }
            return false;
        }

        self.ro_fd = Some(file.into());
        self.mm_ptr = mm_ptr;
        self.mm_size = size;
        self.st_dev = meta.dev();
        self.st_ino = meta.ino();
        self.st_size = meta.size();
        self.last_stamp_mono_ns = 0;
        true
    }

    pub fn stamp_want(&mut self) {
        if self.mm_ptr.is_null() || self.mm_size < SFBR_HEADER_SIZE {
            return;
        }
        let version = unsafe { read_volatile_u32_le(self.mm_ptr, SFBR_OFF_VERSION) };
        if version < SFBR_WANT_VERSION {
            return;
        }

        let now_mono = now_monotonic_ns();
        if self.last_stamp_mono_ns != 0
            && now_mono.saturating_sub(self.last_stamp_mono_ns) < SFBR_WANT_RENEW_NS
        {
            return;
        }

        if self.rw_fd.is_none() {
            let Ok(file) = OpenOptions::new().write(true).open(&self.path) else {
                return;
            };
            self.rw_fd = Some(file.into());
        }
        let Some(rw_fd) = self.rw_fd.as_ref() else {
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
            self.last_stamp_mono_ns = now_mono;
            self.want_stamps += 1;
        }
    }

    /// Reads the latest frame newer than `last_seq`.
    /// Returns `Some((seq, geom))` if a new frame was copied into `bgra_buf`.
    #[must_use]
    pub fn read_latest(
        &mut self,
        opts: &SfbrCropOpts,
        last_seq: u64,
        do_stamp_want: bool,
        bgra_buf: &mut Vec<u8>,
    ) -> Option<(u64, SfbrGeom)> {
        if !self.ensure_open() {
            return None;
        }
        if do_stamp_want {
            self.stamp_want();
        }
        let mm_ptr = self.mm_ptr;
        let mm_size = self.mm_size;
        if mm_ptr.is_null() || mm_size < SFBR_HEADER_SIZE {
            return None;
        }
        let slots = unsafe { read_volatile_u32_le(mm_ptr, SFBR_OFF_SLOTS) };
        let slot_bytes = unsafe { read_volatile_u32_le(mm_ptr, SFBR_OFF_SLOT_BYTES) };
        if slots == 0 || slot_bytes == 0 {
            return None;
        }

        for _ in 0..4 {
            let seq = unsafe { read_volatile_u64_le(mm_ptr, SFBR_OFF_SEQ) };
            let latest = unsafe { read_volatile_u32_le(mm_ptr, SFBR_OFF_LATEST) };
            fence(Ordering::Acquire);
            if seq == 0 || latest >= slots || seq == last_seq {
                return None;
            }
            let desc_off = SFBR_OFF_SLOT_DESCS + SFBR_SLOT_DESC_SIZE * (latest as usize);
            if desc_off + SFBR_SLOT_DESC_SIZE > SFBR_HEADER_SIZE {
                return None;
            }
            let sseq = unsafe { read_volatile_u64_le(mm_ptr, desc_off) };
            let width = unsafe { read_volatile_u32_le(mm_ptr, desc_off + 16) };
            let height = unsafe { read_volatile_u32_le(mm_ptr, desc_off + 20) };
            let stride = unsafe { read_volatile_u32_le(mm_ptr, desc_off + 24) };

            if sseq == 0 || sseq == last_seq {
                return None;
            }
            if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
                continue;
            }

            let tight_stride = (width as u64) * 4;
            let slot_need = (stride as u64) * (height as u64);
            let base = (SFBR_HEADER_SIZE as u64) + (latest as u64) * (slot_bytes as u64);
            if (stride as u64) < tight_stride
                || slot_need > (slot_bytes as u64)
                || base + slot_need > (mm_size as u64)
            {
                continue;
            }

            let geom = resolve_sfbr_geom(opts, width, height);
            let out_bytes = (geom.out_w as u64) * (geom.out_h as u64) * 4;
            if out_bytes == 0 || out_bytes > MAX_BGRA_PAYLOAD as u64 {
                continue;
            }
            bgra_buf.resize(out_bytes as usize, 0);
            let base_usize = base as usize;
            unsafe {
                extract_crop_rotate_bgra_ptr(mm_ptr.add(base_usize), stride, &geom, bgra_buf);
            }

            fence(Ordering::Acquire);
            let after_sseq = unsafe { read_volatile_u64_le(mm_ptr, desc_off) };
            let after_seq = unsafe { read_volatile_u64_le(mm_ptr, SFBR_OFF_SEQ) };
            if after_sseq == sseq && after_seq.wrapping_sub(sseq) < (slots as u64) {
                return Some((sseq, geom));
            }
        }
        None
    }
}

/* ---------- iPhone Duo pose & dual-ring resolution ---------- */

#[must_use]
pub fn duo_target_pose_for_dims(w: u32, h: u32, current: DuoPose) -> DuoPose {
    if w == 0 || h == 0 {
        return current;
    }
    let aspect = (w as f64) / (h as f64);
    if aspect >= DUO_UNFOLD_ASPECT {
        DuoPose::Unfolded
    } else if aspect < DUO_FOLD_ASPECT {
        DuoPose::Folded
    } else {
        current
    }
}

#[must_use]
pub fn resolve_initial_sfbr_ring_path(
    sfbr_ring_path: &str,
    sfbr_ring_inner_path: Option<&str>,
    display_id: i32,
    duo_auto_fold: bool,
) -> String {
    if display_id > 1
        && !duo_auto_fold
        && sfbr_ring_inner_path.is_none_or(str::is_empty)
    {
        if let Some(stem) = sfbr_ring_path.strip_suffix(".ring") {
            let suffix = format!("-{display_id}.ring");
            if !sfbr_ring_path.ends_with(&suffix) {
                return format!("{stem}-{display_id}.ring");
            }
        } else {
            let suffix = format!("-{display_id}");
            if !sfbr_ring_path.ends_with(&suffix) {
                return format!("{sfbr_ring_path}-{display_id}");
            }
        }
    }
    sfbr_ring_path.to_string()
}

#[must_use]
pub fn resolve_duo_inner_ring_path(
    sfbr_ring_path: Option<&str>,
    sfbr_ring_inner_path: Option<&str>,
    duo_auto_fold: bool,
) -> Option<String> {
    if let Some(inner) = sfbr_ring_inner_path.filter(|s| !s.is_empty()) {
        return Some(inner.to_string());
    }
    if !duo_auto_fold {
        return None;
    }
    let base = sfbr_ring_path.filter(|s| !s.is_empty())?;
    let (cand3, cand2, cand1) = if let Some(stem) = base.strip_suffix(".ring") {
        (
            format!("{stem}-3.ring"),
            format!("{stem}-2.ring"),
            format!("{stem}-1.ring"),
        )
    } else {
        (format!("{base}-3"), format!("{base}-2"), format!("{base}-1"))
    };
    if Path::new(&cand3).exists() {
        Some(cand3)
    } else if Path::new(&cand2).exists() {
        Some(cand2)
    } else if Path::new(&cand1).exists() {
        Some(cand1)
    } else {
        Some(cand2)
    }
}

/* ---------- Aspect-preserving canvas, edge sampling & crossfade ---------- */

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AspectFitLayout {
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub off_x: u32,
    pub off_y: u32,
    pub content_x0: f64,
    pub content_y0: f64,
    pub content_w: f64,
    pub content_h: f64,
}

#[must_use]
pub fn compute_aspect_fit_canvas(
    buf_w: u32,
    buf_h: u32,
    win_w: i32,
    win_h: i32,
    stretch: bool,
) -> AspectFitLayout {
    let identity = AspectFitLayout {
        canvas_w: buf_w,
        canvas_h: buf_h,
        off_x: 0,
        off_y: 0,
        content_x0: 0.0,
        content_y0: 0.0,
        content_w: 1.0,
        content_h: 1.0,
    };
    if stretch || buf_w == 0 || buf_h == 0 || win_w <= 0 || win_h <= 0 {
        return identity;
    }
    let buf_aspect = (buf_w as f64) / (buf_h as f64);
    let win_aspect = (win_w as f64) / (win_h as f64);
    let ratio = if win_aspect > buf_aspect {
        win_aspect / buf_aspect
    } else {
        buf_aspect / win_aspect
    };
    if ratio <= 1.01 {
        return identity;
    }

    let mut cw = buf_w;
    let mut ch = buf_h;
    let mut ox = 0u32;
    let mut oy = 0u32;

    if win_aspect > buf_aspect {
        let target = round_nonneg_double((buf_h as f64) * win_aspect) as u64;
        let max_w = ((MAX_BGRA_PAYLOAD as u64) / (4 * (buf_h as u64)))
            .min(MAX_DIMENSION as u64)
            .max(buf_w as u64);
        cw = target.clamp(buf_w as u64, max_w) as u32;
        ox = (cw - buf_w) / 2;
    } else {
        let target = round_nonneg_double((buf_w as f64) / win_aspect) as u64;
        let max_h = ((MAX_BGRA_PAYLOAD as u64) / (4 * (buf_w as u64)))
            .min(MAX_DIMENSION as u64)
            .max(buf_h as u64);
        ch = target.clamp(buf_h as u64, max_h) as u32;
        oy = (ch - buf_h) / 2;
    }

    AspectFitLayout {
        canvas_w: cw,
        canvas_h: ch,
        off_x: ox,
        off_y: oy,
        content_x0: (ox as f64) / (cw as f64),
        content_y0: (oy as f64) / (ch as f64),
        content_w: (buf_w as f64) / (cw as f64),
        content_h: (buf_h as f64) / (ch as f64),
    }
}

fn fill_bgra_span(dst: &mut [u8], bg_px: [u8; 4]) {
    for px in dst.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&bg_px);
    }
}

pub fn compose_aspect_fit_bgra(
    dst: &mut [u8],
    layout: &AspectFitLayout,
    src: &[u8],
    src_w: u32,
    src_h: u32,
    bg_rgb: (u8, u8, u8),
) {
    let canvas_w = layout.canvas_w;
    let canvas_h = layout.canvas_h;
    let off_x = layout.off_x;
    let off_y = layout.off_y;
    let (bg_r, bg_g, bg_b) = bg_rgb;
    let total_src = (src_w as usize) * (src_h as usize) * 4;
    if canvas_w == src_w && canvas_h == src_h && off_x == 0 && off_y == 0 {
        dst[..total_src].copy_from_slice(&src[..total_src]);
        return;
    }

    let bg_px = [bg_b, bg_g, bg_r, 0xFF];
    let dst_stride = (canvas_w as usize) * 4;
    let src_stride = (src_w as usize) * 4;
    let off_x_bytes = (off_x as usize) * 4;
    let right_start = ((off_x + src_w) as usize) * 4;

    for y in 0..(off_y.min(canvas_h) as usize) {
        fill_bgra_span(&mut dst[y * dst_stride..(y + 1) * dst_stride], bg_px);
    }
    for sy in 0..(src_h as usize) {
        let dy = (off_y as usize) + sy;
        if dy >= canvas_h as usize {
            break;
        }
        let drow = &mut dst[dy * dst_stride..(dy + 1) * dst_stride];
        if off_x_bytes > 0 {
            fill_bgra_span(&mut drow[..off_x_bytes], bg_px);
        }
        drow[off_x_bytes..off_x_bytes + src_stride]
            .copy_from_slice(&src[sy * src_stride..(sy + 1) * src_stride]);
        if right_start < dst_stride {
            fill_bgra_span(&mut drow[right_start..], bg_px);
        }
    }
    for y in ((off_y + src_h) as usize)..(canvas_h as usize) {
        fill_bgra_span(&mut dst[y * dst_stride..(y + 1) * dst_stride], bg_px);
    }
}

#[must_use]
pub fn sfbr_frame_matches_target(w: u32, h: u32, target_w: u32, target_h: u32) -> bool {
    if w == 0 || h == 0 || target_w == 0 || target_h == 0 {
        return false;
    }
    let dw = w.abs_diff(target_w);
    let dh = h.abs_diff(target_h);
    if dw <= 8 && dh <= 8 {
        return true;
    }
    let fa = (w as f64) / (h as f64);
    let ta = (target_w as f64) / (target_h as f64);
    let ratio = if fa > ta { fa / ta } else { ta / fa };
    ratio <= 1.015 && dw <= (target_w / 25 + 8) && dh <= (target_h / 25 + 8)
}

#[must_use]
pub fn sample_frame_edge_color(bgra: &[u8], w: u32, h: u32) -> Option<(u8, u8, u8)> {
    if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let mut sr = 0u32;
    let mut sg = 0u32;
    let mut sb = 0u32;
    let mut cnt = 0u32;
    let rx = if w > 2 { w - 2 } else { w - 1 } as usize;
    let by = if h > 2 { h - 2 } else { h - 1 } as usize;
    let wu = w as usize;
    let hu = h as usize;

    for i in 1u64..=4 {
        let y = (((h as u64) * i) / 5).min((hu - 1) as u64) as usize;
        let p = (y * wu + rx) * 4;
        sb += bgra[p] as u32;
        sg += bgra[p + 1] as u32;
        sr += bgra[p + 2] as u32;
        cnt += 1;

        let x = (((w as u64) * i) / 5).min((wu - 1) as u64) as usize;
        let q = (by * wu + x) * 4;
        sb += bgra[q] as u32;
        sg += bgra[q + 1] as u32;
        sr += bgra[q + 2] as u32;
        cnt += 1;
    }
    if cnt == 0 {
        return None;
    }
    Some(((sr / cnt) as u8, (sg / cnt) as u8, (sb / cnt) as u8))
}

pub fn compose_crossfade_bgra(
    dst: &mut [u8],
    cw: u32,
    ch: u32,
    prev: &[u8],
    pw: u32,
    ph: u32,
    alpha: f64,
) {
    if cw == 0 || ch == 0 || pw == 0 || ph == 0 || alpha >= 0.996 {
        return;
    }
    let a = round_nonneg_double(alpha.max(0.0) * 256.0) as u32;
    if a >= 256 {
        return;
    }
    let inv = 256 - a;
    let cwu = cw as usize;
    let pwu = pw as usize;

    for y in 0..(ch as usize) {
        let py = ((((y as u64) * (ph as u64)) / (ch as u64)) as usize).min((ph - 1) as usize);
        let prow = &prev[py * pwu * 4..(py + 1) * pwu * 4];
        let drow = &mut dst[y * cwu * 4..(y + 1) * cwu * 4];
        for x in 0..cwu {
            let px = ((((x as u64) * (pw as u64)) / (cw as u64)) as usize).min((pw - 1) as usize);
            let p = &prow[px * 4..px * 4 + 4];
            let d = &mut drow[x * 4..x * 4 + 4];
            d[0] = (((p[0] as u32) * inv + (d[0] as u32) * a) >> 8) as u8;
            d[1] = (((p[1] as u32) * inv + (d[1] as u32) * a) >> 8) as u8;
            d[2] = (((p[2] as u32) * inv + (d[2] as u32) * a) >> 8) as u8;
            d[3] = 0xFF;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_and_trim_expansion() {
        assert_eq!(
            parse_crop_spec("10,20,300,400"),
            Some(CropRect {
                x: 10,
                y: 20,
                w: 300,
                h: 400
            })
        );
        assert_eq!(parse_crop_spec("10,20,0,400"), None);

        let opts = SfbrCropOpts {
            trim_chrome: true,
            has_display_ctl: true,
            min_display_scale: 2.0,
            ..Default::default()
        };
        let expanded = sfbr_expand_height_for_trim(&opts, 1600, 900);
        let geom = resolve_sfbr_geom(&opts, 1600, expanded);
        assert!(geom.out_h >= 900 && geom.out_h <= 902, "out_h={}", geom.out_h);
    }

    #[test]
    fn duo_pose_hysteresis() {
        assert_eq!(duo_target_pose_for_dims(1000, 800, DuoPose::Folded), DuoPose::Unfolded);
        assert_eq!(duo_target_pose_for_dims(400, 900, DuoPose::Unfolded), DuoPose::Folded);
        assert_eq!(duo_target_pose_for_dims(900, 1000, DuoPose::Folded), DuoPose::Folded);
        assert_eq!(duo_target_pose_for_dims(900, 1000, DuoPose::Unfolded), DuoPose::Unfolded);
    }

    #[test]
    fn aspect_fit_and_frame_match() {
        let lay = compute_aspect_fit_canvas(100, 100, 200, 100, false);
        assert_eq!(lay.canvas_w, 200);
        assert_eq!(lay.canvas_h, 100);
        assert_eq!(lay.off_x, 50);
        assert!(sfbr_frame_matches_target(1280, 802, 1280, 800));
        assert!(!sfbr_frame_matches_target(640, 960, 1280, 800));
    }

    fn build_test_sfbr_ring(
        slots: u32,
        slot_bytes: u32,
        seq: u64,
        latest: u32,
        sseq: u64,
        dims: (u32, u32),
        fill: [u8; 4],
    ) -> Vec<u8> {
        let (w, h) = dims;
        let total = SFBR_HEADER_SIZE + (slots as usize) * (slot_bytes as usize);
        let mut buf = vec![0u8; total];
        buf[0..4].copy_from_slice(b"SFBR");
        buf[SFBR_OFF_VERSION..SFBR_OFF_VERSION + 4].copy_from_slice(&SFBR_WANT_VERSION.to_le_bytes());
        buf[SFBR_OFF_SLOTS..SFBR_OFF_SLOTS + 4].copy_from_slice(&slots.to_le_bytes());
        buf[SFBR_OFF_SLOT_BYTES..SFBR_OFF_SLOT_BYTES + 4].copy_from_slice(&slot_bytes.to_le_bytes());
        buf[SFBR_OFF_SEQ..SFBR_OFF_SEQ + 8].copy_from_slice(&seq.to_le_bytes());
        buf[SFBR_OFF_LATEST..SFBR_OFF_LATEST + 4].copy_from_slice(&latest.to_le_bytes());
        let desc_off = SFBR_OFF_SLOT_DESCS + SFBR_SLOT_DESC_SIZE * (latest as usize);
        buf[desc_off..desc_off + 8].copy_from_slice(&sseq.to_le_bytes());
        buf[desc_off + 16..desc_off + 20].copy_from_slice(&w.to_le_bytes());
        buf[desc_off + 20..desc_off + 24].copy_from_slice(&h.to_le_bytes());
        buf[desc_off + 24..desc_off + 28].copy_from_slice(&(w * 4).to_le_bytes());
        let pix_off = SFBR_HEADER_SIZE + (latest as usize) * (slot_bytes as usize);
        for px in buf[pix_off..pix_off + (w as usize) * (h as usize) * 4]
            .as_chunks_mut::<4>()
            .0
        {
            px.copy_from_slice(&fill);
        }
        buf
    }

    #[test]
    fn sfbr_reader_reads_valid_frame_and_catches_wraparound_tearing() {
        let path = std::env::temp_dir().join(format!(
            "onix-sfbr-test-wrap-{}-{}.ring",
            std::process::id(),
            now_monotonic_ns()
        ));
        let ring = build_test_sfbr_ring(3, 4096, 5, 1, 5, (4, 4), [0x11, 0x22, 0x33, 0xFF]);
        std::fs::write(&path, &ring).expect("write ring");

        let mut reader = SfbrReader::new(&path);
        let opts = SfbrCropOpts::default();
        let mut out = Vec::new();
        let got = reader.read_latest(&opts, 0, false, &mut out);
        assert!(got.is_some());
        let (sseq, geom) = got.unwrap();
        assert_eq!(sseq, 5);
        assert_eq!((geom.out_w, geom.out_h), (4, 4));
        assert_eq!(&out[0..4], &[0x11, 0x22, 0x33, 0xFF]);

        // Simulate ring wraparound tearing: global seq jumped by >= slots while desc.sseq is still 5.
        let torn = build_test_sfbr_ring(3, 4096, 8, 1, 5, (4, 4), [0xAA, 0xBB, 0xCC, 0xFF]);
        std::fs::write(&path, &torn).expect("write torn ring");
        assert!(reader.read_latest(&opts, 0, false, &mut out).is_none());

        // Truncated replacement must safely return None without SIGBUS.
        std::fs::write(&path, b"SFBRshort").expect("write short");
        assert!(reader.read_latest(&opts, 0, false, &mut out).is_none());

        let _ = std::fs::remove_file(&path);
    }
}
