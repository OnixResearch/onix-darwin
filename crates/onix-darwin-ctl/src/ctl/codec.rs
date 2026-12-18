// SPDX-License-Identifier: Apache-2.0

//! Pure-Rust PNG encoder, PPM P6 encoder/parser, and screenshot writer for `onix-darwin-ctl`.

use std::fs;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::vault::sha256_bytes_hex;

pub const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

pub fn bgra_to_png(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err(format!("Invalid image dimensions: {width}x{height}"));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| format!("Image dimensions overflow: {width}x{height}"))?;
    if bgra.len() < expected {
        return Err(format!(
            "Truncated BGRA buffer: got {}, expected {expected}",
            bgra.len()
        ));
    }
    onix_darwin_core::image::encode_bgra_as_png(&bgra[..expected], width, height)
        .ok_or_else(|| format!("Failed encoding PNG for {width}x{height}"))
}

pub fn bgra_to_ppm_p6(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err(format!("Invalid image dimensions: {width}x{height}"));
    }
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| format!("Image dimensions overflow: {width}x{height}"))?;
    let expected = pixels
        .checked_mul(4)
        .ok_or_else(|| format!("Image dimensions overflow: {width}x{height}"))?;
    if bgra.len() < expected {
        return Err(format!(
            "Truncated BGRA buffer: got {}, expected {expected}",
            bgra.len()
        ));
    }
    let header = format!("P6\n{width} {height}\n255\n");
    let mut out = Vec::with_capacity(header.len() + pixels * 3);
    out.extend_from_slice(header.as_bytes());
    for px in bgra[..expected].as_chunks::<4>().0 {
        out.push(px[2]); // R
        out.push(px[1]); // G
        out.push(px[0]); // B
    }
    Ok(out)
}

pub fn parse_ppm_p6_to_bgra(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let n = data.len();
    let mut pos = 0usize;
    let mut tokens: Vec<&[u8]> = Vec::with_capacity(4);

    while tokens.len() < 4 {
        while pos < n {
            let b = data[pos];
            if matches!(b, 0x20 | 0x09 | 0x0A | 0x0D) {
                pos += 1;
            } else if b == 0x23 {
                // '#' comment until newline
                match data[pos..].iter().position(|&c| c == b'\n') {
                    Some(rel) => pos += rel + 1,
                    None => pos = n,
                }
            } else {
                break;
            }
        }
        if pos >= n {
            return Err("Truncated PPM header".to_string());
        }
        let start = pos;
        while pos < n && !matches!(data[pos], 0x20 | 0x09 | 0x0A | 0x0D | 0x23) {
            pos += 1;
        }
        tokens.push(&data[start..pos]);
    }

    if tokens[0] != b"P6" {
        return Err(format!(
            "Unsupported PPM magic: {:?} (expected b\"P6\")",
            String::from_utf8_lossy(tokens[0])
        ));
    }

    let parse_tok = |tok: &[u8]| -> Result<u32, String> {
        std::str::from_utf8(tok)
            .map_err(|e| format!("Invalid UTF-8 in PPM header: {e}"))?
            .parse::<u32>()
            .map_err(|e| format!("Invalid integer in PPM header: {e}"))
    };

    let width = parse_tok(tokens[1])?;
    let height = parse_tok(tokens[2])?;
    let maxval = parse_tok(tokens[3])?;
    if width == 0 || height == 0 {
        return Err(format!("Invalid PPM dimensions: {width}x{height}"));
    }
    if maxval != 255 {
        return Err(format!("Unsupported PPM maxval: {maxval} (expected 255)"));
    }

    if pos >= n || !matches!(data[pos], 0x20 | 0x09 | 0x0A | 0x0D) {
        return Err("Missing whitespace delimiter after PPM maxval".to_string());
    }
    pos += 1;

    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| format!("PPM dimensions overflow: {width}x{height}"))?;
    let rgb_len = pixel_count
        .checked_mul(3)
        .ok_or_else(|| format!("PPM dimensions overflow: {width}x{height}"))?;
    if n.saturating_sub(pos) < rgb_len {
        return Err(format!(
            "Truncated PPM pixel data: got {}, expected {rgb_len}",
            n.saturating_sub(pos)
        ));
    }

    let rgb = &data[pos..pos + rgb_len];
    let mut bgra = Vec::with_capacity(pixel_count * 4);
    for px in rgb.as_chunks::<3>().0 {
        bgra.push(px[2]); // B
        bgra.push(px[1]); // G
        bgra.push(px[0]); // R
        bgra.push(0xFF); // A
    }
    Ok((width, height, bgra))
}

#[must_use]
pub fn infer_image_format(out_path: Option<&str>, fmt: Option<&str>) -> String {
    if let Some(f) = fmt.filter(|s| !s.trim().is_empty()) {
        let norm = f.trim().to_ascii_lowercase();
        return match norm.as_str() {
            "jpg" => "jpeg".to_string(),
            "raw" => "bgra".to_string(),
            _ => norm,
        };
    }
    if let Some(p) = out_path
        && let Some(ext) = Path::new(p).extension().and_then(|e| e.to_str())
    {
        return match ext.to_ascii_lowercase().as_str() {
            "bgra" | "raw" => "bgra".to_string(),
            "ppm" => "ppm".to_string(),
            "jpg" | "jpeg" => "jpeg".to_string(),
            _ => "png".to_string(),
        };
    }
    "png".to_string()
}

pub fn encode_bgra(width: u32, height: u32, bgra: &[u8], fmt: &str) -> Result<Vec<u8>, String> {
    match fmt {
        "png" => bgra_to_png(width, height, bgra),
        "bgra" => Ok(bgra.to_vec()),
        "ppm" => bgra_to_ppm_p6(width, height, bgra),
        other => Err(format!(
            "Unsupported output image format from BGRA: '{other}' (expected png, bgra, or ppm)"
        )),
    }
}

pub fn write_image_bytes(
    out_path: &str,
    width: u32,
    height: u32,
    payload: &[u8],
    fmt: &str,
) -> Result<Map<String, Value>, String> {
    let p = Path::new(out_path);
    if let Some(parent) = p.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating parent directory for {out_path}: {e}"))?;
    }
    fs::write(p, payload).map_err(|e| format!("Failed writing image to {out_path}: {e}"))?;
    let digest = sha256_bytes_hex(payload);

    let mut map = Map::new();
    map.insert("path".to_string(), json!(out_path));
    map.insert("format".to_string(), json!(fmt));
    map.insert("width".to_string(), json!(width));
    map.insert("height".to_string(), json!(height));
    map.insert("bytes".to_string(), json!(payload.len()));
    map.insert("sha256".to_string(), json!(digest));
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ppm_roundtrip_and_png_encode() {
        let bgra = vec![0x11, 0x22, 0x33, 0xFF, 0x44, 0x55, 0x66, 0xFF];
        let ppm = bgra_to_ppm_p6(2, 1, &bgra).expect("ppm");
        let (w, h, back) = parse_ppm_p6_to_bgra(&ppm).expect("parse ppm");
        assert_eq!((w, h), (2, 1));
        assert_eq!(back, bgra);

        let png = bgra_to_png(2, 1, &bgra).expect("png");
        assert_eq!(&png[0..8], PNG_SIGNATURE);
        assert_eq!(&png[12..16], b"IHDR");
        let pw = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
        let ph = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
        assert_eq!((pw, ph), (2, 1));
    }

    #[test]
    fn infer_formats() {
        assert_eq!(infer_image_format(Some("a.png"), None), "png");
        assert_eq!(infer_image_format(Some("a.bgra"), None), "bgra");
        assert_eq!(infer_image_format(Some("a.ppm"), None), "ppm");
        assert_eq!(infer_image_format(Some("a.jpg"), None), "jpeg");
        assert_eq!(infer_image_format(Some("a.png"), Some("raw")), "bgra");
    }
}
