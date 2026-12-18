// SPDX-License-Identifier: Apache-2.0

//! PNG header inspection and direct SFBR v3 framebuffer ring -> PNG capture
//! using `onix_darwin_core::sfbr` and `onix_darwin_core::image::encode_bgra_as_png`.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use onix_darwin_core::image::encode_bgra_as_png;
use onix_darwin_core::sfbr::{SfbrCropOpts, SfbrReader};

/// Parse `(width, height)` from a PNG file's `IHDR` chunk.
pub fn parse_png_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut f = File::open(path).ok()?;
    let mut hdr = [0u8; 24];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[0..8] == b"\x89PNG\r\n\x1a\n" && &hdr[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);
        let h = u32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
        return Some((w, h));
    }
    None
}

/// Capture the latest frame from an SFBR v3 ring and write a PNG via
/// `onix_darwin_core::image::encode_bgra_as_png`.
pub fn capture_sfbr_ring_as_png(
    ring_path: &Path,
    output_path: &Path,
    trim_chrome: bool,
) -> Result<(u32, u32, usize), String> {
    let mut reader = SfbrReader::new(ring_path);
    let opts = SfbrCropOpts {
        trim_chrome,
        ..Default::default()
    };
    let mut bgra = Vec::new();
    let Some((_seq, geom)) = reader.read_latest(&opts, 0, true, &mut bgra) else {
        return Err(format!(
            "No readable SFBR frame available in {}",
            ring_path.display()
        ));
    };
    let Some(png_bytes) = encode_bgra_as_png(&bgra, geom.out_w, geom.out_h) else {
        return Err(format!(
            "Failed to encode {}x{} BGRA frame as PNG",
            geom.out_w, geom.out_h
        ));
    };
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating output directory {}: {e}", parent.display()))?;
    }
    fs::write(output_path, &png_bytes)
        .map_err(|e| format!("Failed writing PNG to {}: {e}", output_path.display()))?;
    Ok((geom.out_w, geom.out_h, png_bytes.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn encode_and_parse_png_dimensions_roundtrip() {
        let w = 4u32;
        let h = 3u32;
        let bgra = vec![0xFFu8; (w * h * 4) as usize];
        let png = encode_bgra_as_png(&bgra, w, h).expect("valid png");

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("onix-ios-mcp-test-{nanos}.png"));
        fs::write(&path, &png).expect("write png");

        let dims = parse_png_dimensions(&path);
        let _ = fs::remove_file(&path);
        assert_eq!(dims, Some((w, h)));
    }
}
