// SPDX-License-Identifier: Apache-2.0

//! Pure-Rust JPEG to tightly-packed BGRA8888 decoder backed by `zune-jpeg`.
//!
//! All decode failures are formatted with the `"libjpeg error: ..."` prefix to
//! preserve strict wire/CLI diagnostics compatibility with existing test suites.

use onix_darwin_core::MAX_DIMENSION;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

pub const MAX_JPEG_PAYLOAD: usize = 64 * 1024 * 1024;

/// Decodes a JPEG byte slice into tightly-packed BGRA8888 (`[B, G, R, A]`).
///
/// Supports YCbCr, RGB, Grayscale (Luma), and CMYK/YCCK JPEGs.
/// Reuses `bgra_buf` capacity across frames and returns `(width, height)`.
pub fn decode_jpeg_to_bgra(
    jpeg_data: &[u8],
    bgra_buf: &mut Vec<u8>,
) -> Result<(u32, u32), String> {
    if jpeg_data.len() < 2 || jpeg_data[0] != 0xFF || jpeg_data[1] != 0xD8 {
        return Err("libjpeg error: invalid JPEG header (missing SOI marker)".to_string());
    }

    let opts = DecoderOptions::new_fast()
        .set_max_width(MAX_DIMENSION as usize)
        .set_max_height(MAX_DIMENSION as usize)
        .jpeg_set_out_colorspace(ColorSpace::BGRA);

    let mut decoder = JpegDecoder::new_with_options(jpeg_data, opts);
    decoder
        .decode_headers()
        .map_err(|e| format!("libjpeg error: {e}"))?;

    let (w_usize, h_usize) = decoder
        .dimensions()
        .ok_or_else(|| "libjpeg error: missing JPEG dimensions".to_string())?;
    let width = u32::try_from(w_usize).unwrap_or(0);
    let height = u32::try_from(h_usize).unwrap_or(0);
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(format!("libjpeg error: invalid dimensions {width}x{height}"));
    }

    let input_cs = decoder.get_input_colorspace();
    let (decoded, actual_cs) = if matches!(input_cs, Some(ColorSpace::CMYK | ColorSpace::YCCK)) {
        // CMYK/YCCK inputs decode cleanly when requesting CMYK/RGB output, then convert to BGRA.
        let cmyk_opts = DecoderOptions::new_fast()
            .set_max_width(MAX_DIMENSION as usize)
            .set_max_height(MAX_DIMENSION as usize)
            .jpeg_set_out_colorspace(ColorSpace::CMYK);
        let mut cmyk_dec = JpegDecoder::new_with_options(jpeg_data, cmyk_opts);
        let raw = cmyk_dec
            .decode()
            .map_err(|e| format!("libjpeg error: {e}"))?;
        let cs = cmyk_dec.get_output_colorspace().unwrap_or(ColorSpace::CMYK);
        (raw, cs)
    } else {
        match decoder.decode() {
            Ok(raw) => {
                let cs = decoder.get_output_colorspace().unwrap_or(ColorSpace::BGRA);
                (raw, cs)
            }
            Err(first_err) => {
                // Fallback to default output colorspace (e.g. RGB/Luma) before failing.
                let fb_opts = DecoderOptions::new_fast()
                    .set_max_width(MAX_DIMENSION as usize)
                    .set_max_height(MAX_DIMENSION as usize);
                let mut fb_dec = JpegDecoder::new_with_options(jpeg_data, fb_opts);
                let raw = fb_dec
                    .decode()
                    .map_err(|_| format!("libjpeg error: {first_err}"))?;
                let cs = fb_dec.get_output_colorspace().unwrap_or(ColorSpace::RGB);
                (raw, cs)
            }
        }
    };

    convert_to_bgra(&decoded, actual_cs, width, height, bgra_buf)?;
    Ok((width, height))
}

fn convert_to_bgra(
    src: &[u8],
    cs: ColorSpace,
    width: u32,
    height: u32,
    bgra_buf: &mut Vec<u8>,
) -> Result<(), String> {
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "libjpeg error: image pixel count overflow".to_string())?;
    let needed = pixels
        .checked_mul(4)
        .ok_or_else(|| "libjpeg error: BGRA buffer size overflow".to_string())?;

    match cs {
        ColorSpace::BGRA => {
            if src.len() != needed {
                return Err(format!(
                    "libjpeg error: decoded BGRA size {} != expected {needed}",
                    src.len()
                ));
            }
            bgra_buf.clear();
            bgra_buf.extend_from_slice(src);
        }
        ColorSpace::RGBA => {
            if src.len() != needed {
                return Err(format!(
                    "libjpeg error: decoded RGBA size {} != expected {needed}",
                    src.len()
                ));
            }
            bgra_buf.resize(needed, 0);
            for (dst_px, src_px) in bgra_buf
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0.iter())
            {
                dst_px[0] = src_px[2];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[0];
                dst_px[3] = src_px[3];
            }
        }
        ColorSpace::RGB => {
            let exp = pixels
                .checked_mul(3)
                .ok_or_else(|| "libjpeg error: RGB size overflow".to_string())?;
            if src.len() != exp {
                return Err(format!(
                    "libjpeg error: decoded RGB size {} != expected {exp}",
                    src.len()
                ));
            }
            bgra_buf.resize(needed, 0);
            for (dst_px, src_px) in bgra_buf
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<3>().0.iter())
            {
                dst_px[0] = src_px[2];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[0];
                dst_px[3] = 255;
            }
        }
        ColorSpace::BGR => {
            let exp = pixels
                .checked_mul(3)
                .ok_or_else(|| "libjpeg error: BGR size overflow".to_string())?;
            if src.len() != exp {
                return Err(format!(
                    "libjpeg error: decoded BGR size {} != expected {exp}",
                    src.len()
                ));
            }
            bgra_buf.resize(needed, 0);
            for (dst_px, src_px) in bgra_buf
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<3>().0.iter())
            {
                dst_px[0] = src_px[0];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[2];
                dst_px[3] = 255;
            }
        }
        ColorSpace::Luma => {
            if src.len() != pixels {
                return Err(format!(
                    "libjpeg error: decoded Luma size {} != expected {pixels}",
                    src.len()
                ));
            }
            bgra_buf.resize(needed, 0);
            for (dst_px, &y) in bgra_buf.as_chunks_mut::<4>().0.iter_mut().zip(src.iter()) {
                dst_px[0] = y;
                dst_px[1] = y;
                dst_px[2] = y;
                dst_px[3] = 255;
            }
        }
        ColorSpace::LumaA => {
            let exp = pixels
                .checked_mul(2)
                .ok_or_else(|| "libjpeg error: LumaA size overflow".to_string())?;
            if src.len() != exp {
                return Err(format!(
                    "libjpeg error: decoded LumaA size {} != expected {exp}",
                    src.len()
                ));
            }
            bgra_buf.resize(needed, 0);
            for (dst_px, src_px) in bgra_buf
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<2>().0.iter())
            {
                dst_px[0] = src_px[0];
                dst_px[1] = src_px[0];
                dst_px[2] = src_px[0];
                dst_px[3] = src_px[1];
            }
        }
        ColorSpace::CMYK => {
            if src.len() != needed {
                return Err(format!(
                    "libjpeg error: decoded CMYK size {} != expected {needed}",
                    src.len()
                ));
            }
            bgra_buf.resize(needed, 0);
            for (dst_px, src_px) in bgra_buf
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0.iter())
            {
                // Standard JPEG/Adobe CMYK conversion (channels inverted: 255 = 0% ink).
                let c = src_px[0] as u32;
                let m = src_px[1] as u32;
                let y = src_px[2] as u32;
                let k = src_px[3] as u32;
                let r = ((c * k + 127) / 255) as u8;
                let g = ((m * k + 127) / 255) as u8;
                let b = ((y * k + 127) / 255) as u8;
                dst_px[0] = b;
                dst_px[1] = g;
                dst_px[2] = r;
                dst_px[3] = 255;
            }
        }
        other => {
            return Err(format!("libjpeg error: unsupported colorspace {other:?}"));
        }
    }

    Ok(())
}
