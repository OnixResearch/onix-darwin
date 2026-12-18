// SPDX-License-Identifier: Apache-2.0

//! Synthetic v3 3-slot SFBR shared-memory ring writer with atomic recreate-on-resize
//! so persistent `SfbrReader` / `onix-ios-window --sfbr-ring` consumers auto-remap
//! cleanly whenever `(st_dev, st_ino, st_size)` changes.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use onix_darwin_core::time::now_realtime_ns;
use onix_darwin_core::{
    SFBR_HEADER_SIZE, SFBR_OFF_HELD, SFBR_OFF_LATEST, SFBR_OFF_SEQ, SFBR_OFF_SLOT_BYTES,
    SFBR_OFF_SLOT_DESCS, SFBR_OFF_SLOTS, SFBR_OFF_VERSION, SFBR_OFF_WANT_NS, SFBR_SLOT_DESC_SIZE,
    SFBR_WANT_VERSION,
};
use serde_json::{Value, json};

pub const SFBR_MAGIC: [u8; 4] = *b"SFBR";
pub const SFBR_SLOTS: u32 = 3;
pub const SFBR_OFF_WIDTH: usize = 16;
pub const SFBR_OFF_HEIGHT: usize = 20;
pub const SFBR_OFF_STRIDE: usize = 24;
pub const SFBR_OFF_ST_PID: usize = 192 + 9 * 8;

/// Fast deterministic BGRA8888 pattern with distinct left/right edge markers
/// and a moving horizontal scan bar so cropping and geometry changes are unmistakable.
#[must_use]
pub fn make_fast_bgra_frame(width: u32, height: u32, seq: u64, display_id: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let tight_stride = w * 4;
    let shift = ((seq.wrapping_mul(13).wrapping_add(u64::from(display_id).wrapping_mul(47))) & 0xFF)
        as u8;

    let b_val = 0x30_u8.wrapping_add(shift);
    let g_val = 0x60_u8.wrapping_add(shift.wrapping_mul(3));
    let r_val = 0xC0_u8.wrapping_sub(shift);
    let base_px = [b_val, g_val, r_val, 0xFF];

    let mut row = vec![0u8; tight_stride];
    for px in row.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&base_px);
    }

    let edge_b = ((display_id.wrapping_mul(71).wrapping_add(0x20)) & 0xFF) as u8;
    let edge_px = [edge_b, 0xE0, 0x40, 0xFF];
    let edge_w = w.min(4);
    for i in 0..edge_w {
        let off = i * 4;
        row[off..off + 4].copy_from_slice(&edge_px);
        let right_off = (w - edge_w + i) * 4;
        row[right_off..right_off + 4].copy_from_slice(&edge_px);
    }

    let mut out = vec![0u8; tight_stride * h];
    for y in 0..h {
        let dst = y * tight_stride;
        out[dst..dst + tight_stride].copy_from_slice(&row);
    }

    let bar_y = ((seq.wrapping_mul(5)) % (h.max(1) as u64)) as isize;
    let bar_px = [0x20_u8, 0xE0, 0xFF, 0xFF];
    let mut bar_row = vec![0u8; tight_stride];
    for px in bar_row.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&bar_px);
    }
    for dy in -1..=1_isize {
        let y = bar_y + dy;
        if y >= 0 && (y as usize) < h {
            let dst = (y as usize) * tight_stride;
            out[dst..dst + tight_stride].copy_from_slice(&bar_row);
        }
    }
    out
}

struct MmapRegion {
    ptr: *mut u8,
    len: usize,
    _fd: OwnedFd,
}

unsafe impl Send for MmapRegion {}

impl MmapRegion {
    fn map_rw(fd: OwnedFd, len: usize) -> io::Result<Self> {
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            ptr: ptr.cast::<u8>(),
            len,
            _fd: fd,
        })
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    fn flush(&self) -> io::Result<()> {
        let rc = unsafe { libc::msync(self.ptr.cast::<libc::c_void>(), self.len, libc::MS_SYNC) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for MmapRegion {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                libc::munmap(self.ptr.cast::<libc::c_void>(), self.len);
            }
            self.ptr = std::ptr::null_mut();
            self.len = 0;
        }
    }
}

fn write_u32_le(buf: &mut [u8], off: usize, val: u32) {
    assert!(off + 4 <= buf.len());
    let ptr = unsafe { buf.as_mut_ptr().add(off).cast::<u32>() };
    if ptr.is_aligned() {
        unsafe {
            AtomicU32::from_ptr(ptr).store(val.to_le(), Ordering::Release);
        }
    } else {
        for (i, &b) in val.to_le_bytes().iter().enumerate() {
            unsafe {
                std::ptr::write_volatile(buf.as_mut_ptr().add(off + i), b);
            }
        }
    }
}

fn write_u64_le(buf: &mut [u8], off: usize, val: u64) {
    assert!(off + 8 <= buf.len());
    let ptr = unsafe { buf.as_mut_ptr().add(off).cast::<u64>() };
    if ptr.is_aligned() {
        unsafe {
            AtomicU64::from_ptr(ptr).store(val.to_le(), Ordering::Release);
        }
    } else {
        for (i, &b) in val.to_le_bytes().iter().enumerate() {
            unsafe {
                std::ptr::write_volatile(buf.as_mut_ptr().add(off + i), b);
            }
        }
    }
}

struct RingInner {
    mm: Option<MmapRegion>,
    width: u32,
    height: u32,
    stride: u32,
    slot_bytes: u32,
    total_size: usize,
    seq: u64,
    generation: u64,
    closed: bool,
}

pub struct AtomicSyntheticSfbrRing {
    path: PathBuf,
    display_id: u32,
    slots: u32,
    inner: Mutex<RingInner>,
}

impl AtomicSyntheticSfbrRing {
    pub fn new(path: impl AsRef<Path>, width: u32, height: u32, display_id: u32) -> io::Result<Self> {
        let abs_path = absolutize_path(path.as_ref())?;
        let ring = Self {
            path: abs_path,
            display_id,
            slots: SFBR_SLOTS,
            inner: Mutex::new(RingInner {
                mm: None,
                width,
                height,
                stride: 0,
                slot_bytes: 0,
                total_size: 0,
                seq: 0,
                generation: 0,
                closed: false,
            }),
        };
        {
            let mut inner = ring.inner.lock().unwrap_or_else(|e| e.into_inner());
            ring.recreate_locked(&mut inner, width, height)?;
        }
        Ok(ring)
    }

    fn compute_layout(&self, width: u32, height: u32) -> (u32, u32, usize) {
        // Intentionally padded stride (> width * 4) to exercise real row-stride unpacking
        let stride = (width * 4).div_ceil(64) * 64 + 64;
        let slot_bytes = (stride.saturating_mul(height).saturating_add(4095)) & !4095;
        let total_size = SFBR_HEADER_SIZE + (self.slots as usize) * (slot_bytes as usize);
        (stride, slot_bytes, total_size)
    }

    fn write_frame_to_mmap(
        &self,
        mm: &mut MmapRegion,
        width: u32,
        height: u32,
        stride: u32,
        slot_bytes: u32,
        next_seq: u64,
    ) {
        let slot_idx = ((next_seq - 1) % u64::from(self.slots)) as u32;
        let tight = make_fast_bgra_frame(width, height, next_seq, self.display_id);
        let base = SFBR_HEADER_SIZE + (slot_idx as usize) * (slot_bytes as usize);
        let tight_stride = (width as usize) * 4;
        let stride_usize = stride as usize;
        let desc_off = SFBR_OFF_SLOT_DESCS + SFBR_SLOT_DESC_SIZE * (slot_idx as usize);

        let buf = mm.as_mut_slice();
        // Zero slot seq before writing pixels
        write_u64_le(buf, desc_off, 0);
        fence(Ordering::Release);

        for y in 0..(height as usize) {
            let s_off = y * tight_stride;
            let d_off = base + y * stride_usize;
            buf[d_off..d_off + tight_stride].copy_from_slice(&tight[s_off..s_off + tight_stride]);
        }

        let pub_ns = now_realtime_ns();
        write_u64_le(buf, desc_off, next_seq);
        write_u64_le(buf, desc_off + 8, pub_ns);
        write_u32_le(buf, desc_off + 16, width);
        write_u32_le(buf, desc_off + 20, height);
        write_u32_le(buf, desc_off + 24, stride);
        write_u32_le(buf, desc_off + 28, 0);

        fence(Ordering::Release);
        write_u32_le(buf, SFBR_OFF_WIDTH, width);
        write_u32_le(buf, SFBR_OFF_HEIGHT, height);
        write_u32_le(buf, SFBR_OFF_STRIDE, stride);
        write_u32_le(buf, SFBR_OFF_LATEST, slot_idx);
        fence(Ordering::Release);
        write_u64_le(buf, SFBR_OFF_SEQ, next_seq);
        fence(Ordering::Release);
    }

    fn recreate_locked(
        &self,
        inner: &mut RingInner,
        width: u32,
        height: u32,
    ) -> io::Result<(u64, u64)> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let (stride, slot_bytes, total_size) = self.compute_layout(width, height);
        let next_gen = inner.generation + 1;
        let next_seq = inner.seq + 1;
        let tmp_path = PathBuf::from(format!(
            "{}.tmp.{}.{}.{}",
            self.path.display(),
            std::process::id(),
            self.display_id,
            next_gen
        ));

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o644)
            .open(&tmp_path)?;

        let result: io::Result<MmapRegion> = (|| {
            file.set_len(total_size as u64)?;
            let owned_fd: OwnedFd = file.into();
            let mut mm = MmapRegion::map_rw(owned_fd, total_size)?;

            {
                let buf = mm.as_mut_slice();
                buf[0..4].copy_from_slice(&SFBR_MAGIC);
                write_u32_le(buf, SFBR_OFF_VERSION, SFBR_WANT_VERSION);
                write_u32_le(buf, SFBR_OFF_SLOTS, self.slots);
                write_u32_le(buf, SFBR_OFF_SLOT_BYTES, slot_bytes);
                write_u32_le(buf, SFBR_OFF_WIDTH, width);
                write_u32_le(buf, SFBR_OFF_HEIGHT, height);
                write_u32_le(buf, SFBR_OFF_STRIDE, stride);
                write_u64_le(buf, SFBR_OFF_SEQ, 0);
                write_u32_le(buf, SFBR_OFF_LATEST, 0);
                write_u64_le(
                    buf,
                    SFBR_OFF_WANT_NS,
                    now_realtime_ns().saturating_add(20_000_000_000),
                );
                write_u64_le(buf, SFBR_OFF_HELD, 0);
                write_u64_le(buf, SFBR_OFF_ST_PID, u64::from(std::process::id()));
            }

            self.write_frame_to_mmap(&mut mm, width, height, stride, slot_bytes, next_seq);
            mm.flush()?;
            fs::rename(&tmp_path, &self.path)?;
            Ok(mm)
        })();

        let new_mm = match result {
            Ok(mm) => mm,
            Err(err) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        };

        let old_mm = inner.mm.replace(new_mm);
        inner.width = width;
        inner.height = height;
        inner.stride = stride;
        inner.slot_bytes = slot_bytes;
        inner.total_size = total_size;
        inner.seq = next_seq;
        inner.generation = next_gen;
        drop(old_mm);

        let meta = fs::metadata(&self.path)?;
        Ok((meta.ino(), meta.size()))
    }

    pub fn resize(&self, width: u32, height: u32) -> io::Result<(u64, u64)> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.closed {
            return Err(io::Error::other("ring closed"));
        }
        self.recreate_locked(&mut inner, width, height)
    }

    pub fn publish_next(&self) -> u64 {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.closed {
            return inner.seq;
        }
        let next_seq = inner.seq + 1;
        let width = inner.width;
        let height = inner.height;
        let stride = inner.stride;
        let slot_bytes = inner.slot_bytes;
        if let Some(ref mut mm) = inner.mm {
            self.write_frame_to_mmap(mm, width, height, stride, slot_bytes, next_seq);
            inner.seq = next_seq;
        }
        inner.seq
    }

    #[must_use]
    pub fn stat_info(&self) -> Value {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (ino, size) = match fs::metadata(&self.path) {
            Ok(meta) => (Some(meta.ino()), Some(meta.size())),
            Err(_) => (None, None),
        };
        json!({
            "path": self.path.to_string_lossy(),
            "width": inner.width,
            "height": inner.height,
            "stride": inner.stride,
            "slot_bytes": inner.slot_bytes,
            "seq": inner.seq,
            "generation": inner.generation,
            "inode": ino,
            "file_size": size,
        })
    }

    pub fn close(&self, unlink_file: bool) {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.closed = true;
            inner.mm = None;
        }
        if unlink_file {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn absolutize_path(path: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(clean_lexical_path(path))
    } else {
        Ok(clean_lexical_path(&std::env::current_dir()?.join(path)))
    }
}

#[must_use]
pub fn clean_lexical_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
