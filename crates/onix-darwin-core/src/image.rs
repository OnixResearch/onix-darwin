// SPDX-License-Identifier: Apache-2.0

//! Pure-Rust RFC 1950/1951 stored-DEFLATE RGBA PNG encoder, PPM P6 / PAM P7 /
//! `ONIXRGBA` icon decoder + rounded squircle mask, frontmost-file watcher,
//! and App-Only Curtain state machine + software renderer.

use std::fs;
use std::path::Path;

use crate::{AUTO_CLOSE_GRACE_NS, MAX_BGRA_PAYLOAD, MAX_DIMENSION, MAX_ICON_DIM, MAX_ICON_FILE_BYTES};

/* ---------- Pure-Rust RGBA PNG writer (RFC 1950/1951 stored DEFLATE) ---------- */

const fn make_crc32_table() -> [u32; 256] {
    crate::vein_shared::make_crc32_table()
}

const PNG_CRC32_TABLE: [u32; 256] = make_crc32_table();

fn png_crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = PNG_CRC32_TABLE[((crc ^ (b as u32)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

fn png_push_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc = 0xFFFF_FFFFu32;
    crc = png_crc32_update(crc, chunk_type);
    crc = png_crc32_update(crc, data);
    out.extend_from_slice(&(crc ^ 0xFFFF_FFFFu32).to_be_bytes());
}

#[must_use]
pub fn encode_bgra_as_png(bgra: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return None;
    }
    let expected_bgra = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if bgra.len() < expected_bgra {
        return None;
    }
    let row_bytes = 1usize.checked_add((width as usize).checked_mul(4)?)?;
    let raw_len = row_bytes.checked_mul(height as usize)?;
    if raw_len == 0 || raw_len > MAX_BGRA_PAYLOAD + MAX_DIMENSION as usize {
        return None;
    }

    let mut raw = vec![0u8; raw_len];
    let mut adler_s1: u32 = 1;
    let mut adler_s2: u32 = 0;

    for y in 0..(height as usize) {
        let dst_row = &mut raw[y * row_bytes..(y + 1) * row_bytes];
        let src_row = &bgra[y * (width as usize) * 4..(y + 1) * (width as usize) * 4];
        dst_row[0] = 0;
        for x in 0..(width as usize) {
            dst_row[1 + x * 4] = src_row[x * 4 + 2];
            dst_row[1 + x * 4 + 1] = src_row[x * 4 + 1];
            dst_row[1 + x * 4 + 2] = src_row[x * 4];
            dst_row[1 + x * 4 + 3] = src_row[x * 4 + 3];
        }
        for &byte in dst_row.iter() {
            adler_s1 += byte as u32;
            if adler_s1 >= 65521 {
                adler_s1 -= 65521;
            }
            adler_s2 += adler_s1;
            if adler_s2 >= 65521 {
                adler_s2 -= 65521;
            }
        }
    }

    let num_blocks = raw_len.div_ceil(65535);
    let zlib_len = 2u64 + raw_len as u64 + (num_blocks as u64) * 5 + 4;
    if zlib_len > u32::MAX as u64 {
        return None;
    }
    let mut zbuf = Vec::with_capacity(zlib_len as usize);
    zbuf.push(0x78);
    zbuf.push(0x01);

    let mut off = 0usize;
    while off < raw_len {
        let chunk = (raw_len - off).min(65535);
        let final_blk = off + chunk == raw_len;
        let len16 = chunk as u16;
        let nlen16 = !len16;
        zbuf.push(if final_blk { 0x01 } else { 0x00 });
        zbuf.extend_from_slice(&len16.to_le_bytes());
        zbuf.extend_from_slice(&nlen16.to_le_bytes());
        zbuf.extend_from_slice(&raw[off..off + chunk]);
        off += chunk;
    }
    zbuf.extend_from_slice(&((adler_s2 << 16) | adler_s1).to_be_bytes());

    let mut png = Vec::with_capacity(8 + 25 + 12 + zbuf.len() + 12);
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n']);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    png_push_chunk(&mut png, b"IHDR", &ihdr);
    png_push_chunk(&mut png, b"IDAT", &zbuf);
    png_push_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

#[must_use]
pub fn write_bgra_as_png(path: &Path, bgra: &[u8], width: u32, height: u32) -> bool {
    let Some(bytes) = encode_bgra_as_png(bgra, width, height) else {
        return false;
    };
    fs::write(path, bytes).is_ok()
}

/* ---------- Pure-Rust Icon Loader (ONIXRGBA, PPM P6, PAM P7) ---------- */

#[derive(Debug, Clone, Default)]
pub struct AppIcon {
    pub bgra: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub loaded: bool,
}

fn is_ascii_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0C | 0x0B)
}

fn ppm_read_u32(buf: &[u8], pos: &mut usize) -> Option<u32> {
    let mut i = *pos;
    while i < buf.len() {
        if is_ascii_space(buf[i]) {
            i += 1;
        } else if buf[i] == b'#' {
            while i < buf.len() && buf[i] != b'\n' {
                i += 1;
            }
        } else {
            break;
        }
    }
    if i >= buf.len() || !buf[i].is_ascii_digit() {
        return None;
    }
    let mut v: u64 = 0;
    while i < buf.len() && buf[i].is_ascii_digit() {
        v = v * 10 + (buf[i] - b'0') as u64;
        if v > u32::MAX as u64 {
            return None;
        }
        i += 1;
    }
    *pos = i;
    Some(v as u32)
}

impl AppIcon {
    #[must_use]
    pub fn decode_bytes(buf: &[u8]) -> Option<Self> {
        // Format 1: ONIXRGBA
        if buf.len() >= 16 && &buf[0..8] == b"ONIXRGBA" {
            let w = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
            let h = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
            let need = 16u64 + (w as u64) * (h as u64) * 4;
            if (1..=MAX_ICON_DIM).contains(&w)
                && (1..=MAX_ICON_DIM).contains(&h)
                && need <= buf.len() as u64
            {
                let pixels = (w as usize) * (h as usize);
                let mut bgra = vec![0u8; pixels * 4];
                let src = &buf[16..];
                for i in 0..pixels {
                    bgra[i * 4] = src[i * 4 + 2];
                    bgra[i * 4 + 1] = src[i * 4 + 1];
                    bgra[i * 4 + 2] = src[i * 4];
                    bgra[i * 4 + 3] = src[i * 4 + 3];
                }
                return Some(Self {
                    bgra,
                    width: w,
                    height: h,
                    loaded: true,
                });
            }
            return None;
        }

        // Format 2: PPM P6
        if buf.len() >= 9 && buf[0] == b'P' && buf[1] == b'6' && is_ascii_space(buf[2]) {
            let mut pos = 2usize;
            let w = ppm_read_u32(buf, &mut pos)?;
            let h = ppm_read_u32(buf, &mut pos)?;
            let maxval = ppm_read_u32(buf, &mut pos)?;
            if pos >= buf.len()
                || !is_ascii_space(buf[pos])
                || maxval != 255
                || !(1..=MAX_ICON_DIM).contains(&w)
                || !(1..=MAX_ICON_DIM).contains(&h)
            {
                return None;
            }
            pos += 1;
            let rgb_bytes = (w as u64) * (h as u64) * 3;
            if ((buf.len() - pos) as u64) < rgb_bytes {
                return None;
            }
            let pixels = (w as usize) * (h as usize);
            let mut bgra = vec![0u8; pixels * 4];
            let src = &buf[pos..];
            for i in 0..pixels {
                bgra[i * 4] = src[i * 3 + 2];
                bgra[i * 4 + 1] = src[i * 3 + 1];
                bgra[i * 4 + 2] = src[i * 3];
                bgra[i * 4 + 3] = 255;
            }
            return Some(Self {
                bgra,
                width: w,
                height: h,
                loaded: true,
            });
        }

        // Format 3: PAM P7
        if buf.len() >= 16 && buf[0] == b'P' && buf[1] == b'7' && (buf[2] == b'\n' || buf[2] == b'\r') {
            let mut w = 0u32;
            let mut h = 0u32;
            let mut depth = 0u32;
            let mut maxval = 0u32;
            let mut endhdr = false;
            let mut pos = 3usize;

            while pos < buf.len() {
                let line_start = pos;
                while pos < buf.len() && buf[pos] != b'\n' {
                    pos += 1;
                }
                let mut line_end = pos;
                if pos < buf.len() && buf[pos] == b'\n' {
                    pos += 1;
                }
                if line_end > line_start && buf[line_end - 1] == b'\r' {
                    line_end -= 1;
                }
                let line = String::from_utf8_lossy(&buf[line_start..line_end]);
                if line == "ENDHDR" {
                    endhdr = true;
                    break;
                } else if let Some(rest) = line.strip_prefix("WIDTH ") {
                    w = rest.trim().parse().unwrap_or(0);
                } else if let Some(rest) = line.strip_prefix("HEIGHT ") {
                    h = rest.trim().parse().unwrap_or(0);
                } else if let Some(rest) = line.strip_prefix("DEPTH ") {
                    depth = rest.trim().parse().unwrap_or(0);
                } else if let Some(rest) = line.strip_prefix("MAXVAL ") {
                    maxval = rest.trim().parse().unwrap_or(0);
                }
            }

            if endhdr
                && maxval == 255
                && (depth == 3 || depth == 4)
                && (1..=MAX_ICON_DIM).contains(&w)
                && (1..=MAX_ICON_DIM).contains(&h)
            {
                let need = (w as u64) * (h as u64) * (depth as u64);
                if ((buf.len() - pos) as u64) >= need {
                    let pixels = (w as usize) * (h as usize);
                    let mut bgra = vec![0u8; pixels * 4];
                    let src = &buf[pos..];
                    let d = depth as usize;
                    for i in 0..pixels {
                        bgra[i * 4] = src[i * d + 2];
                        bgra[i * 4 + 1] = src[i * d + 1];
                        bgra[i * 4 + 2] = src[i * d];
                        bgra[i * 4 + 3] = if depth == 4 { src[i * 4 + 3] } else { 255 };
                    }
                    return Some(Self {
                        bgra,
                        width: w,
                        height: h,
                        loaded: true,
                    });
                }
            }
            return None;
        }

        None
    }

    #[must_use]
    pub fn load_file(path: &Path, verbose: bool) -> Self {
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                if verbose {
                    eprintln!("onix-ios-window-wl: icon open({}) failed: {e}", path.display());
                }
                return Self::default();
            }
        };
        if meta.len() == 0 || meta.len() > MAX_ICON_FILE_BYTES as u64 {
            return Self::default();
        }
        let Ok(buf) = fs::read(path) else {
            return Self::default();
        };
        match Self::decode_bytes(&buf) {
            Some(icon) => icon,
            None => {
                if verbose {
                    eprintln!(
                        "onix-ios-window-wl: unsupported icon format at {} (expected PPM P6, PAM P7, or ONIXRGBA)",
                        path.display()
                    );
                }
                Self::default()
            }
        }
    }

    pub fn apply_rounded_mask(&mut self) {
        if !self.loaded || self.bgra.is_empty() || self.width < 8 || self.height < 8 {
            return;
        }
        let w = self.width;
        let h = self.height;
        let r = (w.min(h) * 22) / 100;
        if r < 2 {
            return;
        }
        let r2 = (r as u64) * (r as u64);

        for y in 0..h {
            let dy = if y < r {
                r - y
            } else if y >= h - r {
                y - (h - r - 1)
            } else {
                0
            };
            if dy == 0 {
                continue;
            }
            for x in 0..w {
                let dx = if x < r {
                    r - x
                } else if x >= w - r {
                    x - (w - r - 1)
                } else {
                    0
                };
                if dx == 0 {
                    continue;
                }
                let d2 = (dx as u64) * (dx as u64) + (dy as u64) * (dy as u64);
                if d2 > r2 {
                    self.bgra[((y as usize) * (w as usize) + (x as usize)) * 4 + 3] = 0;
                }
            }
        }
    }
}

/* ---------- App-Only Curtain background, frontmost watcher & renderer ---------- */

#[must_use]
pub fn parse_curtain_bg(spec: &str) -> Option<(u8, u8, u8, String)> {
    let hex = spec.strip_prefix('#').unwrap_or(spec);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b, format!("{r:02x}{g:02x}{b:02x}")))
}

#[must_use]
pub fn read_trimmed_first_line(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let first = content.lines().next().unwrap_or("");
    Some(first.trim().to_string())
}

#[must_use]
pub fn is_springboard_bundle_id(bid: &str) -> bool {
    if bid.is_empty() {
        return true;
    }
    bid.eq_ignore_ascii_case("com.apple.springboard")
        || bid.eq_ignore_ascii_case("com.apple.lockscreen")
        || bid.eq_ignore_ascii_case("springboard")
        || bid.eq_ignore_ascii_case("lockscreen")
        || bid.eq_ignore_ascii_case("none")
}

#[derive(Debug, Clone, Default)]
pub struct CurtainState {
    pub enabled: bool,
    pub curtain_active: bool,
    pub target_seen_frontmost: bool,
    pub auto_closed_on_exit: bool,
    pub exit_grace_start_ns: u64,
    pub curtain_frames_suppressed: u64,
    pub live_frames_rendered: u64,
    pub last_poll_mono_ns: u64,
    pub last_frontmost: String,
}

impl CurtainState {
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            curtain_active: enabled,
            ..Self::default()
        }
    }

    /// Pure deterministic state transition for a frontmost bundle ID observation.
    pub fn update_observation(
        &mut self,
        frontmost: Option<&str>,
        target_bundle_id: Option<&str>,
        auto_close_on_exit: bool,
        now_ns: u64,
    ) {
        if !self.enabled {
            return;
        }
        self.last_poll_mono_ns = now_ns;
        let fm = frontmost.unwrap_or("");
        self.last_frontmost.clear();
        self.last_frontmost.push_str(fm);

        let is_sb = frontmost.is_none() || is_springboard_bundle_id(fm);
        let is_target = if !is_sb {
            match target_bundle_id.filter(|s| !s.is_empty()) {
                None => true,
                Some(target) => fm.eq_ignore_ascii_case(target),
            }
        } else {
            false
        };

        if is_target {
            self.target_seen_frontmost = true;
            self.curtain_active = false;
            self.exit_grace_start_ns = 0;
        } else if is_sb {
            self.curtain_active = true;
            if auto_close_on_exit && self.target_seen_frontmost {
                if self.exit_grace_start_ns == 0 {
                    self.exit_grace_start_ns = now_ns;
                } else if now_ns.saturating_sub(self.exit_grace_start_ns) >= AUTO_CLOSE_GRACE_NS {
                    self.auto_closed_on_exit = true;
                }
            }
        } else {
            // Another non-SpringBoard app/sheet is frontmost: allow live frames, cancel exit grace.
            self.curtain_active = false;
            self.exit_grace_start_ns = 0;
        }
    }

    pub fn poll_file(
        &mut self,
        frontmost_path: Option<&Path>,
        target_bundle_id: Option<&str>,
        auto_close_on_exit: bool,
        now_ns: u64,
    ) {
        let Some(path) = frontmost_path else {
            return;
        };
        if !self.enabled {
            return;
        }
        let obs = read_trimmed_first_line(path);
        self.update_observation(obs.as_deref(), target_bundle_id, auto_close_on_exit, now_ns);
    }
}

pub fn render_curtain_bgra(
    dst: &mut [u8],
    w: u32,
    h: u32,
    bg_r: u8,
    bg_g: u8,
    bg_b: u8,
    icon: &AppIcon,
) {
    if w == 0 || h == 0 {
        return;
    }
    let pixels = (w as usize) * (h as usize);
    if dst.len() < pixels * 4 {
        return;
    }
    for px in dst[..pixels * 4].as_chunks_mut::<4>().0 {
        px[0] = bg_b;
        px[1] = bg_g;
        px[2] = bg_r;
        px[3] = 0xFF;
    }

    if !icon.loaded || icon.bgra.is_empty() || icon.width == 0 || icon.height == 0 {
        return;
    }

    let min_dim = w.min(h);
    let mut target = min_dim / 4;
    if target < 32 {
        target = min_dim.min(32);
    }
    if target > 160 {
        target = 160;
    }
    if target == 0 {
        return;
    }

    let mut dst_w = target;
    let mut dst_h = target;
    if icon.width > icon.height {
        dst_h = (((target as u64) * (icon.height as u64)) / (icon.width as u64)).max(1) as u32;
    } else if icon.height > icon.width {
        dst_w = (((target as u64) * (icon.width as u64)) / (icon.height as u64)).max(1) as u32;
    }

    let ox = w.saturating_sub(dst_w) / 2;
    let oy = h.saturating_sub(dst_h) / 2;

    for dy in 0..dst_h {
        if oy + dy >= h {
            break;
        }
        let sy = ((((dy as u64) * (icon.height as u64)) / (dst_h as u64)) as u32).min(icon.height - 1);
        for dx in 0..dst_w {
            if ox + dx >= w {
                break;
            }
            let sx =
                ((((dx as u64) * (icon.width as u64)) / (dst_w as u64)) as u32).min(icon.width - 1);
            let s_off = ((sy as usize) * (icon.width as usize) + (sx as usize)) * 4;
            let d_off = (((oy + dy) as usize) * (w as usize) + ((ox + dx) as usize)) * 4;
            let a = icon.bgra[s_off + 3] as u32;
            if a == 255 {
                dst[d_off] = icon.bgra[s_off];
                dst[d_off + 1] = icon.bgra[s_off + 1];
                dst[d_off + 2] = icon.bgra[s_off + 2];
                dst[d_off + 3] = 255;
            } else if a > 0 {
                let inv = 255 - a;
                dst[d_off] = ((icon.bgra[s_off] as u32 * a + dst[d_off] as u32 * inv + 127) / 255) as u8;
                dst[d_off + 1] =
                    ((icon.bgra[s_off + 1] as u32 * a + dst[d_off + 1] as u32 * inv + 127) / 255) as u8;
                dst[d_off + 2] =
                    ((icon.bgra[s_off + 2] as u32 * a + dst[d_off + 2] as u32 * inv + 127) / 255) as u8;
                dst[d_off + 3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_header_and_chunks() {
        let bgra = vec![0x10u8, 0x20, 0x30, 0xFF, 0x40, 0x50, 0x60, 0xFF];
        let png = encode_bgra_as_png(&bgra, 2, 1).expect("png");
        assert_eq!(&png[0..8], &[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n']);
        assert_eq!(&png[12..16], b"IHDR");
    }

    #[test]
    fn icon_decoders_ppm_pam_onixrgba() {
        let mut ppm = b"P6\n2 2\n255\n".to_vec();
        ppm.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
        let ic_ppm = AppIcon::decode_bytes(&ppm).expect("ppm");
        assert_eq!((ic_ppm.width, ic_ppm.height), (2, 2));
        assert_eq!(&ic_ppm.bgra[0..4], &[0, 0, 255, 255]);

        let mut pam = b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 4\nMAXVAL 255\nENDHDR\n".to_vec();
        pam.extend_from_slice(&[10, 20, 30, 128]);
        let ic_pam = AppIcon::decode_bytes(&pam).expect("pam");
        assert_eq!(&ic_pam.bgra[0..4], &[30, 20, 10, 128]);

        let mut raw = b"ONIXRGBA".to_vec();
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&[1, 2, 3, 4]);
        let ic_raw = AppIcon::decode_bytes(&raw).expect("onixrgba");
        assert_eq!(&ic_raw.bgra[0..4], &[3, 2, 1, 4]);
    }

    #[test]
    fn curtain_state_machine_auto_close() {
        let mut cs = CurtainState::new(true);
        assert!(cs.curtain_active);
        cs.update_observation(Some("com.apple.springboard"), Some("com.apple.Preferences"), true, 100);
        assert!(cs.curtain_active);
        assert!(!cs.auto_closed_on_exit);

        cs.update_observation(Some("com.apple.Preferences"), Some("com.apple.Preferences"), true, 200);
        assert!(!cs.curtain_active);
        assert!(cs.target_seen_frontmost);

        cs.update_observation(Some("com.apple.springboard"), Some("com.apple.Preferences"), true, 300);
        assert!(cs.curtain_active);
        assert!(!cs.auto_closed_on_exit);

        cs.update_observation(
            Some("com.apple.springboard"),
            Some("com.apple.Preferences"),
            true,
            300 + AUTO_CLOSE_GRACE_NS,
        );
        assert!(cs.auto_closed_on_exit);
    }
}
