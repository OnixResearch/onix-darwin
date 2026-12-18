// SPDX-License-Identifier: Apache-2.0

//! LaunchScreen splash icon loader (ONIXRGBA, PPM P6, PAM P7, PNG, BMP, JPEG)
//! and Apple-style dark rounded-card SDL2 splash renderer.

use std::ffi::c_int;
use std::fs;
use std::io::Read;
use std::path::Path;

use flate2::read::ZlibDecoder;
use onix_darwin_core::image::AppIcon;

use crate::jpeg::decode_jpeg_to_bgra;
use crate::sdl2_ffi::{
    SDL_BLENDMODE_BLEND, SDL_RenderClear, SDL_RenderCopy, SDL_RenderDrawLine, SDL_RenderFillRect,
    SDL_SetRenderDrawBlendMode, SDL_SetRenderDrawColor, SdlRect, SdlRenderer, SdlTexture,
};

pub const MAX_SPLASH_FILE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SPLASH_DIM: u32 = 4096;

/// Decodes splash icon bytes into an `AppIcon` (`BGRA8888`, tightly packed).
///
/// Supported formats:
/// - `ONIXRGBA`, Binary PPM (`P6`), Binary PAM (`P7`) via `onix_darwin_core::image::AppIcon`
/// - JPEG (`0xFF 0xD8`) via `crate::jpeg::decode_jpeg_to_bgra`
/// - Standard 8-bit non-interlaced PNG (Gray, RGB, GrayA, RGBA) via `flate2`
/// - Uncompressed 24-bit/32-bit BMP (`BM`)
#[must_use]
pub fn decode_splash_icon_bytes(buf: &[u8], verbose: bool) -> Option<AppIcon> {
    if buf.is_empty() || buf.len() > MAX_SPLASH_FILE_BYTES {
        return None;
    }

    if let Some(icon) = AppIcon::decode_bytes(buf) {
        return Some(icon);
    }

    // PNG signature
    if buf.len() >= 33 && &buf[0..8] == b"\x89PNG\r\n\x1a\n" {
        return decode_png_to_icon(buf);
    }

    // BMP signature
    if buf.len() >= 54 && &buf[0..2] == b"BM" {
        return decode_bmp_to_icon(buf);
    }

    // JPEG SOI signature
    if buf.len() >= 3 && buf[0] == 0xFF && buf[1] == 0xD8 {
        let mut bgra = Vec::new();
        match decode_jpeg_to_bgra(buf, &mut bgra) {
            Ok((w, h)) if (1..=MAX_SPLASH_DIM).contains(&w) && (1..=MAX_SPLASH_DIM).contains(&h) => {
                return Some(AppIcon {
                    bgra,
                    width: w,
                    height: h,
                    loaded: true,
                });
            }
            Ok(_) => return None,
            Err(err) => {
                if verbose {
                    eprintln!("onix-ios-window: splash JPEG decode failed: {err}");
                }
                return None;
            }
        }
    }

    None
}

/// Loads and decodes a splash icon file from disk.
#[must_use]
pub fn load_splash_icon(path: &Path, verbose: bool) -> Option<AppIcon> {
    if path.as_os_str().is_empty() {
        return None;
    }
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            if verbose {
                eprintln!(
                    "onix-ios-window: splash icon open({}) failed: {e}",
                    path.display()
                );
            }
            return None;
        }
    };
    if meta.len() == 0 || meta.len() > MAX_SPLASH_FILE_BYTES as u64 {
        return None;
    }
    let buf = fs::read(path).ok()?;
    let decoded = decode_splash_icon_bytes(&buf, verbose);
    if decoded.is_none() && verbose {
        eprintln!(
            "onix-ios-window: unsupported splash icon format at {} (expected PPM P6, PAM P7, ONIXRGBA, PNG, BMP, or JPEG)",
            path.display()
        );
    }
    decoded
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a = a as i32;
    let b = b as i32;
    let c = c as i32;
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

fn decode_png_to_icon(buf: &[u8]) -> Option<AppIcon> {
    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut color_type = 0u8;
    let mut ihdr_seen = false;
    let mut idat = Vec::new();

    while pos + 12 <= buf.len() {
        let len = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as usize;
        let ctype = &buf[pos + 4..pos + 8];
        pos += 8;
        if pos.checked_add(len)?.checked_add(4)? > buf.len() {
            return None;
        }
        let data = &buf[pos..pos + len];
        pos += len + 4; // skip payload + CRC

        match ctype {
            b"IHDR" => {
                if len != 13 {
                    return None;
                }
                width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                let bit_depth = data[8];
                color_type = data[9];
                let comp = data[10];
                let filt = data[11];
                let interlace = data[12];
                if bit_depth != 8
                    || comp != 0
                    || filt != 0
                    || interlace != 0
                    || !(1..=MAX_SPLASH_DIM).contains(&width)
                    || !(1..=MAX_SPLASH_DIM).contains(&height)
                {
                    return None;
                }
                ihdr_seen = true;
            }
            b"IDAT" => {
                idat.extend_from_slice(data);
                if idat.len() > MAX_SPLASH_FILE_BYTES {
                    return None;
                }
            }
            b"IEND" => break,
            _ => {}
        }
    }

    if !ihdr_seen || idat.is_empty() {
        return None;
    }

    let bpp: usize = match color_type {
        0 => 1, // Grayscale
        2 => 3, // RGB
        4 => 2, // Grayscale + Alpha
        6 => 4, // RGBA
        _ => return None,
    };

    let row_bytes = (width as usize).checked_mul(bpp)?;
    let expected_raw = (row_bytes + 1).checked_mul(height as usize)?;
    if expected_raw > 64 * 1024 * 1024 {
        return None;
    }

    let mut decoder = ZlibDecoder::new(idat.as_slice());
    let mut raw = Vec::with_capacity(expected_raw);
    decoder
        .by_ref()
        .take((expected_raw as u64) + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() != expected_raw {
        return None;
    }

    let mut prev_row = vec![0u8; row_bytes];
    let mut cur_row = vec![0u8; row_bytes];
    let mut bgra = Vec::with_capacity((width as usize) * (height as usize) * 4);

    for y in 0..(height as usize) {
        let src_off = y * (row_bytes + 1);
        let filter = raw[src_off];
        let scan = &raw[src_off + 1..src_off + 1 + row_bytes];
        for i in 0..row_bytes {
            let x = scan[i];
            let a = if i >= bpp { cur_row[i - bpp] } else { 0 };
            let b = prev_row[i];
            let c = if i >= bpp { prev_row[i - bpp] } else { 0 };
            cur_row[i] = match filter {
                0 => x,
                1 => x.wrapping_add(a),
                2 => x.wrapping_add(b),
                3 => x.wrapping_add((((a as u16) + (b as u16)) / 2) as u8),
                4 => x.wrapping_add(paeth_predictor(a, b, c)),
                _ => return None,
            };
        }
        match color_type {
            0 => {
                for &v in &cur_row {
                    bgra.extend_from_slice(&[v, v, v, 255]);
                }
            }
            2 => {
                for px in cur_row.as_chunks::<3>().0 {
                    bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
            }
            4 => {
                for px in cur_row.as_chunks::<2>().0 {
                    bgra.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                }
            }
            6 => {
                for px in cur_row.as_chunks::<4>().0 {
                    bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                }
            }
            _ => return None,
        }
        prev_row.copy_from_slice(&cur_row);
    }

    Some(AppIcon {
        bgra,
        width,
        height,
        loaded: true,
    })
}

fn decode_bmp_to_icon(buf: &[u8]) -> Option<AppIcon> {
    let pixel_offset = u32::from_le_bytes([buf[10], buf[11], buf[12], buf[13]]) as usize;
    let dib_size = u32::from_le_bytes([buf[14], buf[15], buf[16], buf[17]]);
    if dib_size < 40 || pixel_offset >= buf.len() {
        return None;
    }
    let w_raw = i32::from_le_bytes([buf[18], buf[19], buf[20], buf[21]]);
    let h_raw = i32::from_le_bytes([buf[22], buf[23], buf[24], buf[25]]);
    let planes = u16::from_le_bytes([buf[26], buf[27]]);
    let bpp = u16::from_le_bytes([buf[28], buf[29]]);
    let compression = u32::from_le_bytes([buf[30], buf[31], buf[32], buf[33]]);

    if planes != 1 || compression != 0 || (bpp != 24 && bpp != 32) || w_raw <= 0 || h_raw == 0 {
        return None;
    }
    let top_down = h_raw < 0;
    let width = w_raw as u32;
    let height = h_raw.unsigned_abs();
    if width > MAX_SPLASH_DIM || height > MAX_SPLASH_DIM {
        return None;
    }

    let bytes_per_px = (bpp / 8) as usize;
    let row_stride = ((width as usize) * bytes_per_px).div_ceil(4) * 4;
    let needed = pixel_offset.checked_add(row_stride.checked_mul(height as usize)?)?;
    if needed > buf.len() {
        return None;
    }

    let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
    for y in 0..(height as usize) {
        let src_y = if top_down {
            y
        } else {
            (height as usize) - 1 - y
        };
        let src_row = &buf[pixel_offset + src_y * row_stride..];
        let dst_row = &mut bgra[y * (width as usize) * 4..(y + 1) * (width as usize) * 4];
        for x in 0..(width as usize) {
            let s = x * bytes_per_px;
            let d = x * 4;
            dst_row[d] = src_row[s];
            dst_row[d + 1] = src_row[s + 1];
            dst_row[d + 2] = src_row[s + 2];
            dst_row[d + 3] = if bytes_per_px == 4 {
                src_row[s + 3]
            } else {
                255
            };
        }
    }

    Some(AppIcon {
        bgra,
        width,
        height,
        loaded: true,
    })
}

/* ---------- SDL2 LaunchScreen splash renderer ---------- */

#[must_use]
pub fn isqrt_u64(n: u64) -> u32 {
    if n == 0 {
        return 0;
    }
    let mut x = n;
    let mut y = (x + 1) >> 1;
    while y < x {
        x = y;
        y = (x + n / x) >> 1;
    }
    x as u32
}

fn render_fill_rounded_rect(ren: *mut SdlRenderer, r: SdlRect, mut radius: c_int) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let max_r = r.w.min(r.h) / 2;
    if radius > max_r {
        radius = max_r;
    }
    if radius <= 0 {
        unsafe {
            SDL_RenderFillRect(ren, &r);
        }
        return;
    }
    let mid = SdlRect {
        x: r.x,
        y: r.y + radius,
        w: r.w,
        h: r.h - 2 * radius,
    };
    if mid.h > 0 {
        unsafe {
            SDL_RenderFillRect(ren, &mid);
        }
    }
    let r2 = (radius as u64) * (radius as u64);
    for dy in 0..radius {
        let vy = (radius - dy) as u64;
        let dx = if vy * vy < r2 {
            isqrt_u64(r2 - vy * vy) as c_int
        } else {
            0
        };
        let inset = radius - dx;
        let x1 = r.x + inset;
        let x2 = r.x + r.w - 1 - inset;
        if x1 <= x2 {
            unsafe {
                SDL_RenderDrawLine(ren, x1, r.y + dy, x2, r.y + dy);
                SDL_RenderDrawLine(ren, x1, r.y + r.h - 1 - dy, x2, r.y + r.h - 1 - dy);
            }
        }
    }
}

/// Compact 5x7 uppercase/digit/punctuation glyph table for splash caption text.
#[must_use]
pub const fn splash_glyph_5x7(ch: u8) -> [u8; 5] {
    let uc = if ch >= b'a' && ch <= b'z' {
        ch - b'a' + b'A'
    } else {
        ch
    };
    match uc {
        b'A' => [0x7E, 0x11, 0x11, 0x11, 0x7E],
        b'B' => [0x7F, 0x49, 0x49, 0x49, 0x36],
        b'C' => [0x3E, 0x41, 0x41, 0x41, 0x22],
        b'D' => [0x7F, 0x41, 0x41, 0x22, 0x1C],
        b'E' => [0x7F, 0x49, 0x49, 0x49, 0x41],
        b'F' => [0x7F, 0x09, 0x09, 0x09, 0x01],
        b'G' => [0x3E, 0x41, 0x49, 0x49, 0x7A],
        b'H' => [0x7F, 0x08, 0x08, 0x08, 0x7F],
        b'I' => [0x00, 0x41, 0x7F, 0x41, 0x00],
        b'J' => [0x20, 0x40, 0x41, 0x3F, 0x01],
        b'K' => [0x7F, 0x08, 0x14, 0x22, 0x41],
        b'L' => [0x7F, 0x40, 0x40, 0x40, 0x40],
        b'M' => [0x7F, 0x02, 0x0C, 0x02, 0x7F],
        b'N' => [0x7F, 0x04, 0x08, 0x10, 0x7F],
        b'O' => [0x3E, 0x41, 0x41, 0x41, 0x3E],
        b'P' => [0x7F, 0x09, 0x09, 0x09, 0x06],
        b'Q' => [0x3E, 0x41, 0x51, 0x21, 0x5E],
        b'R' => [0x7F, 0x09, 0x19, 0x29, 0x46],
        b'S' => [0x46, 0x49, 0x49, 0x49, 0x31],
        b'T' => [0x01, 0x01, 0x7F, 0x01, 0x01],
        b'U' => [0x3F, 0x40, 0x40, 0x40, 0x3F],
        b'V' => [0x1F, 0x20, 0x40, 0x20, 0x1F],
        b'W' => [0x3F, 0x40, 0x38, 0x40, 0x3F],
        b'X' => [0x63, 0x14, 0x08, 0x14, 0x63],
        b'Y' => [0x07, 0x08, 0x70, 0x08, 0x07],
        b'Z' => [0x61, 0x51, 0x49, 0x45, 0x43],
        b'0' => [0x3E, 0x51, 0x49, 0x45, 0x3E],
        b'1' => [0x00, 0x42, 0x7F, 0x40, 0x00],
        b'2' => [0x42, 0x61, 0x51, 0x49, 0x46],
        b'3' => [0x21, 0x41, 0x45, 0x4B, 0x31],
        b'4' => [0x18, 0x14, 0x12, 0x7F, 0x10],
        b'5' => [0x27, 0x45, 0x45, 0x45, 0x39],
        b'6' => [0x3C, 0x4A, 0x49, 0x49, 0x30],
        b'7' => [0x01, 0x71, 0x09, 0x05, 0x03],
        b'8' => [0x36, 0x49, 0x49, 0x49, 0x36],
        b'9' => [0x06, 0x49, 0x49, 0x29, 0x1E],
        b'.' => [0x00, 0x60, 0x60, 0x00, 0x00],
        b'-' => [0x08, 0x08, 0x08, 0x08, 0x08],
        b'_' => [0x40, 0x40, 0x40, 0x40, 0x40],
        b':' => [0x00, 0x36, 0x36, 0x00, 0x00],
        b'/' => [0x20, 0x10, 0x08, 0x04, 0x02],
        b'(' => [0x00, 0x1C, 0x22, 0x41, 0x00],
        b')' => [0x00, 0x41, 0x22, 0x1C, 0x00],
        b'!' => [0x00, 0x00, 0x5F, 0x00, 0x00],
        b'?' => [0x02, 0x01, 0x51, 0x09, 0x06],
        _ => [0x00; 5],
    }
}

fn render_splash_text_centered(
    ren: *mut SdlRenderer,
    text: &str,
    cx: c_int,
    y: c_int,
    max_w: c_int,
    mut scale: c_int,
) {
    if text.is_empty() || scale <= 0 {
        return;
    }
    let bytes = text.as_bytes();
    let len = bytes.len().min(48);
    let mut step = 6 * scale;
    while scale > 1 && (len as c_int) * step > max_w {
        scale -= 1;
        step = 6 * scale;
    }
    let total_w = (len as c_int) * step - scale;
    let x0 = cx - total_w / 2;
    for (i, &ch) in bytes[..len].iter().enumerate() {
        let cols = splash_glyph_5x7(ch);
        for (c, &col_bits) in cols.iter().enumerate() {
            for row in 0..7 {
                if ((col_bits >> row) & 1) != 0 {
                    let px = SdlRect {
                        x: x0 + (i as c_int) * step + (c as c_int) * scale,
                        y: y + row * scale,
                        w: scale,
                        h: scale,
                    };
                    unsafe {
                        SDL_RenderFillRect(ren, &px);
                    }
                }
            }
        }
    }
}

/// Renders the Apple-style dark rounded-card LaunchScreen before frame 1 arrives.
pub fn render_launch_splash(
    ren: *mut SdlRenderer,
    out_w: c_int,
    out_h: c_int,
    icon_tex: *mut SdlTexture,
    splash_text: Option<&str>,
    elapsed_ns: u64,
) {
    if out_w <= 0 || out_h <= 0 {
        return;
    }

    unsafe {
        SDL_SetRenderDrawBlendMode(ren, SDL_BLENDMODE_BLEND);
        SDL_SetRenderDrawColor(ren, 17, 18, 22, 255);
        SDL_RenderClear(ren);
    }

    let mut card_w = (out_w * 72) / 100;
    let mut card_h = (out_h * 44) / 100;
    if card_w > 380 {
        card_w = 380;
    }
    if card_w < 200 && out_w >= 220 {
        card_w = 200;
    }
    if card_w > out_w - 24 {
        card_w = out_w - 24;
    }
    if card_h > 340 {
        card_h = 340;
    }
    if card_h < 220 && out_h >= 240 {
        card_h = 220;
    }
    if card_h > out_h - 24 {
        card_h = out_h - 24;
    }
    if card_w <= 0 || card_h <= 0 {
        return;
    }

    let card = SdlRect {
        x: (out_w - card_w) / 2,
        y: (out_h - card_h) / 2,
        w: card_w,
        h: card_h,
    };
    let card_radius = 28.min(card_w / 6).min(card_h / 6);

    let border = SdlRect {
        x: card.x - 1,
        y: card.y - 1,
        w: card.w + 2,
        h: card.h + 2,
    };
    unsafe {
        SDL_SetRenderDrawColor(ren, 46, 48, 58, 255);
    }
    render_fill_rounded_rect(ren, border, card_radius + 1);

    unsafe {
        SDL_SetRenderDrawColor(ren, 28, 29, 34, 255);
    }
    render_fill_rounded_rect(ren, card, card_radius);

    let icon_size = (card_w.min(card_h) * 42 / 100).clamp(48, 128);
    let icon_rect = SdlRect {
        x: card.x + (card.w - icon_size) / 2,
        y: card.y + (card.h * 20) / 100,
        w: icon_size,
        h: icon_size,
    };

    if !icon_tex.is_null() {
        unsafe {
            SDL_RenderCopy(ren, icon_tex, std::ptr::null(), &icon_rect);
        }
    } else {
        unsafe {
            SDL_SetRenderDrawColor(ren, 44, 46, 56, 255);
        }
        render_fill_rounded_rect(ren, icon_rect, (icon_size * 22) / 100);
        let inner = SdlRect {
            x: icon_rect.x + icon_size / 4,
            y: icon_rect.y + icon_size / 4,
            w: icon_size / 2,
            h: icon_size / 2,
        };
        unsafe {
            SDL_SetRenderDrawColor(ren, 10, 132, 255, 220);
        }
        render_fill_rounded_rect(ren, inner, inner.w / 3);
    }

    let text_y = icon_rect.y + icon_rect.h + 22;
    if let Some(txt) = splash_text.filter(|s| !s.is_empty()) {
        unsafe {
            SDL_SetRenderDrawColor(ren, 209, 213, 219, 255);
        }
        render_splash_text_centered(ren, txt, card.x + card.w / 2, text_y, card.w - 32, 2);
    }

    let bar_w = ((card.w * 58) / 100).max(60);
    let bar_h = 6;
    let bar_x = card.x + (card.w - bar_w) / 2;
    let bar_y = card.y + card.h - 32;
    let track = SdlRect {
        x: bar_x,
        y: bar_y,
        w: bar_w,
        h: bar_h,
    };
    unsafe {
        SDL_SetRenderDrawColor(ren, 44, 46, 56, 255);
    }
    render_fill_rounded_rect(ren, track, bar_h / 2);

    const PERIOD_NS: u64 = 1_400_000_000;
    let t = ((elapsed_ns % PERIOD_NS) as f64) / (PERIOD_NS as f64);
    let p = if t < 0.5 { t * 2.0 } else { (1.0 - t) * 2.0 };
    let eased = p * p * (3.0 - 2.0 * p);
    let pill_w = ((bar_w * 34) / 100).max(18);
    let travel = bar_w - pill_w;
    let pill_x = bar_x + (((travel as f64) * eased + 0.5) as c_int);
    let pill = SdlRect {
        x: pill_x,
        y: bar_y,
        w: pill_w,
        h: bar_h,
    };
    unsafe {
        SDL_SetRenderDrawColor(ren, 10, 132, 255, 255);
    }
    render_fill_rounded_rect(ren, pill, bar_h / 2);
}
