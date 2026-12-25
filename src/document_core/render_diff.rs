//! Clean-room pixel-level visual diff engine for PNG renders.
//!
//! Compares two PNG images at the RGBA pixel level, computing exact mismatch statistics,
//! Mean Absolute Error (MAE), Root Mean Squared Error (RMSE), Peak Signal-to-Noise Ratio (PSNR),
//! block-wise 8x8 luminance SSIM approximation, and an optional red-highlighted diff PNG.

use crate::error::{Hwp2xError, Result};
use serde::{Deserialize, Serialize};
use std::io::Cursor;

/// Summary report returned by [`compare_png_bytes`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderDiffReport {
    pub width_a: u32,
    pub height_a: u32,
    pub width_b: u32,
    pub height_b: u32,
    pub total_pixels: u64,
    pub mismatched_pixels: u64,
    pub mismatch_percent: f64,
    /// Mean Absolute Error across RGBA channels in `[0.0, 255.0]`.
    pub mae: f64,
    /// Root Mean Squared Error across RGBA channels in `[0.0, 255.0]`.
    pub rmse: f64,
    /// Peak Signal-to-Noise Ratio in dB (returns `999.0` for exact zero-MSE match so JSON stays finite).
    pub psnr_db: f64,
    /// Block-wise 8x8 luminance Structural Similarity Index (SSIM) in `[-1.0, 1.0]`.
    pub ssim_approx: f64,
}

struct DecodedRgba {
    width: u32,
    height: u32,
    /// Tightly packed 8-bit RGBA (`width * height * 4` bytes).
    pixels: Vec<u8>,
}

fn decode_png_rgba(bytes: &[u8], label: &str) -> Result<DecodedRgba> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Failed to decode PNG ({label}): {e}")))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).map_err(|e| {
        Hwp2xError::InvalidFormat(format!("Failed to read PNG frame ({label}): {e}"))
    })?;
    let raw = &buf[..info.buffer_size()];
    let pixel_count = (info.width as usize)
        .checked_mul(info.height as usize)
        .ok_or_else(|| Hwp2xError::InvalidFormat(format!("PNG dimensions overflow ({label})")))?;

    let mut rgba = Vec::with_capacity(pixel_count * 4);
    match info.color_type {
        png::ColorType::Rgba => {
            if raw.len() < pixel_count * 4 {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Truncated RGBA PNG buffer ({label})"
                )));
            }
            rgba.extend_from_slice(&raw[..pixel_count * 4]);
        }
        png::ColorType::Rgb => {
            if raw.len() < pixel_count * 3 {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Truncated RGB PNG buffer ({label})"
                )));
            }
            for px in raw[..pixel_count * 3].as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            if raw.len() < pixel_count * 2 {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Truncated GrayscaleAlpha PNG buffer ({label})"
                )));
            }
            for px in raw[..pixel_count * 2].as_chunks::<2>().0 {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            if raw.len() < pixel_count {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Truncated Grayscale PNG buffer ({label})"
                )));
            }
            for &g in &raw[..pixel_count] {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Unexpected unexpanded Indexed PNG ({label})"
            )));
        }
    }

    Ok(DecodedRgba {
        width: info.width,
        height: info.height,
        pixels: rgba,
    })
}

fn encode_png_rgba(width: u32, height: u32, rgba: &[u8], out: &mut Vec<u8>) -> Result<()> {
    out.clear();
    let mut encoder = png::Encoder::new(out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| Hwp2xError::Io(std::io::Error::other(format!("PNG header error: {e}"))))?;
    writer
        .write_image_data(rgba)
        .map_err(|e| Hwp2xError::Io(std::io::Error::other(format!("PNG encode error: {e}"))))?;
    Ok(())
}

/// Computes ITU-R BT.601 luminance composited onto a white document background (`0.0..=255.0`).
#[inline]
fn rgba_luminance(px: [u8; 4]) -> f64 {
    let a = f64::from(px[3]) / 255.0;
    let r = f64::from(px[0]) * a + 255.0 * (1.0 - a);
    let g = f64::from(px[1]) * a + 255.0 * (1.0 - a);
    let b = f64::from(px[2]) * a + 255.0 * (1.0 - a);
    0.299 * r + 0.587 * g + 0.114 * b
}

/// Compares two PNG images byte-for-byte at the decoded RGBA pixel level.
///
/// If `diff_png_out` is `Some(buf)`, writes an RGBA diff PNG highlighting mismatched pixels in
/// bright red over a dimmed grayscale background of image `a`.
pub fn compare_png_bytes(
    a: &[u8],
    b: &[u8],
    diff_png_out: Option<&mut Vec<u8>>,
) -> Result<RenderDiffReport> {
    let img_a = decode_png_rgba(a, "image_a")?;
    let img_b = decode_png_rgba(b, "image_b")?;

    let w = img_a.width.max(img_b.width);
    let h = img_a.height.max(img_b.height);
    let total_pixels = (w as u64) * (h as u64);

    if total_pixels == 0 {
        if let Some(out) = diff_png_out {
            out.clear();
        }
        return Ok(RenderDiffReport {
            width_a: img_a.width,
            height_a: img_a.height,
            width_b: img_b.width,
            height_b: img_b.height,
            total_pixels: 0,
            mismatched_pixels: 0,
            mismatch_percent: 0.0,
            mae: 0.0,
            rmse: 0.0,
            psnr_db: 999.0,
            ssim_approx: 1.0,
        });
    }

    let mut mismatched_pixels = 0u64;
    let mut sum_abs_err = 0.0_f64;
    let mut sum_sq_err = 0.0_f64;

    let canvas_len = (w as usize) * (h as usize);
    let mut lum_a = Vec::with_capacity(canvas_len);
    let mut lum_b = Vec::with_capacity(canvas_len);
    let mut diff_rgba = if diff_png_out.is_some() {
        Vec::with_capacity(canvas_len * 4)
    } else {
        Vec::new()
    };

    for y in 0..h {
        let in_a_y = y < img_a.height;
        let in_b_y = y < img_b.height;
        let row_a_off = (y as usize) * (img_a.width as usize) * 4;
        let row_b_off = (y as usize) * (img_b.width as usize) * 4;

        for x in 0..w {
            let in_a = in_a_y && x < img_a.width;
            let in_b = in_b_y && x < img_b.width;

            let pa = if in_a {
                let off = row_a_off + (x as usize) * 4;
                [
                    img_a.pixels[off],
                    img_a.pixels[off + 1],
                    img_a.pixels[off + 2],
                    img_a.pixels[off + 3],
                ]
            } else {
                [0, 0, 0, 0]
            };

            let pb = if in_b {
                let off = row_b_off + (x as usize) * 4;
                [
                    img_b.pixels[off],
                    img_b.pixels[off + 1],
                    img_b.pixels[off + 2],
                    img_b.pixels[off + 3],
                ]
            } else {
                [0, 0, 0, 0]
            };

            let la = if in_a { rgba_luminance(pa) } else { 0.0 };
            let lb = if in_b { rgba_luminance(pb) } else { 0.0 };
            lum_a.push(la);
            lum_b.push(lb);

            let dr = (i16::from(pa[0]) - i16::from(pb[0])).unsigned_abs();
            let dg = (i16::from(pa[1]) - i16::from(pb[1])).unsigned_abs();
            let db = (i16::from(pa[2]) - i16::from(pb[2])).unsigned_abs();
            let da = (i16::from(pa[3]) - i16::from(pb[3])).unsigned_abs();

            let is_diff = !in_a || !in_b || (dr | dg | db | da) != 0;
            if is_diff {
                mismatched_pixels += 1;
                sum_abs_err += f64::from(dr + dg + db + da);
                sum_sq_err += f64::from(
                    u32::from(dr) * u32::from(dr)
                        + u32::from(dg) * u32::from(dg)
                        + u32::from(db) * u32::from(db)
                        + u32::from(da) * u32::from(da),
                );
            }

            if diff_png_out.is_some() {
                if is_diff {
                    let max_ch = dr.max(dg).max(db).max(da);
                    let intensity = (f64::from(max_ch) / 255.0).clamp(0.25, 1.0);
                    let gb = (48.0 * (1.0 - intensity)).round().clamp(0.0, 48.0) as u8;
                    diff_rgba.extend_from_slice(&[255, gb, gb, 255]);
                } else {
                    let g = (la * 0.35 + 165.0).round().clamp(0.0, 255.0) as u8;
                    diff_rgba.extend_from_slice(&[g, g, g, 255]);
                }
            }
        }
    }

    let total_channels = (total_pixels as f64) * 4.0;
    let mae = sum_abs_err / total_channels;
    let mse = sum_sq_err / total_channels;
    let rmse = mse.sqrt();
    let psnr_db = if mse == 0.0 {
        999.0
    } else {
        20.0 * (255.0_f64 / rmse).log10()
    };
    let mismatch_percent = (mismatched_pixels as f64 / total_pixels as f64) * 100.0;
    let ssim_approx = compute_block_ssim_8x8(&lum_a, &lum_b, w as usize, h as usize);

    if let Some(out_buf) = diff_png_out {
        encode_png_rgba(w, h, &diff_rgba, out_buf)?;
    }

    Ok(RenderDiffReport {
        width_a: img_a.width,
        height_a: img_a.height,
        width_b: img_b.width,
        height_b: img_b.height,
        total_pixels,
        mismatched_pixels,
        mismatch_percent,
        mae,
        rmse,
        psnr_db,
        ssim_approx,
    })
}

/// Computes block-wise 8x8 luminance SSIM (Wang et al., 2004) over `(width, height)`.
fn compute_block_ssim_8x8(lum_a: &[f64], lum_b: &[f64], width: usize, height: usize) -> f64 {
    const BLOCK: usize = 8;
    // Standard 8-bit dynamic range L = 255 stabilization constants:
    // C1 = (0.01 * 255)^2, C2 = (0.03 * 255)^2
    const C1: f64 = 6.5025;
    const C2: f64 = 58.5225;

    let mut ssim_sum = 0.0_f64;
    let mut block_count = 0usize;

    let mut by = 0usize;
    while by < height {
        let y_end = (by + BLOCK).min(height);
        let mut bx = 0usize;
        while bx < width {
            let x_end = (bx + BLOCK).min(width);
            let mut sum_a = 0.0_f64;
            let mut sum_b = 0.0_f64;
            let mut n = 0usize;

            for y in by..y_end {
                let row = y * width;
                for x in bx..x_end {
                    sum_a += lum_a[row + x];
                    sum_b += lum_b[row + x];
                    n += 1;
                }
            }

            if n > 0 {
                let nf = n as f64;
                let mu_a = sum_a / nf;
                let mu_b = sum_b / nf;

                let mut var_a = 0.0_f64;
                let mut var_b = 0.0_f64;
                let mut cov_ab = 0.0_f64;

                for y in by..y_end {
                    let row = y * width;
                    for x in bx..x_end {
                        let da = lum_a[row + x] - mu_a;
                        let db = lum_b[row + x] - mu_b;
                        var_a += da * da;
                        var_b += db * db;
                        cov_ab += da * db;
                    }
                }
                var_a /= nf;
                var_b /= nf;
                cov_ab /= nf;

                let num = (2.0 * mu_a * mu_b + C1) * (2.0 * cov_ab + C2);
                let den = (mu_a * mu_a + mu_b * mu_b + C1) * (var_a + var_b + C2);
                let ssim_block = if den > 0.0 { num / den } else { 1.0 };
                ssim_sum += ssim_block;
                block_count += 1;
            }
            bx += BLOCK;
        }
        by += BLOCK;
    }

    if block_count == 0 {
        1.0
    } else {
        (ssim_sum / block_count as f64).clamp(-1.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            pixels.extend_from_slice(&rgba);
        }
        let mut out = Vec::new();
        encode_png_rgba(width, height, &pixels, &mut out).unwrap();
        out
    }

    fn make_png_from_pixels(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_png_rgba(width, height, pixels, &mut out).unwrap();
        out
    }

    #[test]
    fn identical_pngs_report_zero_mismatch_and_unit_ssim() {
        let img = make_solid_png(32, 32, [240, 245, 250, 255]);
        let mut diff_buf = Vec::new();
        let report = compare_png_bytes(&img, &img, Some(&mut diff_buf)).unwrap();

        assert_eq!(report.width_a, 32);
        assert_eq!(report.height_a, 32);
        assert_eq!(report.width_b, 32);
        assert_eq!(report.height_b, 32);
        assert_eq!(report.total_pixels, 1024);
        assert_eq!(report.mismatched_pixels, 0);
        assert_eq!(report.mismatch_percent, 0.0);
        assert_eq!(report.mae, 0.0);
        assert_eq!(report.rmse, 0.0);
        assert_eq!(report.psnr_db, 999.0);
        assert!((report.ssim_approx - 1.0).abs() < 1e-12);

        // Diff PNG must be a valid decodable PNG of the same dimensions
        let decoded_diff = decode_png_rgba(&diff_buf, "diff").unwrap();
        assert_eq!(decoded_diff.width, 32);
        assert_eq!(decoded_diff.height, 32);
    }

    #[test]
    fn modified_png_reports_exact_mismatch_and_red_highlight_diff() {
        let width = 16u32;
        let height = 16u32;
        let base_pixels = vec![255u8; (width * height * 4) as usize];
        let mut mod_pixels = base_pixels.clone();

        // Paint a 4x4 dark square in the top-left (16 out of 256 pixels = 6.25%)
        for y in 0..4 {
            for x in 0..4 {
                let off = ((y * width + x) * 4) as usize;
                mod_pixels[off] = 0;
                mod_pixels[off + 1] = 0;
                mod_pixels[off + 2] = 0;
                mod_pixels[off + 3] = 255;
            }
        }

        let png_a = make_png_from_pixels(width, height, &base_pixels);
        let png_b = make_png_from_pixels(width, height, &mod_pixels);
        let mut diff_png = Vec::new();
        let report = compare_png_bytes(&png_a, &png_b, Some(&mut diff_png)).unwrap();

        assert_eq!(report.total_pixels, 256);
        assert_eq!(report.mismatched_pixels, 16);
        assert!((report.mismatch_percent - 6.25).abs() < 1e-9);
        assert!(report.mae > 0.0 && report.mae <= 255.0);
        assert!(report.rmse > 0.0 && report.rmse <= 255.0);
        assert!(report.psnr_db > 0.0 && report.psnr_db < 999.0);
        assert!(report.ssim_approx < 1.0 && report.ssim_approx >= -1.0);

        // Verify red highlight at pixel (0, 0) and dimmed grayscale at matching pixel (15, 15)
        let decoded_diff = decode_png_rgba(&diff_png, "diff").unwrap();
        assert_eq!(decoded_diff.pixels[0], 255); // R
        assert_eq!(decoded_diff.pixels[1], 0); // G (full intensity diff => pure red)
        assert_eq!(decoded_diff.pixels[2], 0); // B
        let match_off = ((15 * width + 15) * 4) as usize;
        assert_eq!(
            decoded_diff.pixels[match_off],
            decoded_diff.pixels[match_off + 1]
        );
        assert_eq!(
            decoded_diff.pixels[match_off + 1],
            decoded_diff.pixels[match_off + 2]
        );
    }

    #[test]
    fn different_dimensions_count_out_of_bounds_pixels_as_mismatched() {
        let small = make_solid_png(8, 8, [255, 255, 255, 255]);
        let large = make_solid_png(16, 8, [255, 255, 255, 255]);
        let report = compare_png_bytes(&small, &large, None).unwrap();

        assert_eq!(report.width_a, 8);
        assert_eq!(report.width_b, 16);
        assert_eq!(report.total_pixels, 128);
        assert_eq!(report.mismatched_pixels, 64);
        assert!((report.mismatch_percent - 50.0).abs() < 1e-9);
        assert!(report.ssim_approx < 1.0);
    }
}
