// SPDX-License-Identifier: Apache-2.0

//! Pure-Rust PNG validation, Apple CgBI PNG -> standard RGBA/RGB PNG conversion,
//! PNG -> PPM P6 conversion (composited over dark LaunchScreen backdrop `#16171b`),
//! and SFBR v3 framebuffer ring screenshot capture & PNG encoding.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use flate2::read::{DeflateDecoder, ZlibDecoder};
use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::common::sanitize_desktop_id;
use crate::config::is_readable_file;

pub const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
const BG_R: u32 = 22;
const BG_G: u32 = 23;
const BG_B: u32 = 27;

const SFBR_MAGIC: &[u8; 4] = b"SFBR";
const SFBR_HEADER_SIZE: usize = 4096;
const MAX_DECOMPRESSED_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DecodedPng {
    pub width: u32,
    pub height: u32,
    pub converted_cgbi: bool,
    pub std_bytes: Vec<u8>,
}

const fn make_crc32_table() -> [u32; 256] {
    ::onix_darwin_core::vein_shared::make_crc32_table()
}

const CRC32_TABLE: [u32; 256] = make_crc32_table();

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = CRC32_TABLE[((crc ^ (b as u32)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

pub fn png_push_chunk(out: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(ctype);
    out.extend_from_slice(data);
    let mut crc = 0xFFFF_FFFFu32;
    crc = crc32_update(crc, ctype);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(crc ^ 0xFFFF_FFFFu32).to_be_bytes());
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let a_i = i32::from(a);
    let b_i = i32::from(b);
    let c_i = i32::from(c);
    let p = a_i + b_i - c_i;
    let pa = (p - a_i).abs();
    let pb = (p - b_i).abs();
    let pc = (p - c_i).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn unfilter_scanlines(raw: &[u8], width: usize, height: usize, bpp: usize) -> Option<Vec<Vec<u8>>> {
    let stride = width.checked_mul(bpp)?;
    let expected = height.checked_mul(stride.checked_add(1)?)?;
    if raw.len() < expected {
        return None;
    }
    let mut rows = Vec::with_capacity(height);
    let mut prev = vec![0u8; stride];
    let mut pos = 0usize;
    for _ in 0..height {
        let ftype = raw[pos];
        pos += 1;
        let line = &raw[pos..pos + stride];
        pos += stride;
        let mut recon = vec![0u8; stride];
        match ftype {
            0 => recon.copy_from_slice(line),
            1 => {
                for i in 0..stride {
                    let left = if i >= bpp { recon[i - bpp] } else { 0 };
                    recon[i] = line[i].wrapping_add(left);
                }
            }
            2 => {
                for i in 0..stride {
                    recon[i] = line[i].wrapping_add(prev[i]);
                }
            }
            3 => {
                for i in 0..stride {
                    let left = if i >= bpp { u16::from(recon[i - bpp]) } else { 0 };
                    let up = u16::from(prev[i]);
                    recon[i] = line[i].wrapping_add(((left + up) >> 1) as u8);
                }
            }
            4 => {
                for i in 0..stride {
                    let left = if i >= bpp { recon[i - bpp] } else { 0 };
                    let up = prev[i];
                    let up_left = if i >= bpp { prev[i - bpp] } else { 0 };
                    recon[i] = line[i].wrapping_add(paeth(left, up, up_left));
                }
            }
            _ => return None,
        }
        prev.copy_from_slice(&recon);
        rows.push(recon);
    }
    Some(rows)
}

fn parse_png_chunks(data: &[u8]) -> Option<Vec<([u8; 4], &[u8])>> {
    if data.len() < 33 || data[..8] != PNG_SIG {
        return None;
    }
    let mut pos = 8usize;
    let mut chunks = Vec::new();
    let mut saw_iend = false;
    while pos + 12 <= data.len() {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let ctype = [data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]];
        let cend = pos.checked_add(8)?.checked_add(len)?;
        if cend.checked_add(4)? > data.len() {
            return None;
        }
        chunks.push((ctype, &data[pos + 8..cend]));
        pos = cend + 4;
        if &ctype == b"IEND" {
            saw_iend = true;
            break;
        }
    }
    if chunks.is_empty() || !saw_iend {
        return None;
    }
    Some(chunks)
}

fn zlib_compress(data: &[u8]) -> Option<Vec<u8>> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::new(6));
    enc.write_all(data).ok()?;
    enc.finish().ok()
}

fn decompress_idat(idat: &[u8], raw_deflate: bool) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let n = if raw_deflate {
        DeflateDecoder::new(idat)
            .take(MAX_DECOMPRESSED_BYTES + 1)
            .read_to_end(&mut out)
            .ok()?
    } else {
        ZlibDecoder::new(idat)
            .take(MAX_DECOMPRESSED_BYTES + 1)
            .read_to_end(&mut out)
            .ok()?
    };
    if (n as u64) > MAX_DECOMPRESSED_BYTES {
        return None;
    }
    Some(out)
}

/// Validate a standard PNG or convert an Apple CgBI PNG into standard RGBA/RGB PNG.
#[must_use]
pub fn decode_or_convert_png(data: &[u8]) -> Option<DecodedPng> {
    let chunks = parse_png_chunks(data)?;
    let has_cgbi = chunks.iter().any(|(ct, _)| ct == b"CgBI");
    let ihdr = chunks.iter().find(|(ct, _)| ct == b"IHDR").map(|(_, cd)| *cd)?;
    if ihdr.len() != 13 {
        return None;
    }
    let width = u32::from_be_bytes([ihdr[0], ihdr[1], ihdr[2], ihdr[3]]);
    let height = u32::from_be_bytes([ihdr[4], ihdr[5], ihdr[6], ihdr[7]]);
    let bit_depth = ihdr[8];
    let color_type = ihdr[9];
    let comp = ihdr[10];
    let filt = ihdr[11];
    let interlace = ihdr[12];
    if width == 0 || height == 0 {
        return None;
    }
    let mut idat = Vec::new();
    for (ct, cd) in &chunks {
        if ct == b"IDAT" {
            idat.extend_from_slice(cd);
        }
    }
    if idat.is_empty() {
        return None;
    }

    if !has_cgbi {
        if &chunks[0].0 != b"IHDR" {
            return None;
        }
        let _ = decompress_idat(&idat, false)?;
        return Some(DecodedPng {
            width,
            height,
            converted_cgbi: false,
            std_bytes: data.to_vec(),
        });
    }

    if bit_depth != 8 || interlace != 0 {
        return None;
    }
    let bpp = match color_type {
        0 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    let raw = decompress_idat(&idat, true)?;
    let rows = unfilter_scanlines(&raw, width as usize, height as usize, bpp)?;

    let mut out_scanlines = Vec::with_capacity((height as usize) * (width as usize * bpp + 1));
    for row in &rows {
        out_scanlines.push(0);
        match color_type {
            6 => {
                for px in row.as_chunks::<4>().0 {
                    let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
                    if a == 0 {
                        out_scanlines.extend_from_slice(&[0, 0, 0, 0]);
                    } else if a == 255 {
                        out_scanlines.extend_from_slice(&[r, g, b, 255]);
                    } else {
                        let a_u = u32::from(a);
                        let half = a_u >> 1;
                        let ur = ((u32::from(r) * 255 + half) / a_u).min(255) as u8;
                        let ug = ((u32::from(g) * 255 + half) / a_u).min(255) as u8;
                        let ub = ((u32::from(b) * 255 + half) / a_u).min(255) as u8;
                        out_scanlines.extend_from_slice(&[ur, ug, ub, a]);
                    }
                }
            }
            2 => {
                for px in row.as_chunks::<3>().0 {
                    out_scanlines.extend_from_slice(&[px[2], px[1], px[0]]);
                }
            }
            4 => {
                for px in row.as_chunks::<2>().0 {
                    let (v, a) = (px[0], px[1]);
                    if a == 0 {
                        out_scanlines.extend_from_slice(&[0, 0]);
                    } else if a == 255 {
                        out_scanlines.extend_from_slice(&[v, 255]);
                    } else {
                        let a_u = u32::from(a);
                        let half = a_u >> 1;
                        let uv = ((u32::from(v) * 255 + half) / a_u).min(255) as u8;
                        out_scanlines.extend_from_slice(&[uv, a]);
                    }
                }
            }
            _ => out_scanlines.extend_from_slice(row),
        }
    }

    let mut new_ihdr = [0u8; 13];
    new_ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    new_ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    new_ihdr[8] = bit_depth;
    new_ihdr[9] = color_type;
    new_ihdr[10] = comp;
    new_ihdr[11] = filt;
    new_ihdr[12] = 0;

    let new_idat = zlib_compress(&out_scanlines)?;
    let mut std_png = Vec::with_capacity(8 + 25 + 12 + new_idat.len() + 12);
    std_png.extend_from_slice(&PNG_SIG);
    png_push_chunk(&mut std_png, b"IHDR", &new_ihdr);
    png_push_chunk(&mut std_png, b"IDAT", &new_idat);
    png_push_chunk(&mut std_png, b"IEND", &[]);
    Some(DecodedPng {
        width,
        height,
        converted_cgbi: true,
        std_bytes: std_png,
    })
}

/// Convert a PNG (standard or Apple CgBI) to PPM P6 composited over `#16171b`.
pub fn convert_png_to_ppm(src_png: &Path, dst_ppm: &Path) -> Result<(), String> {
    let data = fs::read(src_png).map_err(|e| format!("failed to read {}: {e}", src_png.display()))?;
    let chunks = parse_png_chunks(&data).ok_or_else(|| "invalid PNG file".to_string())?;
    let has_cgbi = chunks.iter().any(|(ct, _)| ct == b"CgBI");
    let ihdr = chunks
        .iter()
        .find(|(ct, _)| ct == b"IHDR")
        .map(|(_, cd)| *cd)
        .ok_or_else(|| "missing IHDR".to_string())?;
    if ihdr.len() != 13 {
        return Err("invalid IHDR length".to_string());
    }
    let width = u32::from_be_bytes([ihdr[0], ihdr[1], ihdr[2], ihdr[3]]) as usize;
    let height = u32::from_be_bytes([ihdr[4], ihdr[5], ihdr[6], ihdr[7]]) as usize;
    let bit_depth = ihdr[8];
    let color_type = ihdr[9];
    let interlace = ihdr[12];
    if width == 0 || height == 0 || bit_depth != 8 || interlace != 0 {
        return Err("unsupported PNG format".to_string());
    }
    let bpp = match color_type {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return Err("unsupported PNG color type".to_string()),
    };
    let mut idat = Vec::new();
    for (ct, cd) in &chunks {
        if ct == b"IDAT" {
            idat.extend_from_slice(cd);
        }
    }
    if idat.is_empty() {
        return Err("missing IDAT".to_string());
    }
    let plte = chunks
        .iter()
        .find(|(ct, _)| ct == b"PLTE")
        .map(|(_, cd)| *cd)
        .unwrap_or(&[]);
    let trns = chunks
        .iter()
        .find(|(ct, _)| ct == b"tRNS")
        .map(|(_, cd)| *cd)
        .unwrap_or(&[]);

    let raw = decompress_idat(&idat, has_cgbi).ok_or_else(|| "PNG decompress failed".to_string())?;
    let rows = unfilter_scanlines(&raw, width, height, bpp)
        .ok_or_else(|| "PNG unfilter failed".to_string())?;

    let mut rgb = Vec::with_capacity(width * height * 3);
    for row in &rows {
        match color_type {
            6 => {
                for px in row.as_chunks::<4>().0 {
                    if has_cgbi {
                        let (b, g, r, a) = (
                            u32::from(px[0]),
                            u32::from(px[1]),
                            u32::from(px[2]),
                            u32::from(px[3]),
                        );
                        let inv = 255 - a;
                        rgb.push((r + ((BG_R * inv + 127) / 255)).min(255) as u8);
                        rgb.push((g + ((BG_G * inv + 127) / 255)).min(255) as u8);
                        rgb.push((b + ((BG_B * inv + 127) / 255)).min(255) as u8);
                    } else {
                        let (r, g, b, a) = (
                            u32::from(px[0]),
                            u32::from(px[1]),
                            u32::from(px[2]),
                            u32::from(px[3]),
                        );
                        if a == 255 {
                            rgb.extend_from_slice(&[px[0], px[1], px[2]]);
                        } else if a == 0 {
                            rgb.extend_from_slice(&[BG_R as u8, BG_G as u8, BG_B as u8]);
                        } else {
                            let inv = 255 - a;
                            rgb.push(((r * a + BG_R * inv + 127) / 255) as u8);
                            rgb.push(((g * a + BG_G * inv + 127) / 255) as u8);
                            rgb.push(((b * a + BG_B * inv + 127) / 255) as u8);
                        }
                    }
                }
            }
            2 => {
                if has_cgbi {
                    for px in row.as_chunks::<3>().0 {
                        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
                    }
                } else {
                    rgb.extend_from_slice(row);
                }
            }
            0 => {
                for &v in row {
                    rgb.extend_from_slice(&[v, v, v]);
                }
            }
            4 => {
                for px in row.as_chunks::<2>().0 {
                    let (v, a) = (u32::from(px[0]), u32::from(px[1]));
                    let inv = 255 - a;
                    if has_cgbi {
                        rgb.push((v + ((BG_R * inv + 127) / 255)).min(255) as u8);
                        rgb.push((v + ((BG_G * inv + 127) / 255)).min(255) as u8);
                        rgb.push((v + ((BG_B * inv + 127) / 255)).min(255) as u8);
                    } else {
                        rgb.push(((v * a + BG_R * inv + 127) / 255) as u8);
                        rgb.push(((v * a + BG_G * inv + 127) / 255) as u8);
                        rgb.push(((v * a + BG_B * inv + 127) / 255) as u8);
                    }
                }
            }
            3 => {
                if plte.len() < 3 {
                    return Err("missing PLTE".to_string());
                }
                for &idx in row {
                    let poff = (idx as usize) * 3;
                    let (r, g, b) = if poff + 3 <= plte.len() {
                        (
                            u32::from(plte[poff]),
                            u32::from(plte[poff + 1]),
                            u32::from(plte[poff + 2]),
                        )
                    } else {
                        (BG_R, BG_G, BG_B)
                    };
                    let a = if (idx as usize) < trns.len() {
                        u32::from(trns[idx as usize])
                    } else {
                        255
                    };
                    let inv = 255 - a;
                    rgb.push(((r * a + BG_R * inv + 127) / 255) as u8);
                    rgb.push(((g * a + BG_G * inv + 127) / 255) as u8);
                    rgb.push(((b * a + BG_B * inv + 127) / 255) as u8);
                }
            }
            _ => return Err("unsupported PNG color type".to_string()),
        }
    }

    if let Some(parent) = dst_ppm.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let tmp_path = format!("{}.tmp.{}", dst_ppm.display(), std::process::id());
    {
        let mut f = fs::File::create(&tmp_path)
            .map_err(|e| format!("create {tmp_path}: {e}"))?;
        let header = format!("P6\n{width} {height}\n255\n");
        f.write_all(header.as_bytes())
            .and_then(|()| f.write_all(&rgb))
            .map_err(|e| format!("write {tmp_path}: {e}"))?;
    }
    let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o644));
    fs::rename(&tmp_path, dst_ppm)
        .map_err(|e| format!("rename to {}: {e}", dst_ppm.display()))?;
    Ok(())
}

#[must_use]
pub fn resolve_icon_ppm(
    src: &str,
    fallback_ppm: &str,
    splash_icon_source: &str,
    app_bundle_id: &str,
    runtime_dir: &str,
) -> Option<String> {
    if src.is_empty() || !is_readable_file(Path::new(src)) {
        return None;
    }
    if !fallback_ppm.is_empty()
        && is_readable_file(Path::new(fallback_ppm))
        && src == splash_icon_source
    {
        return Some(fallback_ppm.to_string());
    }
    let low = src.to_ascii_lowercase();
    if low.ends_with(".ppm") || low.ends_with(".pam") {
        Some(src.to_string())
    } else if low.ends_with(".png") {
        let slug = if app_bundle_id.is_empty() {
            "default".to_string()
        } else {
            sanitize_desktop_id(app_bundle_id)
        };
        let out_ppm = format!("{runtime_dir}/onix-ios-icon-{slug}.ppm");
        if convert_png_to_ppm(Path::new(src), Path::new(&out_ppm)).is_ok() {
            Some(out_ppm)
        } else {
            None
        }
    } else {
        Some(src.to_string())
    }
}

pub fn encode_bgra_png_zlib(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, String> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w * 4;
    if bgra.len() < row_bytes * h {
        return Err("BGRA buffer shorter than expected".to_string());
    }
    let mut raw = vec![0u8; (row_bytes + 1) * h];
    for y in 0..h {
        let src_row = &bgra[y * row_bytes..(y + 1) * row_bytes];
        let dst_row = &mut raw[y * (row_bytes + 1)..(y + 1) * (row_bytes + 1)];
        dst_row[0] = 0;
        for x in 0..w {
            dst_row[1 + x * 4] = src_row[x * 4 + 2];
            dst_row[1 + x * 4 + 1] = src_row[x * 4 + 1];
            dst_row[1 + x * 4 + 2] = src_row[x * 4];
            dst_row[1 + x * 4 + 3] = 0xFF;
        }
    }
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    let idat = zlib_compress(&raw).ok_or_else(|| "PNG zlib compression failed".to_string())?;
    let mut out = Vec::with_capacity(8 + 25 + 12 + idat.len() + 12);
    out.extend_from_slice(&PNG_SIG);
    png_push_chunk(&mut out, b"IHDR", &ihdr);
    png_push_chunk(&mut out, b"IDAT", &idat);
    png_push_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn crop_bgra(bgra: &[u8], src_w: u32, src_h: u32, cx: u32, cy: u32, cw: u32, ch: u32) -> Vec<u8> {
    if cx == 0 && cy == 0 && cw == src_w && ch == src_h {
        return bgra.to_vec();
    }
    let src_stride = (src_w as usize) * 4;
    let dst_stride = (cw as usize) * 4;
    let x_off = (cx as usize) * 4;
    let mut out = vec![0u8; dst_stride * (ch as usize)];
    for row in 0..(ch as usize) {
        let s_off = ((cy as usize) + row) * src_stride + x_off;
        let d_off = row * dst_stride;
        out[d_off..d_off + dst_stride].copy_from_slice(&bgra[s_off..s_off + dst_stride]);
    }
    out
}

fn rotate_bgra(bgra: Vec<u8>, width: u32, height: u32, deg: u32) -> (u32, u32, Vec<u8>) {
    if deg == 0 {
        return (width, height, bgra);
    }
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w * h * 4];
    match deg {
        180 => {
            let n = w * h;
            for i in 0..n {
                let s = (n - 1 - i) * 4;
                let d = i * 4;
                out[d..d + 4].copy_from_slice(&bgra[s..s + 4]);
            }
            (width, height, out)
        }
        90 => {
            for sy in 0..h {
                let dx = h - 1 - sy;
                for sx in 0..w {
                    let s = (sy * w + sx) * 4;
                    let d = (sx * h + dx) * 4;
                    out[d..d + 4].copy_from_slice(&bgra[s..s + 4]);
                }
            }
            (height, width, out)
        }
        270 => {
            for sy in 0..h {
                let dx = sy;
                for sx in 0..w {
                    let dy = w - 1 - sx;
                    let s = (sy * w + sx) * 4;
                    let d = (dy * h + dx) * 4;
                    out[d..d + 4].copy_from_slice(&bgra[s..s + 4]);
                }
            }
            (height, width, out)
        }
        _ => (width, height, bgra),
    }
}

pub struct ScreenshotResult {
    pub width: u32,
    pub height: u32,
    pub seq: u64,
}

pub fn capture_sfbr_screenshot(
    ring_path: &Path,
    out_path: &Path,
    trim_chrome: bool,
    crop_spec: Option<&str>,
    rotate_deg: u32,
) -> Result<ScreenshotResult, String> {
    use std::os::unix::fs::FileExt;

    let (file, writable) = match OpenOptions::new().read(true).write(true).open(ring_path) {
        Ok(f) => (f, true),
        Err(_) => (
            OpenOptions::new()
                .read(true)
                .open(ring_path)
                .map_err(|e| format!("failed to open {}: {e}", ring_path.display()))?,
            false,
        ),
    };
    let size = file
        .metadata()
        .map_err(|e| format!("stat {}: {e}", ring_path.display()))?
        .len() as usize;
    if size < SFBR_HEADER_SIZE {
        return Err(format!("SFBR ring too small ({size} bytes)"));
    }

    let mut prefix = [0u8; 16];
    file.read_exact_at(&mut prefix, 0)
        .map_err(|e| format!("read SFBR header: {e}"))?;
    if &prefix[0..4] != SFBR_MAGIC {
        return Err("invalid SFBR ring magic".to_string());
    }
    let version = u32::from_le_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]);
    let init_slots = u32::from_le_bytes([prefix[8], prefix[9], prefix[10], prefix[11]]);
    let init_slot_bytes = u32::from_le_bytes([prefix[12], prefix[13], prefix[14], prefix[15]]);
    if init_slots < 1 || init_slot_bytes < 4 {
        return Err("invalid SFBR ring geometry".to_string());
    }
    // Stamp consumer demand deadline BEFORE reading header/frame so a paused producer wakes up.
    if writable && version >= 3 {
        let now_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let want_ns = now_ns.saturating_add(3_000_000_000);
        let _ = file.write_all_at(&want_ns.to_le_bytes(), 48);
    }

    let mut hdr = [0u8; SFBR_HEADER_SIZE];
    let max_wait_attempts = if writable && version >= 3 { 15 } else { 1 };
    let mut frame_result: Option<(u64, u32, u32, Vec<u8>)> = None;
    let mut last_torn = false;

    for attempt in 0..max_wait_attempts {
        let cur_size = file
            .metadata()
            .map_err(|e| format!("stat {}: {e}", ring_path.display()))?
            .len() as usize;
        if cur_size < SFBR_HEADER_SIZE {
            return Err(format!("SFBR ring too small ({cur_size} bytes)"));
        }
        file.read_exact_at(&mut hdr, 0)
            .map_err(|e| format!("read SFBR header: {e}"))?;
        let slots = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        let slot_bytes = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
        if slots < 1 || slot_bytes < 4 {
            return Err("invalid SFBR ring geometry".to_string());
        }
        let seq = u64::from_le_bytes([
            hdr[32], hdr[33], hdr[34], hdr[35], hdr[36], hdr[37], hdr[38], hdr[39],
        ]);
        let latest = u32::from_le_bytes([hdr[40], hdr[41], hdr[42], hdr[43]]);
        let first = (latest % slots) as usize;
        let mut cand_indices = Vec::with_capacity(slots as usize);
        cand_indices.push(first);
        for i in 0..(slots as usize) {
            if i != first {
                cand_indices.push(i);
            }
        }

        let mut chosen = None;
        for idx in cand_indices {
            let off = 64 + 32 * idx;
            if off + 32 > SFBR_HEADER_SIZE {
                continue;
            }
            let sseq = u64::from_le_bytes([
                hdr[off],
                hdr[off + 1],
                hdr[off + 2],
                hdr[off + 3],
                hdr[off + 4],
                hdr[off + 5],
                hdr[off + 6],
                hdr[off + 7],
            ]);
            let w = u32::from_le_bytes([hdr[off + 16], hdr[off + 17], hdr[off + 18], hdr[off + 19]]);
            let h = u32::from_le_bytes([hdr[off + 20], hdr[off + 21], hdr[off + 22], hdr[off + 23]]);
            let stride =
                u32::from_le_bytes([hdr[off + 24], hdr[off + 25], hdr[off + 26], hdr[off + 27]]);
            if sseq > 0 && w > 0 && h > 0 && stride >= w.saturating_mul(4) {
                chosen = Some((idx, off, sseq, w, h, stride));
                break;
            }
        }

        let Some((idx, slot_off, sseq, w, h, stride)) = chosen else {
            if attempt + 1 < max_wait_attempts {
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            return Err("SFBR ring has no published frame yet".to_string());
        };

        let slot_bytes_usize = slot_bytes as usize;
        let slot_need = (stride as usize)
            .checked_mul(h as usize)
            .ok_or_else(|| "SFBR slot geometry overflow".to_string())?;
        if slot_need > slot_bytes_usize {
            return Err("SFBR slot geometry exceeds slot_bytes".to_string());
        }
        let base = idx
            .checked_mul(slot_bytes_usize)
            .and_then(|v| SFBR_HEADER_SIZE.checked_add(v))
            .ok_or_else(|| "SFBR slot offset overflow".to_string())?;
        let slot_end = base
            .checked_add(slot_need)
            .ok_or_else(|| "SFBR slot range overflow".to_string())?;
        if slot_end > cur_size {
            return Err("SFBR slot exceeds file size".to_string());
        }
        let tight_stride = (w as usize)
            .checked_mul(4)
            .ok_or_else(|| "SFBR row stride overflow".to_string())?;
        let buf_len = tight_stride
            .checked_mul(h as usize)
            .ok_or_else(|| "SFBR frame size overflow".to_string())?;

        let bgra = if (stride as usize) == tight_stride {
            let mut buf = vec![0u8; buf_len];
            file.read_exact_at(&mut buf, base as u64)
                .map_err(|e| format!("read SFBR slot: {e}"))?;
            buf
        } else {
            let mut buf = vec![0u8; buf_len];
            for y in 0..(h as usize) {
                let s_off = (base + y * (stride as usize)) as u64;
                let d_off = y * tight_stride;
                file.read_exact_at(&mut buf[d_off..d_off + tight_stride], s_off)
                    .map_err(|e| format!("read SFBR row: {e}"))?;
            }
            buf
        };

        // Re-read slot sequence after pixel copy to guarantee an untorn frame.
        let mut post_sseq_buf = [0u8; 8];
        file.read_exact_at(&mut post_sseq_buf, slot_off as u64)
            .map_err(|e| format!("re-read SFBR slot seq: {e}"))?;
        let post_sseq = u64::from_le_bytes(post_sseq_buf);
        if post_sseq != sseq {
            last_torn = true;
            if attempt + 1 < max_wait_attempts {
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            return Err("SFBR ring frame torn during read".to_string());
        }

        frame_result = Some((seq.max(sseq), w, h, bgra));
        break;
    }

    let (final_seq, w, h, bgra) = frame_result.ok_or_else(|| {
        if last_torn {
            "SFBR ring frame torn during read".to_string()
        } else {
            "SFBR ring has no published frame yet".to_string()
        }
    })?;

    let (cx, cy, cw, ch) = if let Some(spec) = crop_spec.filter(|s| !s.is_empty()) {
        let parts: Vec<u32> = spec
            .split(',')
            .map(|p| p.trim().parse::<u32>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| format!("invalid crop spec '{spec}'"))?;
        if parts.len() != 4 {
            return Err(format!("invalid crop spec '{spec}'"));
        }
        let x = parts[0].min(w - 1);
        let y = parts[1].min(h - 1);
        let cw = parts[2].clamp(1, w - x);
        let ch = parts[3].clamp(1, h - y);
        (x, y, cw, ch)
    } else if trim_chrome {
        let is_portrait = h > w;
        let is_tablet_portrait = is_portrait && ((h as f64) / (w as f64) < 1.8);
        let (top_pct, bot_pct) = if is_tablet_portrait {
            (2.4, 2.2)
        } else if is_portrait {
            (6.3, 3.5)
        } else {
            (2.5, 2.5)
        };
        let mut top_px = ((h as f64) * (top_pct / 100.0)).round().max(0.0) as u32;
        let mut bot_px = ((h as f64) * (bot_pct / 100.0)).round().max(0.0) as u32;
        if top_px.saturating_add(bot_px) >= h {
            top_px = top_px.min(h.saturating_sub(1));
            bot_px = bot_px.min(h.saturating_sub(1).saturating_sub(top_px));
        }
        (0, top_px, w, h - top_px - bot_px)
    } else {
        (0, 0, w, h)
    };

    let cropped = crop_bgra(&bgra, w, h, cx, cy, cw, ch);
    let (final_w, final_h, rotated) = rotate_bgra(cropped, cw, ch, rotate_deg);
    let png_bytes = encode_bgra_png_zlib(final_w, final_h, &rotated)?;

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let tmp_path = format!("{}.tmp.{}", out_path.display(), std::process::id());
    fs::write(&tmp_path, &png_bytes).map_err(|e| format!("write {tmp_path}: {e}"))?;
    let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o644));
    fs::rename(&tmp_path, out_path)
        .map_err(|e| format!("rename to {}: {e}", out_path.display()))?;

    Ok(ScreenshotResult {
        width: final_w,
        height: final_h,
        seq: final_seq,
    })
}
