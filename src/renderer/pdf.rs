use crate::model::BorderLineKind;
use crate::paint::{HatchStyle, PageLayerTree, PaintOp, PathCmd};
use crate::renderer::fast_fmt::{write_f2, write_f3, write_pdf_rgb};
use crate::renderer::font_metrics;
use crate::renderer::layout::RenderProfile;
use crate::units::ColorRef;
use base64::Engine;
use flate2::{Compression, write::ZlibEncoder};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;

const PX_TO_PT: f64 = 72.0 / 96.0;

struct DecodedPng {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
    alpha: Option<Vec<u8>>,
}

/// Decode embedded raster bytes (PNG fast-path, plus pure-Rust JPEG/BMP/GIF/TIFF/ICO fallback)
/// into 8-bit RGB plus optional 8-bit alpha mask (omitted if fully opaque).
fn decode_png_rgb_alpha(image_bytes: &[u8]) -> Option<DecodedPng> {
    if image_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        && let Some(decoded) = decode_png_fast_rgb_alpha(image_bytes)
    {
        return Some(decoded);
    }

    let decoded = crate::paint::raster_pro::decoders::decode_image_rgba(image_bytes).ok()?;
    let pixel_count = (decoded.width as usize).checked_mul(decoded.height as usize)?;
    if decoded.data.len() != pixel_count.checked_mul(4)? {
        return None;
    }
    let mut rgb = Vec::with_capacity(pixel_count * 3);
    let mut alpha = Vec::with_capacity(pixel_count);
    let mut has_transparency = false;
    for &[r, g, b, a] in decoded.data.as_chunks::<4>().0 {
        rgb.push(r);
        rgb.push(g);
        rgb.push(b);
        alpha.push(a);
        if a < 255 {
            has_transparency = true;
        }
    }
    Some(DecodedPng {
        width: decoded.width,
        height: decoded.height,
        rgb,
        alpha: if has_transparency { Some(alpha) } else { None },
    })
}

fn decode_png_fast_rgb_alpha(png_bytes: &[u8]) -> Option<DecodedPng> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let pixels = &buf[..info.buffer_size()];
    let pixel_count = (info.width as usize).checked_mul(info.height as usize)?;

    match info.color_type {
        png::ColorType::Rgb => Some(DecodedPng {
            width: info.width,
            height: info.height,
            rgb: pixels.to_vec(),
            alpha: None,
        }),
        png::ColorType::Rgba => {
            let mut rgb = Vec::with_capacity(pixel_count * 3);
            let mut alpha = Vec::with_capacity(pixel_count);
            let mut has_transparency = false;
            for &[r, g, b, a] in pixels.as_chunks::<4>().0 {
                rgb.push(r);
                rgb.push(g);
                rgb.push(b);
                alpha.push(a);
                if a < 255 {
                    has_transparency = true;
                }
            }
            Some(DecodedPng {
                width: info.width,
                height: info.height,
                rgb,
                alpha: if has_transparency { Some(alpha) } else { None },
            })
        }
        png::ColorType::Grayscale => {
            let mut rgb = Vec::with_capacity(pixel_count * 3);
            for &g in pixels {
                rgb.push(g);
                rgb.push(g);
                rgb.push(g);
            }
            Some(DecodedPng {
                width: info.width,
                height: info.height,
                rgb,
                alpha: None,
            })
        }
        png::ColorType::GrayscaleAlpha => {
            let mut rgb = Vec::with_capacity(pixel_count * 3);
            let mut alpha = Vec::with_capacity(pixel_count);
            let mut has_transparency = false;
            for &[g, a] in pixels.as_chunks::<2>().0 {
                rgb.push(g);
                rgb.push(g);
                rgb.push(g);
                alpha.push(a);
                if a < 255 {
                    has_transparency = true;
                }
            }
            Some(DecodedPng {
                width: info.width,
                height: info.height,
                rgb,
                alpha: if has_transparency { Some(alpha) } else { None },
            })
        }
        _ => None,
    }
}

fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(
        Vec::with_capacity(data.len() / 2 + 32),
        Compression::default(),
    );
    let _ = enc.write_all(data);
    enc.finish().unwrap_or_else(|_| data.to_vec())
}

fn build_stream_object(dict_header: &str, stream_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(dict_header.len() + stream_bytes.len() + 24);
    out.extend_from_slice(dict_header.as_bytes());
    out.extend_from_slice(b"\nstream\n");
    out.extend_from_slice(stream_bytes);
    out.extend_from_slice(b"\nendstream");
    out
}

fn alloc_obj(objects: &mut Vec<Vec<u8>>, body: Vec<u8>) -> usize {
    objects.push(body);
    objects.len()
}

/// Deterministic, byte-reproducible PDF 1.4 generator directly from `PageLayerTree` slices (`Print` profile).
pub fn render_pdf_bytes(trees: &[PageLayerTree]) -> Vec<u8> {
    render_pdf_bytes_with_profile(trees, false, RenderProfile::Print)
}

/// Deterministic, byte-reproducible PDF 1.4 generator with optional `--text-as-paths`
/// (renders Korean/Unicode/math glyphs as true PDF vector Bezier outlines, completely font-free!)
/// and full PNG embedded `/XObject /Subtype /Image` support (including `/SMask` for alpha).
pub fn render_pdf_bytes_with_options(trees: &[PageLayerTree], text_as_paths: bool) -> Vec<u8> {
    render_pdf_bytes_with_profile(trees, text_as_paths, RenderProfile::Print)
}

/// Deterministic PDF 1.4 generator under an explicit `RenderProfile` (`Print` suppresses unmodified
/// ClickHere instruction guides and missing-image placeholders).
pub fn render_pdf_bytes_with_profile(
    trees: &[PageLayerTree],
    text_as_paths: bool,
    profile: RenderProfile,
) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = Vec::with_capacity(3 + trees.len() * 2);
    let page_count = trees.len();

    // Object 1: Catalog
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    // Object 2: Pages (placeholder updated after page IDs are allocated)
    objects.push(Vec::new());
    // Object 3: Built-in Helvetica Type1 font
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());

    // Deterministic deduplication map: base64 PNG payload -> allocated Image XObject ID.
    // Allocation happens strictly in page/layer/op traversal order for 100% byte-reproducibility.
    let mut image_cache: HashMap<String, usize> = HashMap::new();
    let mut page_ids: Vec<usize> = Vec::with_capacity(page_count);

    for tree in trees {
        let w_pt = tree.width_px * PX_TO_PT;
        let h_pt = tree.height_px * PX_TO_PT;
        let mut page_xobjects: Vec<(String, usize)> = Vec::new();
        let mut page_xobj_names: HashMap<usize, String> = HashMap::new();

        let stream = build_page_content_stream(
            tree,
            h_pt,
            text_as_paths,
            profile,
            &mut objects,
            &mut image_cache,
            &mut page_xobjects,
            &mut page_xobj_names,
        );

        let stream_dict = format!("<< /Length {} >>", stream.len());
        let content_id = alloc_obj(
            &mut objects,
            build_stream_object(&stream_dict, stream.as_bytes()),
        );

        let mut resources = String::with_capacity(64 + page_xobjects.len() * 20);
        resources.push_str("<< /Font << /F1 3 0 R >>");
        if !page_xobjects.is_empty() {
            resources.push_str(" /XObject <<");
            for (name, obj_id) in &page_xobjects {
                let _ = write!(resources, " /{name} {obj_id} 0 R");
            }
            resources.push_str(" >>");
        }
        resources.push_str(" >>");

        let mut page_obj = String::with_capacity(128 + resources.len());
        page_obj.push_str("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ");
        write_f2(&mut page_obj, w_pt);
        page_obj.push(' ');
        write_f2(&mut page_obj, h_pt);
        page_obj.push_str("] /Resources ");
        page_obj.push_str(&resources);
        let _ = write!(page_obj, " /Contents {content_id} 0 R >>");
        let page_id = alloc_obj(&mut objects, page_obj.into_bytes());
        page_ids.push(page_id);
    }

    // Fill Object 2 (/Pages) now that all page object IDs are known
    let mut kids = String::with_capacity(page_ids.len() * 8);
    for (idx, pid) in page_ids.iter().enumerate() {
        if idx > 0 {
            kids.push(' ');
        }
        let _ = write!(kids, "{pid} 0 R");
    }
    objects[1] = format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} >>").into_bytes();

    let total_body_bytes: usize = objects.iter().map(Vec::len).sum();
    let mut pdf = Vec::with_capacity(total_body_bytes + 512 + objects.len() * 48);
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = Vec::with_capacity(objects.len() + 1);
    offsets.push(0);

    let mut hdr = String::with_capacity(32);
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        hdr.clear();
        let _ = writeln!(hdr, "{} 0 obj", idx + 1);
        pdf.extend_from_slice(hdr.as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }

    let xref_pos = pdf.len();
    hdr.clear();
    let _ = writeln!(hdr, "xref\n0 {}", offsets.len());
    pdf.extend_from_slice(hdr.as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        hdr.clear();
        let _ = writeln!(hdr, "{off:010} 00000 n ");
        pdf.extend_from_slice(hdr.as_bytes());
    }
    hdr.clear();
    let _ = writeln!(
        hdr,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF",
        offsets.len(),
        xref_pos
    );
    pdf.extend_from_slice(hdr.as_bytes());
    pdf
}

fn ensure_png_xobject(
    data_base64: &str,
    objects: &mut Vec<Vec<u8>>,
    image_cache: &mut HashMap<String, usize>,
) -> Option<usize> {
    if let Some(&existing) = image_cache.get(data_base64) {
        return Some(existing);
    }

    let raw = base64::engine::general_purpose::STANDARD
        .decode(data_base64)
        .ok()?;
    let decoded = decode_png_rgb_alpha(&raw)?;

    let smask_id = decoded.alpha.as_ref().map(|alpha_bytes| {
        let compressed_alpha = zlib_compress(alpha_bytes);
        let smask_dict = format!(
            "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>",
            decoded.width,
            decoded.height,
            compressed_alpha.len()
        );
        alloc_obj(objects, build_stream_object(&smask_dict, &compressed_alpha))
    });

    let compressed_rgb = zlib_compress(&decoded.rgb);
    let mut img_dict = String::with_capacity(192);
    let _ = write!(
        img_dict,
        "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8",
        decoded.width, decoded.height
    );
    if let Some(sid) = smask_id {
        let _ = write!(img_dict, " /SMask {sid} 0 R");
    }
    let _ = write!(
        img_dict,
        " /Filter /FlateDecode /Length {} >>",
        compressed_rgb.len()
    );

    let img_obj_id = alloc_obj(objects, build_stream_object(&img_dict, &compressed_rgb));
    image_cache.insert(data_base64.to_string(), img_obj_id);
    Some(img_obj_id)
}

/// Linearly sample an RGB color along sorted gradient stops at normalized position `t in [0, 1]`.
fn sample_gradient_stops(stops: &[(f64, ColorRef)], t: f64) -> ColorRef {
    if stops.is_empty() {
        return ColorRef::BLACK;
    }
    let t = t.clamp(0.0, 1.0);
    if t <= stops[0].0 || stops.len() == 1 {
        return stops[0].1;
    }
    for win in stops.windows(2) {
        let (t0, c0) = win[0];
        let (t1, c1) = win[1];
        if t <= t1 {
            let span = (t1 - t0).max(1e-6);
            let f = ((t - t0) / span).clamp(0.0, 1.0);
            let lerp = |a: u8, b: u8| -> u8 {
                (f64::from(a) + (f64::from(b) - f64::from(a)) * f)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            return ColorRef::rgb(lerp(c0.r, c1.r), lerp(c0.g, c1.g), lerp(c0.b, c1.b));
        }
    }
    stops.last().map(|s| s.1).unwrap_or(ColorRef::rgb(0, 0, 0))
}

#[allow(clippy::too_many_arguments)]
fn build_page_content_stream(
    tree: &PageLayerTree,
    page_h_pt: f64,
    text_as_paths: bool,
    profile: RenderProfile,
    objects: &mut Vec<Vec<u8>>,
    image_cache: &mut HashMap<String, usize>,
    page_xobjects: &mut Vec<(String, usize)>,
    page_xobj_names: &mut HashMap<usize, String>,
) -> String {
    let op_count: usize = tree.layers.iter().map(|l| l.ops.len()).sum();
    let bytes_per_op = if text_as_paths { 256 } else { 96 };
    let mut s = String::with_capacity(256 + op_count * bytes_per_op);

    for layer in &tree.layers {
        let mut pending_hint: Option<(u16, i16, bool)> = None;
        let mut clip_depth = 0usize;

        for op in &layer.ops {
            if let PaintOp::TextStyleHint {
                ratio_percent,
                spacing_percent,
                screen_only,
            } = op
            {
                pending_hint = Some((*ratio_percent, *spacing_percent, *screen_only));
                continue;
            }
            let (ratio_pct, spacing_pct, screen_only) =
                pending_hint.take().unwrap_or((100, 0, false));
            if screen_only && profile == RenderProfile::Print {
                continue;
            }

            match op {
                PaintOp::FillRect {
                    x,
                    y,
                    width,
                    height,
                    color,
                } => {
                    let rx = x * PX_TO_PT;
                    let rw = width * PX_TO_PT;
                    let rh = height * PX_TO_PT;
                    let ry = page_h_pt - (y * PX_TO_PT) - rh;
                    write_pdf_rgb(&mut s, *color);
                    s.push_str(" rg ");
                    write_f2(&mut s, rx);
                    s.push(' ');
                    write_f2(&mut s, ry);
                    s.push(' ');
                    write_f2(&mut s, rw);
                    s.push(' ');
                    write_f2(&mut s, rh);
                    s.push_str(" re f\n");
                }
                PaintOp::FillGradient {
                    x,
                    y,
                    width,
                    height,
                    angle_deg,
                    stops,
                } => {
                    if stops.is_empty() {
                        continue;
                    }
                    let rx = x * PX_TO_PT;
                    let rw = width * PX_TO_PT;
                    let rh = height * PX_TO_PT;
                    let ry = page_h_pt - (y * PX_TO_PT) - rh;

                    // Deterministic multi-strip gradient fill clipped strictly to target rect
                    s.push_str("q ");
                    write_f2(&mut s, rx);
                    s.push(' ');
                    write_f2(&mut s, ry);
                    s.push(' ');
                    write_f2(&mut s, rw);
                    s.push(' ');
                    write_f2(&mut s, rh);
                    s.push_str(" re W n\n");

                    let mut sorted_stops = stops.clone();
                    sorted_stops.sort_by(|a, b| a.0.total_cmp(&b.0));

                    if sorted_stops.len() == 1 {
                        write_pdf_rgb(&mut s, sorted_stops[0].1);
                        s.push_str(" rg ");
                        write_f2(&mut s, rx);
                        s.push(' ');
                        write_f2(&mut s, ry);
                        s.push(' ');
                        write_f2(&mut s, rw);
                        s.push(' ');
                        write_f2(&mut s, rh);
                        s.push_str(" re f\n");
                    } else {
                        let pcx = rx + rw * 0.5;
                        let pcy = ry + rh * 0.5;
                        // CSS clockwise angle_deg maps to PDF counter-clockwise -angle_deg
                        let rad = (-angle_deg).to_radians();
                        let (sin_a, cos_a) = rad.sin_cos();
                        // Translate to center and rotate by -angle_deg
                        write_f3(&mut s, cos_a);
                        s.push(' ');
                        write_f3(&mut s, sin_a);
                        s.push(' ');
                        write_f3(&mut s, -sin_a);
                        s.push(' ');
                        write_f3(&mut s, cos_a);
                        s.push(' ');
                        write_f2(&mut s, pcx);
                        s.push(' ');
                        write_f2(&mut s, pcy);
                        s.push_str(" cm\n");

                        let hx = (0.5 * (rw * cos_a.abs() + rh * sin_a.abs())).max(0.5);
                        let hy = (0.5 * (rw * sin_a.abs() + rh * cos_a.abs()) + 1.0).max(1.0);
                        const STEPS: usize = 32;
                        let strip_w = (2.0 * hx) / (STEPS as f64);
                        for i in 0..STEPS {
                            let t = ((i as f64) + 0.5) / (STEPS as f64);
                            let col = sample_gradient_stops(&sorted_stops, t);
                            let sx = -hx + (i as f64) * strip_w;
                            // Slight 0.35pt overlap eliminates anti-aliasing hairlines between strips
                            let sw = strip_w + 0.35;
                            write_pdf_rgb(&mut s, col);
                            s.push_str(" rg ");
                            write_f2(&mut s, sx);
                            s.push(' ');
                            write_f2(&mut s, -hy);
                            s.push(' ');
                            write_f2(&mut s, sw);
                            s.push(' ');
                            write_f2(&mut s, hy * 2.0);
                            s.push_str(" re f\n");
                        }
                    }
                    s.push_str("Q\n");
                }
                PaintOp::FillHatch {
                    x,
                    y,
                    width,
                    height,
                    style,
                    fg,
                    bg,
                } => {
                    let rx = x * PX_TO_PT;
                    let rw = width * PX_TO_PT;
                    let rh = height * PX_TO_PT;
                    let ry = page_h_pt - (y * PX_TO_PT) - rh;

                    s.push_str("q ");
                    write_f2(&mut s, rx);
                    s.push(' ');
                    write_f2(&mut s, ry);
                    s.push(' ');
                    write_f2(&mut s, rw);
                    s.push(' ');
                    write_f2(&mut s, rh);
                    s.push_str(" re W n\n");

                    if let Some(bg_col) = bg {
                        write_pdf_rgb(&mut s, *bg_col);
                        s.push_str(" rg ");
                        write_f2(&mut s, rx);
                        s.push(' ');
                        write_f2(&mut s, ry);
                        s.push(' ');
                        write_f2(&mut s, rw);
                        s.push(' ');
                        write_f2(&mut s, rh);
                        s.push_str(" re f\n");
                    }

                    write_pdf_rgb(&mut s, *fg);
                    s.push_str(" RG 0.60 w ");
                    let step = 6.0 * PX_TO_PT;
                    let mut push_seg = |x1: f64, y1: f64, x2: f64, y2: f64| {
                        write_f2(&mut s, x1);
                        s.push(' ');
                        write_f2(&mut s, y1);
                        s.push_str(" m ");
                        write_f2(&mut s, x2);
                        s.push(' ');
                        write_f2(&mut s, y2);
                        s.push_str(" l ");
                    };
                    let emit_h = |push: &mut dyn FnMut(f64, f64, f64, f64)| {
                        let mut yy = ry + step * 0.5;
                        while yy < ry + rh {
                            push(rx, yy, rx + rw, yy);
                            yy += step;
                        }
                    };
                    let emit_v = |push: &mut dyn FnMut(f64, f64, f64, f64)| {
                        let mut xx = rx + step * 0.5;
                        while xx < rx + rw {
                            push(xx, ry, xx, ry + rh);
                            xx += step;
                        }
                    };
                    // In PDF Y-up: Hancom Slash ＼ goes (x, top) -> (x + h, bottom); BackSlash ／ goes (x, bottom) -> (x + h, top)
                    let emit_slash = |push: &mut dyn FnMut(f64, f64, f64, f64)| {
                        let mut d = -rh;
                        while d < rw + rh {
                            push(rx + d, ry + rh, rx + d + rh, ry);
                            d += step;
                        }
                    };
                    let emit_backslash = |push: &mut dyn FnMut(f64, f64, f64, f64)| {
                        let mut d = -rh;
                        while d < rw + rh {
                            push(rx + d, ry, rx + d + rh, ry + rh);
                            d += step;
                        }
                    };

                    match style {
                        HatchStyle::Horizontal => emit_h(&mut push_seg),
                        HatchStyle::Vertical => emit_v(&mut push_seg),
                        HatchStyle::Slash => emit_slash(&mut push_seg),
                        HatchStyle::BackSlash => emit_backslash(&mut push_seg),
                        HatchStyle::Cross => {
                            emit_h(&mut push_seg);
                            emit_v(&mut push_seg);
                        }
                        HatchStyle::CrossDiagonal => {
                            emit_slash(&mut push_seg);
                            emit_backslash(&mut push_seg);
                        }
                    }
                    s.push_str("S\nQ\n");
                }
                PaintOp::StrokeLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    width,
                    color,
                    style,
                } => {
                    let px1 = x1 * PX_TO_PT;
                    let py1 = page_h_pt - y1 * PX_TO_PT;
                    let px2 = x2 * PX_TO_PT;
                    let py2 = page_h_pt - y2 * PX_TO_PT;
                    let lw = (width * PX_TO_PT).max(0.5);
                    let dash_cmd = match style {
                        BorderLineKind::Dash | BorderLineKind::LongDash => "[5 3] 0 d ",
                        BorderLineKind::Dot | BorderLineKind::CircleDot => "[1.5 2.5] 0 d ",
                        BorderLineKind::DashDot => "[6 2 1.5 2] 0 d ",
                        BorderLineKind::DashDotDot => "[6 2 1.5 2 1.5 2] 0 d ",
                        _ => "",
                    };
                    if !dash_cmd.is_empty() {
                        s.push_str("q ");
                        s.push_str(dash_cmd);
                    }
                    write_pdf_rgb(&mut s, *color);
                    s.push_str(" RG ");
                    write_f2(&mut s, lw);
                    s.push_str(" w ");
                    write_f2(&mut s, px1);
                    s.push(' ');
                    write_f2(&mut s, py1);
                    s.push_str(" m ");
                    write_f2(&mut s, px2);
                    s.push(' ');
                    write_f2(&mut s, py2);
                    s.push_str(" l S");
                    if !dash_cmd.is_empty() {
                        s.push_str(" Q");
                    }
                    s.push('\n');
                }
                PaintOp::DrawEllipse {
                    cx,
                    cy,
                    rx,
                    ry,
                    fill,
                    stroke,
                    stroke_width,
                } => {
                    let k = 0.55228475;
                    let pcx = cx * PX_TO_PT;
                    let pcy = page_h_pt - cy * PX_TO_PT;
                    let prx = rx * PX_TO_PT;
                    let pry = ry * PX_TO_PT;
                    let ox = prx * k;
                    let oy = pry * k;
                    let mut path_str = String::with_capacity(192);
                    let push_pair = |buf: &mut String, a: f64, b: f64| {
                        write_f2(buf, a);
                        buf.push(' ');
                        write_f2(buf, b);
                        buf.push(' ');
                    };
                    push_pair(&mut path_str, pcx - prx, pcy);
                    path_str.push_str("m ");
                    push_pair(&mut path_str, pcx - prx, pcy + oy);
                    push_pair(&mut path_str, pcx - ox, pcy + pry);
                    push_pair(&mut path_str, pcx, pcy + pry);
                    path_str.push_str("c ");
                    push_pair(&mut path_str, pcx + ox, pcy + pry);
                    push_pair(&mut path_str, pcx + prx, pcy + oy);
                    push_pair(&mut path_str, pcx + prx, pcy);
                    path_str.push_str("c ");
                    push_pair(&mut path_str, pcx + prx, pcy - oy);
                    push_pair(&mut path_str, pcx + ox, pcy - pry);
                    push_pair(&mut path_str, pcx, pcy - pry);
                    path_str.push_str("c ");
                    push_pair(&mut path_str, pcx - ox, pcy - pry);
                    push_pair(&mut path_str, pcx - prx, pcy - oy);
                    push_pair(&mut path_str, pcx - prx, pcy);
                    path_str.push_str("c h");

                    if let Some(fc) = fill {
                        write_pdf_rgb(&mut s, *fc);
                        s.push_str(" rg ");
                        s.push_str(&path_str);
                        s.push_str(" f\n");
                    }
                    if let Some(sc) = stroke {
                        write_pdf_rgb(&mut s, *sc);
                        s.push_str(" RG ");
                        write_f2(&mut s, (stroke_width * PX_TO_PT).max(0.5));
                        s.push_str(" w ");
                        s.push_str(&path_str);
                        s.push_str(" S\n");
                    }
                }
                PaintOp::FillPath { cmds, color } => {
                    if !cmds.is_empty() {
                        write_pdf_rgb(&mut s, *color);
                        s.push_str(" rg ");
                        write_path_cmds_pdf(&mut s, cmds, page_h_pt);
                        s.push_str("f\n");
                    }
                }
                PaintOp::StrokePath { cmds, width, color } => {
                    if !cmds.is_empty() {
                        write_pdf_rgb(&mut s, *color);
                        s.push_str(" RG ");
                        write_f2(&mut s, (width * PX_TO_PT).max(0.5));
                        s.push_str(" w ");
                        write_path_cmds_pdf(&mut s, cmds, page_h_pt);
                        s.push_str("S\n");
                    }
                }
                PaintOp::TextRun {
                    x,
                    y,
                    text,
                    font_family,
                    font_size_px,
                    bold,
                    italic,
                    underline,
                    strikeout,
                    color,
                    width_px,
                } => {
                    emit_pdf_text_run(
                        &mut s,
                        *x,
                        *y,
                        text,
                        font_family,
                        *font_size_px,
                        *bold,
                        *italic,
                        *underline,
                        *strikeout,
                        *color,
                        *width_px,
                        None,
                        page_h_pt,
                        text_as_paths,
                        ratio_pct,
                        spacing_pct,
                    );
                }
                PaintOp::RotatedTextRun {
                    x,
                    y,
                    text,
                    font_family,
                    font_size_px,
                    bold,
                    italic,
                    underline,
                    strikeout,
                    color,
                    width_px,
                    angle_deg,
                } => {
                    emit_pdf_text_run(
                        &mut s,
                        *x,
                        *y,
                        text,
                        font_family,
                        *font_size_px,
                        *bold,
                        *italic,
                        *underline,
                        *strikeout,
                        *color,
                        *width_px,
                        Some(*angle_deg),
                        page_h_pt,
                        text_as_paths,
                        ratio_pct,
                        spacing_pct,
                    );
                }
                PaintOp::ClipRectPush {
                    x,
                    y,
                    width,
                    height,
                } => {
                    let rx = x * PX_TO_PT;
                    let rw = width * PX_TO_PT;
                    let rh = height * PX_TO_PT;
                    let ry = page_h_pt - (y * PX_TO_PT) - rh;
                    s.push_str("q ");
                    write_f2(&mut s, rx);
                    s.push(' ');
                    write_f2(&mut s, ry);
                    s.push(' ');
                    write_f2(&mut s, rw);
                    s.push(' ');
                    write_f2(&mut s, rh);
                    s.push_str(" re W n\n");
                    clip_depth += 1;
                }
                PaintOp::ClipPop => {
                    if clip_depth > 0 {
                        s.push_str("Q\n");
                        clip_depth -= 1;
                    }
                }
                PaintOp::DrawImage {
                    x,
                    y,
                    width,
                    height,
                    data_base64,
                    ..
                } => {
                    if let Some(obj_id) = ensure_png_xobject(data_base64, objects, image_cache) {
                        let im_name = if let Some(existing) = page_xobj_names.get(&obj_id) {
                            existing.clone()
                        } else {
                            let name = format!("Im{}", page_xobjects.len() + 1);
                            page_xobjects.push((name.clone(), obj_id));
                            page_xobj_names.insert(obj_id, name.clone());
                            name
                        };
                        let rx = x * PX_TO_PT;
                        let rw = width * PX_TO_PT;
                        let rh = height * PX_TO_PT;
                        let ry = page_h_pt - (y * PX_TO_PT) - rh;
                        s.push_str("q ");
                        write_f2(&mut s, rw);
                        s.push_str(" 0 0 ");
                        write_f2(&mut s, rh);
                        s.push(' ');
                        write_f2(&mut s, rx);
                        s.push(' ');
                        write_f2(&mut s, ry);
                        s.push_str(" cm /");
                        s.push_str(&im_name);
                        s.push_str(" Do Q\n");
                    }
                }
                PaintOp::DebugBox { .. } | PaintOp::TextStyleHint { .. } => {}
            }
        }

        while clip_depth > 0 {
            s.push_str("Q\n");
            clip_depth -= 1;
        }
    }
    s
}

#[allow(clippy::too_many_arguments)]
fn emit_pdf_text_run(
    s: &mut String,
    x: f64,
    y: f64,
    text: &str,
    font_family: &str,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    underline: bool,
    strikeout: bool,
    color: ColorRef,
    width_px: f64,
    angle_deg: Option<f64>,
    page_h_pt: f64,
    text_as_paths: bool,
    ratio_pct: u16,
    spacing_pct: i16,
) {
    let mut drew_paths = false;
    let rot_deg = angle_deg.unwrap_or(0.0);
    let has_rot = rot_deg.abs() > 1e-6;

    if text_as_paths || !text.is_ascii() {
        if !has_rot && !text_as_paths {
            drew_paths = font_metrics::write_text_run_pdf_paths(
                s,
                text,
                x,
                y,
                font_family,
                font_size_px,
                bold,
                italic,
                ratio_pct,
                spacing_pct,
                color,
                page_h_pt,
            );
        } else {
            let (raw_cmds, _) = font_metrics::outline_text_run_with_font(
                text,
                x,
                y,
                font_family,
                font_size_px,
                bold,
                italic,
                ratio_pct,
                spacing_pct,
            );
            let cmds = if has_rot {
                font_metrics::rotate_path_cmds(&raw_cmds, x, y, rot_deg)
            } else {
                raw_cmds
            };
            if !cmds.is_empty() {
                write_pdf_rgb(s, color);
                s.push_str(" rg ");
                write_path_cmds_pdf(s, &cmds, page_h_pt);
                s.push_str("f\n");
                drew_paths = true;
            }
        }
    }

    if !drew_paths {
        let tx = x * PX_TO_PT;
        let ty = page_h_pt - y * PX_TO_PT;
        let fs = (font_size_px * PX_TO_PT).max(6.0);
        let escaped = pdf_ascii_escape(text);
        s.push_str("BT /F1 ");
        write_f2(s, fs);
        s.push_str(" Tf ");
        write_pdf_rgb(s, color);
        s.push_str(" rg ");
        if ratio_pct != 100 {
            let _ = write!(s, "{} Tz ", ratio_pct.max(10));
        }
        if spacing_pct != 0 {
            let tc_pt = fs * (f64::from(spacing_pct) / 100.0);
            write_f2(s, tc_pt);
            s.push_str(" Tc ");
        }
        if has_rot {
            // CSS clockwise rotation -> PDF counter-clockwise rotation by -rot_deg
            let rad = (-rot_deg).to_radians();
            let (sin_a, cos_a) = rad.sin_cos();
            write_f3(s, cos_a);
            s.push(' ');
            write_f3(s, sin_a);
            s.push(' ');
            write_f3(s, -sin_a);
            s.push(' ');
            write_f3(s, cos_a);
            s.push(' ');
            write_f2(s, tx);
            s.push(' ');
            write_f2(s, ty);
            s.push_str(" Tm (");
        } else {
            write_f2(s, tx);
            s.push(' ');
            write_f2(s, ty);
            s.push_str(" Td (");
        }
        s.push_str(&escaped);
        s.push_str(") Tj ");
        if ratio_pct != 100 {
            s.push_str("100 Tz ");
        }
        if spacing_pct != 0 {
            s.push_str("0 Tc ");
        }
        s.push_str("ET\n");
    }

    let emit_deco_line = |s: &mut String, dy_css: f64| {
        let (x1_c, y1_c, x2_c, y2_c) = if has_rot {
            let rad = rot_deg.to_radians();
            let (sin_a, cos_a) = rad.sin_cos();
            let rot_pt = |dx: f64, dy: f64| -> (f64, f64) {
                (x + dx * cos_a - dy * sin_a, y + dx * sin_a + dy * cos_a)
            };
            let (ax, ay) = rot_pt(0.0, dy_css);
            let (bx, by) = rot_pt(width_px, dy_css);
            (ax, ay, bx, by)
        } else {
            (x, y + dy_css, x + width_px, y + dy_css)
        };
        write_pdf_rgb(s, color);
        s.push_str(" RG 0.70 w ");
        write_f2(s, x1_c * PX_TO_PT);
        s.push(' ');
        write_f2(s, page_h_pt - y1_c * PX_TO_PT);
        s.push_str(" m ");
        write_f2(s, x2_c * PX_TO_PT);
        s.push(' ');
        write_f2(s, page_h_pt - y2_c * PX_TO_PT);
        s.push_str(" l S\n");
    };

    if underline {
        emit_deco_line(s, 2.0);
    }
    if strikeout {
        emit_deco_line(s, -font_size_px * 0.35);
    }
}

fn write_path_cmds_pdf(out: &mut String, cmds: &[PathCmd], page_h_pt: f64) {
    let mut cur_x = 0.0f64;
    let mut cur_y = 0.0f64;
    for cmd in cmds {
        match *cmd {
            PathCmd::MoveTo { x, y } => {
                let px = x * PX_TO_PT;
                let py = page_h_pt - y * PX_TO_PT;
                write_f2(out, px);
                out.push(' ');
                write_f2(out, py);
                out.push_str(" m ");
                cur_x = px;
                cur_y = py;
            }
            PathCmd::LineTo { x, y } => {
                let px = x * PX_TO_PT;
                let py = page_h_pt - y * PX_TO_PT;
                write_f2(out, px);
                out.push(' ');
                write_f2(out, py);
                out.push_str(" l ");
                cur_x = px;
                cur_y = py;
            }
            PathCmd::QuadTo { x1, y1, x, y } => {
                // Elevate quadratic Bezier to cubic Bezier for PDF `c` operator
                let qx = x1 * PX_TO_PT;
                let qy = page_h_pt - y1 * PX_TO_PT;
                let px = x * PX_TO_PT;
                let py = page_h_pt - y * PX_TO_PT;
                let c1x = cur_x + (2.0 / 3.0) * (qx - cur_x);
                let c1y = cur_y + (2.0 / 3.0) * (qy - cur_y);
                let c2x = px + (2.0 / 3.0) * (qx - px);
                let c2y = py + (2.0 / 3.0) * (qy - py);
                write_f2(out, c1x);
                out.push(' ');
                write_f2(out, c1y);
                out.push(' ');
                write_f2(out, c2x);
                out.push(' ');
                write_f2(out, c2y);
                out.push(' ');
                write_f2(out, px);
                out.push(' ');
                write_f2(out, py);
                out.push_str(" c ");
                cur_x = px;
                cur_y = py;
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let c1x = x1 * PX_TO_PT;
                let c1y = page_h_pt - y1 * PX_TO_PT;
                let c2x = x2 * PX_TO_PT;
                let c2y = page_h_pt - y2 * PX_TO_PT;
                let px = x * PX_TO_PT;
                let py = page_h_pt - y * PX_TO_PT;
                write_f2(out, c1x);
                out.push(' ');
                write_f2(out, c1y);
                out.push(' ');
                write_f2(out, c2x);
                out.push(' ');
                write_f2(out, c2y);
                out.push(' ');
                write_f2(out, px);
                out.push(' ');
                write_f2(out, py);
                out.push_str(" c ");
                cur_x = px;
                cur_y = py;
            }
            PathCmd::Close => {
                out.push_str("h ");
            }
        }
    }
}

fn pdf_ascii_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\\' => out.push_str("\\\\"),
            c if c.is_ascii() && !c.is_control() => out.push(c),
            _ => out.push('?'),
        }
    }
    out
}

// ============================================================================
// Paint IR v2 Deterministic Vector PDF 1.7 Backend
// ============================================================================

use crate::error::{Hwp2xError, Result};
use crate::paint::{
    BackendCapabilities, BlendMode as PaintBlendMode, BookmarkNode, BorderLineStyle, ClipShape,
    EmbossMode, FillRule as PaintFillRule, FontResourceId, GradientStop as PaintGradientStop,
    ImageEffectKind, ImageEffectSpec, ImageResourceId, LayerNode, LineCap as PaintLineCap,
    LineJoin as PaintLineJoin, LinkAnnotation, LinkTarget, LoweringOptions, PaintBrush, PaintColor,
    PaintCommand, PaintDocument, PaintPlane, PathVerb, RenderProfile as PaintProfile,
    ResourceArena, SceneLayerTree, StrikeoutStyle, StrokeGeometry, StrokeStyle, SymMarkKind,
    SymMarkPosition, TextDecorations, TextOutlineStyle, TextShadowKind, Transform2D,
    UnderlinePosition, UnderlineStyle, VectorPath, sha256,
};
use crate::renderer::fast_fmt::{write_f4, write_paint_pdf_rgb};
use crate::units::RectPx;
use std::collections::{BTreeMap, BTreeSet};

/// Text rendering mode for Paint IR v2 PDF 1.7 export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfTextMode {
    /// Emit all text glyphs as font-free vector Bezier outlines (zero font dependencies).
    TextAsPaths,
    /// Embed compact subsetted TrueType `CIDFontType2`, `/FontDescriptor` (`/FontFile2`),
    /// `/W` width array, and `/ToUnicode` CMap so Korean/CJK & Latin PDFs are natively
    /// searchable, copy-pasteable, and compact.
    #[default]
    EmbeddedSubset,
    /// Emit visible vector outlines for 100% viewer-independent pixel fidelity PLUS an
    /// aligned invisible (`3 Tr`) searchable text layer for full Ctrl+F / copy-paste.
    SearchableOutlines,
}

/// Configuration options for deterministic Paint IR v2 PDF 1.7 generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfRenderOptions {
    /// Emit all text glyphs as font-free vector Bezier outlines (overrides `text_mode` when `true`).
    pub text_as_paths: bool,
    /// Selects how text runs are encoded in Paint IR v2 PDF output.
    pub text_mode: PdfTextMode,
    /// Compress page content streams with `/FlateDecode`.
    pub compress_streams: bool,
    /// Optional document title written into the `/Info` dictionary.
    pub title: Option<String>,
    /// Optional document author written into the `/Info` dictionary.
    pub author: Option<String>,
    /// Optional document subject written into the `/Info` dictionary.
    pub subject: Option<String>,
    /// Preflight guard: maximum permitted pages per document.
    pub max_pages: usize,
    /// Preflight guard: maximum decoded pixel count per embedded image.
    pub max_image_pixels: u64,
    /// Automatic capability lowering options (conical/square gradients, unsafe link stripping).
    pub lowering: LoweringOptions,
}

impl PdfRenderOptions {
    /// Resolve effective [`PdfTextMode`], honoring legacy `text_as_paths: true` override.
    #[inline]
    pub const fn effective_text_mode(&self) -> PdfTextMode {
        if self.text_as_paths {
            PdfTextMode::TextAsPaths
        } else {
            self.text_mode
        }
    }
}

impl Default for PdfRenderOptions {
    fn default() -> Self {
        Self {
            text_as_paths: false,
            text_mode: PdfTextMode::EmbeddedSubset,
            compress_streams: false,
            title: None,
            author: None,
            subject: None,
            max_pages: 10_000,
            max_image_pixels: 64_000_000,
            lowering: LoweringOptions::default(),
        }
    }
}

/// Declare the canonical [`BackendCapabilities`] of the deterministic vector PDF backend.
pub fn pdf_capabilities() -> BackendCapabilities {
    BackendCapabilities::pdf_vector()
}

/// Render a Paint IR v2 [`PaintDocument`] into deterministic, byte-reproducible PDF 1.7 bytes
/// using the default system [`crate::renderer::font_env::FontEnvironment`].
pub fn render_paint_document_to_pdf(
    doc: &PaintDocument,
    options: &PdfRenderOptions,
) -> Result<Vec<u8>> {
    render_paint_document_to_pdf_with_fonts(
        doc,
        options,
        crate::renderer::font_env::FontEnvironment::default_system(),
    )
}

/// Render a Paint IR v2 [`PaintDocument`] into deterministic, byte-reproducible PDF 1.7 bytes
/// using an explicit [`crate::renderer::font_env::FontEnvironment`] (supporting host-injected
/// [`crate::renderer::font_env::SharedFontDb`] and isolated zero-disk-probing mode).
pub fn render_paint_document_to_pdf_with_fonts(
    doc: &PaintDocument,
    options: &PdfRenderOptions,
    font_env: &crate::renderer::font_env::FontEnvironment,
) -> Result<Vec<u8>> {
    if doc.pages.len() > options.max_pages {
        return Err(Hwp2xError::Command(format!(
            "PDF page limit exceeded: {} > {}",
            doc.pages.len(),
            options.max_pages
        )));
    }

    let caps = BackendCapabilities::pdf_vector();
    let (lowered_doc, _) = doc.lower_for_backend(&caps, &options.lowering);
    let page_count = lowered_doc.pages.len();
    let text_mode = options.effective_text_mode();

    let mut objects: Vec<Vec<u8>> = Vec::with_capacity(16 + page_count * 4);
    // Obj 1: Catalog (updated if /Outlines present)
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    // Obj 2: Pages (updated after page IDs are finalized)
    objects.push(Vec::new());
    // Obj 3..=6: Built-in standard Helvetica family fonts
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".to_vec());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Oblique >>".to_vec());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-BoldOblique >>".to_vec());
    // Obj 7: Deterministic /Info metadata dictionary (fixed timestamps for byte-reproducibility)
    let info_dict = build_pdf_info_dict(options);
    objects.push(info_dict.into_bytes());

    // Pre-allocate deterministic Page object IDs so forward /GoTo links and /Outlines resolve cleanly.
    let mut page_ids: Vec<usize> = Vec::with_capacity(page_count);
    let mut page_heights_pt: Vec<f64> = Vec::with_capacity(page_count);
    for page in &lowered_doc.pages {
        let pid = alloc_obj(&mut objects, Vec::new());
        page_ids.push(pid);
        page_heights_pt.push(page.height_px * PX_TO_PT);
    }

    // Pre-scan document text runs and build deterministic subsetted TrueType CIDFontType2
    // object graphs whenever EmbeddedSubset or SearchableOutlines mode is active.
    let cid_fonts = if text_mode != PdfTextMode::TextAsPaths {
        build_document_subset_cid_fonts(
            &lowered_doc,
            &mut objects,
            options.compress_streams,
            font_env,
        )
    } else {
        PdfCidFontRegistry::default()
    };

    // Document-wide deterministic resource deduplication caches (strictly BTreeMap).
    let mut shared = PdfSharedResources {
        ext_gstates: BTreeMap::new(),
        shadings: BTreeMap::new(),
        patterns: BTreeMap::new(),
        arena_images: BTreeMap::new(),
        inline_images: BTreeMap::new(),
    };

    for (page_idx, page) in lowered_doc.pages.iter().enumerate() {
        let w_pt = page.width_px * PX_TO_PT;
        let h_pt = page.height_px * PX_TO_PT;

        let mut page_res = PdfPageResources::default();
        let mut collected_links: Vec<LinkAnnotation> = Vec::new();
        for link in page.links.iter().chain(page.tree.links.iter()) {
            if (!options.lowering.strip_unsafe_links || link.is_safe_target())
                && !collected_links.contains(link)
            {
                collected_links.push(link.clone());
            }
        }

        let content_stream = {
            let mut emitter = PdfV2Emitter {
                arena: &lowered_doc.resources,
                options,
                text_mode,
                cid_fonts: &cid_fonts,
                profile: page.tree.profile,
                page_h_pt: h_pt,
                objects: &mut objects,
                shared: &mut shared,
                page_res: &mut page_res,
                collected_links: &mut collected_links,
                out: String::with_capacity(2048),
                active_opacity: 1.0,
                active_blend: PaintBlendMode::Normal,
                opacity_stack: Vec::new(),
            };
            emitter.emit_scene_tree(&page.tree);
            emitter.out
        };

        let content_id = if options.compress_streams {
            let compressed = zlib_compress(content_stream.as_bytes());
            let dict = format!("<< /Filter /FlateDecode /Length {} >>", compressed.len());
            alloc_obj(&mut objects, build_stream_object(&dict, &compressed))
        } else {
            let dict = format!("<< /Length {} >>", content_stream.len());
            alloc_obj(
                &mut objects,
                build_stream_object(&dict, content_stream.as_bytes()),
            )
        };

        // Emit interactive /Annots (/Subtype /Link) for both external /URI and internal /GoTo targets.
        let mut annot_ids: Vec<usize> = Vec::new();
        for link in &collected_links {
            if options.lowering.strip_unsafe_links && !link.is_safe_target() {
                continue;
            }
            if let Some(aid) =
                alloc_pdf_link_annot(&mut objects, link, h_pt, &page_ids, &page_heights_pt)
            {
                annot_ids.push(aid);
            }
        }

        // Assemble deterministic page /Resources dictionary.
        let mut resources = String::with_capacity(256);
        resources.push_str("<< /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R /F4 6 0 R");
        for (name, obj_id) in &page_res.cid_fonts {
            let _ = write!(resources, " /{name} {obj_id} 0 R");
        }
        resources.push_str(" >>");
        if !page_res.ext_gstates.is_empty() {
            resources.push_str(" /ExtGState <<");
            for (name, obj_id) in &page_res.ext_gstates {
                let _ = write!(resources, " /{name} {obj_id} 0 R");
            }
            resources.push_str(" >>");
        }
        if !page_res.shadings.is_empty() {
            resources.push_str(" /Shading <<");
            for (name, obj_id) in &page_res.shadings {
                let _ = write!(resources, " /{name} {obj_id} 0 R");
            }
            resources.push_str(" >>");
        }
        if !page_res.patterns.is_empty() {
            resources.push_str(" /Pattern <<");
            for (name, obj_id) in &page_res.patterns {
                let _ = write!(resources, " /{name} {obj_id} 0 R");
            }
            resources.push_str(" >>");
        }
        if !page_res.xobjects.is_empty() {
            resources.push_str(" /XObject <<");
            for (name, obj_id) in &page_res.xobjects {
                let _ = write!(resources, " /{name} {obj_id} 0 R");
            }
            resources.push_str(" >>");
        }
        resources.push_str(" >>");

        let mut page_obj = String::with_capacity(256 + resources.len());
        page_obj.push_str("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ");
        write_f2(&mut page_obj, w_pt);
        page_obj.push(' ');
        write_f2(&mut page_obj, h_pt);
        page_obj.push_str("] /Resources ");
        page_obj.push_str(&resources);
        let _ = write!(page_obj, " /Contents {content_id} 0 R");
        if !annot_ids.is_empty() {
            page_obj.push_str(" /Annots [");
            for (idx, aid) in annot_ids.iter().enumerate() {
                if idx > 0 {
                    page_obj.push(' ');
                }
                let _ = write!(page_obj, "{aid} 0 R");
            }
            page_obj.push(']');
        }
        page_obj.push_str(" >>");
        let pid = page_ids[page_idx];
        objects[pid - 1] = page_obj.into_bytes();
    }

    // Build hierarchical /Outlines bookmark tree if bookmarks exist.
    if !lowered_doc.bookmarks.is_empty() && !page_ids.is_empty() {
        let outlines_root_id = alloc_pdf_outlines(
            &mut objects,
            &lowered_doc.bookmarks,
            &page_ids,
            &page_heights_pt,
        );
        objects[0] = format!(
            "<< /Type /Catalog /Pages 2 0 R /Outlines {outlines_root_id} 0 R /PageMode /UseOutlines >>"
        )
        .into_bytes();
    }

    // Fill Object 2 (/Pages).
    let mut kids = String::with_capacity(page_ids.len() * 8);
    for (idx, pid) in page_ids.iter().enumerate() {
        if idx > 0 {
            kids.push(' ');
        }
        let _ = write!(kids, "{pid} 0 R");
    }
    objects[1] = format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} >>").into_bytes();

    // Serialize PDF 1.7 with deterministic xref table and SHA-256 content-derived /ID.
    let total_body_bytes: usize = objects.iter().map(Vec::len).sum();
    let mut pdf = Vec::with_capacity(total_body_bytes + 1024 + objects.len() * 48);
    pdf.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = Vec::with_capacity(objects.len() + 1);
    offsets.push(0);

    let mut hdr = String::with_capacity(32);
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        hdr.clear();
        let _ = writeln!(hdr, "{} 0 obj", idx + 1);
        pdf.extend_from_slice(hdr.as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }

    let doc_hash = sha256(&pdf);
    let mut id_hex = String::with_capacity(32);
    for b in &doc_hash[..16] {
        let _ = write!(id_hex, "{b:02X}");
    }

    let xref_pos = pdf.len();
    hdr.clear();
    let _ = writeln!(hdr, "xref\n0 {}", offsets.len());
    pdf.extend_from_slice(hdr.as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        hdr.clear();
        let _ = writeln!(hdr, "{off:010} 00000 n ");
        pdf.extend_from_slice(hdr.as_bytes());
    }
    hdr.clear();
    let _ = writeln!(
        hdr,
        "trailer\n<< /Size {} /Root 1 0 R /Info 7 0 R /ID [<{id_hex}> <{id_hex}>] >>\nstartxref\n{}\n%%EOF",
        offsets.len(),
        xref_pos
    );
    pdf.extend_from_slice(hdr.as_bytes());
    Ok(pdf)
}

fn build_pdf_info_dict(options: &PdfRenderOptions) -> String {
    let mut s = String::with_capacity(192);
    s.push_str("<< /Producer (hwp2x) /Creator (hwp2x Paint IR v2) /CreationDate (D:20260101000000Z) /ModDate (D:20260101000000Z)");
    if let Some(title) = &options.title {
        s.push_str(" /Title ");
        s.push_str(&encode_pdf_text_string(title));
    }
    if let Some(author) = &options.author {
        s.push_str(" /Author ");
        s.push_str(&encode_pdf_text_string(author));
    }
    if let Some(subject) = &options.subject {
        s.push_str(" /Subject ");
        s.push_str(&encode_pdf_text_string(subject));
    }
    s.push_str(" >>");
    s
}

/// Encode a UTF-8 string as a PDF literal string (if pure printable ASCII) or UTF-16BE BOM hex string `<FEFF...>`.
fn encode_pdf_text_string(text: &str) -> String {
    if text.chars().all(|c| c.is_ascii() && !c.is_control()) {
        format!("({})", pdf_ascii_escape(text))
    } else {
        let mut out = String::with_capacity(6 + text.len() * 4);
        out.push_str("<FEFF");
        for unit in text.encode_utf16() {
            let _ = write!(out, "{unit:04X}");
        }
        out.push('>');
        out
    }
}

fn alloc_pdf_link_annot(
    objects: &mut Vec<Vec<u8>>,
    link: &LinkAnnotation,
    page_h_pt: f64,
    page_ids: &[usize],
    page_heights_pt: &[f64],
) -> Option<usize> {
    if page_ids.is_empty() {
        return None;
    }
    let rx1 = link.rect.x * PX_TO_PT;
    let rx2 = (link.rect.x + link.rect.width.max(0.0)) * PX_TO_PT;
    let ry1 = page_h_pt - (link.rect.y + link.rect.height.max(0.0)) * PX_TO_PT;
    let ry2 = page_h_pt - link.rect.y * PX_TO_PT;

    let mut d = String::with_capacity(160);
    d.push_str("<< /Type /Annot /Subtype /Link /Rect [");
    write_f2(&mut d, rx1);
    d.push(' ');
    write_f2(&mut d, ry1);
    d.push(' ');
    write_f2(&mut d, rx2);
    d.push(' ');
    write_f2(&mut d, ry2);
    d.push_str("] /Border [0 0 0]");
    match &link.target {
        LinkTarget::Uri(uri) => {
            d.push_str(" /A << /S /URI /URI (");
            d.push_str(&pdf_ascii_escape(uri));
            d.push_str(") >>");
        }
        LinkTarget::InternalDest { page, x, y } => {
            let target_idx = (*page).min(page_ids.len() - 1);
            let target_pid = page_ids[target_idx];
            let target_h = page_heights_pt[target_idx];
            let dx = x * PX_TO_PT;
            let dy = (target_h - y * PX_TO_PT).clamp(0.0, target_h);
            let _ = write!(d, " /A << /S /GoTo /D [{target_pid} 0 R /XYZ ");
            write_f2(&mut d, dx);
            d.push(' ');
            write_f2(&mut d, dy);
            d.push_str(" null] >>");
        }
    }
    d.push_str(" >>");
    Some(alloc_obj(objects, d.into_bytes()))
}

fn alloc_pdf_outlines(
    objects: &mut Vec<Vec<u8>>,
    bookmarks: &[BookmarkNode],
    page_ids: &[usize],
    page_heights_pt: &[f64],
) -> usize {
    let root_id = alloc_obj(objects, Vec::new());
    let (first_id, last_id, total_visible) =
        alloc_outline_siblings(objects, bookmarks, root_id, page_ids, page_heights_pt);
    let root_body = if let (Some(f), Some(l)) = (first_id, last_id) {
        format!("<< /Type /Outlines /First {f} 0 R /Last {l} 0 R /Count {total_visible} >>")
    } else {
        "<< /Type /Outlines /Count 0 >>".to_string()
    };
    objects[root_id - 1] = root_body.into_bytes();
    root_id
}

fn alloc_outline_siblings(
    objects: &mut Vec<Vec<u8>>,
    nodes: &[BookmarkNode],
    parent_id: usize,
    page_ids: &[usize],
    page_heights_pt: &[f64],
) -> (Option<usize>, Option<usize>, usize) {
    if nodes.is_empty() {
        return (None, None, 0);
    }
    // Pre-allocate object IDs for this sibling list so /Prev and /Next links are exact.
    let sibling_ids: Vec<usize> = (0..nodes.len())
        .map(|_| alloc_obj(objects, Vec::new()))
        .collect();
    let mut total_count = 0usize;

    for (idx, node) in nodes.iter().enumerate() {
        let my_id = sibling_ids[idx];
        let (child_first, child_last, child_count) =
            alloc_outline_siblings(objects, &node.children, my_id, page_ids, page_heights_pt);
        total_count += 1 + child_count;

        let target_idx = node.page.min(page_ids.len() - 1);
        let target_pid = page_ids[target_idx];
        let target_h = page_heights_pt[target_idx];
        let dest_y = (target_h - node.y * PX_TO_PT).clamp(0.0, target_h);

        let mut dict = String::with_capacity(192);
        dict.push_str("<< /Title ");
        dict.push_str(&encode_pdf_text_string(&node.title));
        let _ = write!(dict, " /Parent {parent_id} 0 R");
        if idx > 0 {
            let _ = write!(dict, " /Prev {} 0 R", sibling_ids[idx - 1]);
        }
        if idx + 1 < sibling_ids.len() {
            let _ = write!(dict, " /Next {} 0 R", sibling_ids[idx + 1]);
        }
        if let (Some(cf), Some(cl)) = (child_first, child_last) {
            let _ = write!(dict, " /First {cf} 0 R /Last {cl} 0 R /Count {child_count}");
        }
        let _ = write!(dict, " /Dest [{target_pid} 0 R /XYZ 0 ");
        write_f2(&mut dict, dest_y);
        dict.push_str(" null] >>");
        objects[my_id - 1] = dict.into_bytes();
    }

    (
        sibling_ids.first().copied(),
        sibling_ids.last().copied(),
        total_count,
    )
}

/// Subsetted TrueType CIDFontType2 artifact registered in a PDF 1.7 document.
struct PdfEmbeddedCidFont {
    /// Object ID of the `/Subtype /Type0` root font dictionary.
    type0_obj_id: usize,
    /// Resource name (e.g. `CF1`, `CF2`, ...).
    resource_name: String,
    bold: bool,
    italic: bool,
    /// Mapping from Unicode scalar value -> dense subset GID (`0..K`).
    unicode_to_new_gid: BTreeMap<u32, u16>,
}

/// Deterministic document-wide registry of embedded subsetted TrueType CIDFontType2 faces.
#[derive(Default)]
struct PdfCidFontRegistry {
    by_id: BTreeMap<FontResourceId, usize>,
    by_style: BTreeMap<(String, bool, bool), usize>,
    by_family: BTreeMap<String, usize>,
    fonts: Vec<PdfEmbeddedCidFont>,
}

impl PdfCidFontRegistry {
    fn resolve(
        &self,
        font_resource_id: Option<FontResourceId>,
        family: &str,
        bold: bool,
        italic: bool,
        text: &str,
    ) -> Option<&PdfEmbeddedCidFont> {
        let covers_text = |f: &PdfEmbeddedCidFont| -> bool {
            text.chars()
                .all(|ch| ch.is_control() || f.unicode_to_new_gid.contains_key(&(ch as u32)))
        };
        if let Some(fid) = font_resource_id
            && let Some(&idx) = self.by_id.get(&fid)
            && covers_text(&self.fonts[idx])
        {
            return Some(&self.fonts[idx]);
        }
        if !family.is_empty() {
            if let Some(&idx) = self.by_style.get(&(family.to_string(), bold, italic))
                && covers_text(&self.fonts[idx])
            {
                return Some(&self.fonts[idx]);
            }
            if let Some(&idx) = self.by_family.get(family)
                && covers_text(&self.fonts[idx])
            {
                return Some(&self.fonts[idx]);
            }
        }
        // Fallback: find the first embedded subset font that covers every char of `text`.
        self.fonts.iter().find(|f| covers_text(f))
    }
}

struct PdfFontUsageScan {
    chars_by_id: BTreeMap<FontResourceId, BTreeSet<char>>,
    chars_by_family: BTreeMap<String, BTreeSet<char>>,
    all_chars: BTreeSet<char>,
}

fn scan_pdf_text_usage(doc: &PaintDocument) -> PdfFontUsageScan {
    let mut scan = PdfFontUsageScan {
        chars_by_id: BTreeMap::new(),
        chars_by_family: BTreeMap::new(),
        all_chars: BTreeSet::new(),
    };
    for page in &doc.pages {
        for plane in PaintPlane::ALL {
            if let Some(layer) = page.tree.plane(plane) {
                scan_pdf_nodes(&layer.nodes, &mut scan);
            }
        }
    }
    scan
}

fn scan_pdf_nodes(nodes: &[LayerNode], scan: &mut PdfFontUsageScan) {
    for node in nodes {
        match node {
            LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
                scan_pdf_nodes(children, scan);
            }
            LayerNode::Transform { child, .. }
            | LayerNode::Clip { child, .. }
            | LayerNode::Opacity { child, .. } => {
                scan_pdf_nodes(std::slice::from_ref(child.as_ref()), scan);
            }
            LayerNode::Leaf { commands } => {
                for cmd in commands {
                    if let PaintCommand::DrawText {
                        text,
                        font_family,
                        font_resource_id,
                        decorations,
                        ..
                    } = cmd
                    {
                        let mut record = |s: &str| {
                            for ch in s.chars() {
                                scan.all_chars.insert(ch);
                                if let Some(fid) = font_resource_id {
                                    scan.chars_by_id.entry(*fid).or_default().insert(ch);
                                }
                                if !font_family.is_empty() {
                                    scan.chars_by_family
                                        .entry(font_family.clone())
                                        .or_default()
                                        .insert(ch);
                                }
                            }
                        };
                        record(text);
                        if let Some(ruby) = &decorations.ruby {
                            record(&ruby.sub_text);
                        }
                    }
                }
            }
        }
    }
}

fn sanitize_pdf_ps_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let ok = ch.is_ascii_graphic()
            && !matches!(
                ch,
                '(' | ')' | '<' | '>' | '[' | ']' | '{' | '}' | '/' | '%' | '#'
            );
        if ok {
            out.push(ch);
        } else if ch == ' ' {
            out.push('-');
        }
    }
    if out.is_empty() {
        "HwpSubsetFont".to_string()
    } else {
        out
    }
}

/// Build a compact ISO 32000-1 §9.7.4.3 `/W` width array from subsetted glyph widths in 1000-unit space.
fn build_pdf_width_array(widths_1000: &[u16], default_w: u16) -> String {
    let mut out = String::with_capacity(widths_1000.len() * 5);
    let n = widths_1000.len();
    let mut i = 0usize;
    while i < n {
        let w = widths_1000[i];
        if w == default_w {
            i += 1;
            continue;
        }
        // Check for a constant-width run of length >= 3 -> `c_first c_last w`.
        let mut run_end = i + 1;
        while run_end < n && widths_1000[run_end] == w {
            run_end += 1;
        }
        if run_end - i >= 3 {
            if !out.is_empty() {
                out.push(' ');
            }
            let _ = write!(out, "{} {} {}", i, run_end - 1, w);
            i = run_end;
        } else {
            // Collect contiguous non-default entries into `c_first [w1 w2 ...]`
            let start = i;
            let mut vals = Vec::new();
            while i < n && widths_1000[i] != default_w {
                let mut rep = i + 1;
                while rep < n && widths_1000[rep] == widths_1000[i] {
                    rep += 1;
                }
                if rep - i >= 3 && !vals.is_empty() {
                    break;
                }
                vals.push(widths_1000[i]);
                i += 1;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            let _ = write!(out, "{start} [");
            for (vi, vw) in vals.iter().enumerate() {
                if vi > 0 {
                    out.push(' ');
                }
                let _ = write!(out, "{vw}");
            }
            out.push(']');
        }
    }
    out
}

/// Format a Unicode scalar as uppercase UTF-16BE hex inside `<...>` (handling surrogate pairs for > U+FFFF).
fn format_unicode_utf16be_hex(cp: u32) -> String {
    if let Some(ch) = char::from_u32(cp) {
        let mut buf = [0u16; 2];
        let units = ch.encode_utf16(&mut buf);
        let mut s = String::with_capacity(2 + units.len() * 4);
        s.push('<');
        for u in units.iter() {
            let _ = write!(s, "{u:04X}");
        }
        s.push('>');
        s
    } else {
        "<FFFD>".to_string()
    }
}

/// Build an ISO 32000-1 §9.10.3 / Adobe TN #5411 `/ToUnicode` CMap stream.
///
/// Groups contiguous BMP mappings into `beginbfrange` blocks (max 100 entries/block,
/// never crossing a `0xXXFF -> 0x(XX+1)00` low-byte rollover) and emits isolated or non-BMP
/// surrogate-pair mappings into `beginbfchar` blocks (max 100 entries/block).
pub(crate) fn build_tounicode_cmap(unicode_to_new_gid: &BTreeMap<u32, u16>) -> String {
    // Invert deterministically to `new_gid -> smallest_unicode_scalar` (skipping GID 0 `.notdef`).
    let mut gid_to_cp: BTreeMap<u16, u32> = BTreeMap::new();
    for (&cp, &gid) in unicode_to_new_gid {
        if gid == 0 {
            continue;
        }
        gid_to_cp.entry(gid).or_insert(cp);
    }

    let entries: Vec<(u16, u32)> = gid_to_cp.into_iter().collect();
    let mut ranges: Vec<(u16, u16, u32)> = Vec::new();
    let mut chars: Vec<(u16, u32)> = Vec::new();

    let mut i = 0usize;
    while i < entries.len() {
        let (start_gid, start_cp) = entries[i];
        if start_cp > 0xFFFF {
            chars.push((start_gid, start_cp));
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < entries.len() {
            let (prev_gid, prev_cp) = entries[j - 1];
            let (cur_gid, cur_cp) = entries[j];
            // Never cross low-byte rollover (`0xXXFF -> 0x(XX+1)00`) on either GID or BMP codepoint!
            let same_gid_hi = (prev_gid >> 8) == (cur_gid >> 8);
            let same_cp_hi = (prev_cp >> 8) == (cur_cp >> 8);
            if cur_gid == prev_gid.saturating_add(1)
                && cur_cp == prev_cp.saturating_add(1)
                && cur_cp <= 0xFFFF
                && same_gid_hi
                && same_cp_hi
            {
                j += 1;
            } else {
                break;
            }
        }
        if j - i >= 2 {
            ranges.push((start_gid, entries[j - 1].0, start_cp));
        } else {
            chars.push((start_gid, start_cp));
        }
        i = j;
    }

    let mut cmap = String::with_capacity(512 + entries.len() * 18);
    cmap.push_str(
        "/CIDInit /ProcSet findresource begin\n\
         12 dict begin\n\
         begincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n\
         /CMapType 2 def\n\
         1 begincodespacerange\n\
         <0000> <FFFF>\n\
         endcodespacerange\n",
    );

    for chunk in ranges.chunks(100) {
        let _ = writeln!(cmap, "{} beginbfrange", chunk.len());
        for &(g0, g1, cp0) in chunk {
            let _ = writeln!(cmap, "<{g0:04X}> <{g1:04X}> <{cp0:04X}>");
        }
        cmap.push_str("endbfrange\n");
    }

    for chunk in chars.chunks(100) {
        let _ = writeln!(cmap, "{} beginbfchar", chunk.len());
        for &(gid, cp) in chunk {
            let hex = format_unicode_utf16be_hex(cp);
            let _ = writeln!(cmap, "<{gid:04X}> {hex}");
        }
        cmap.push_str("endbfchar\n");
    }

    cmap.push_str(
        "endcmap\n\
         CMapName currentdict /CMap defineresource pop\n\
         end\n\
         end\n",
    );
    cmap
}

#[allow(clippy::too_many_arguments)]
fn embed_ttf_subset_cid_font(
    ttf_data: &[u8],
    face_index: u32,
    bold: bool,
    italic: bool,
    chars: &[char],
    objects: &mut Vec<Vec<u8>>,
    compress_cmap: bool,
    resource_idx: usize,
) -> Option<PdfEmbeddedCidFont> {
    let subset = crate::renderer::font_subset::subset_ttf(ttf_data, face_index, chars).ok()?;

    let upem = f64::from(subset.units_per_em.max(1));
    let scale = 1000.0 / upem;
    let ps_name = sanitize_pdf_ps_name(&subset.postscript_name);

    // 1. FontFile2 stream (Flate-compressed compact subsetted TrueType binary)
    let uncomp_len = subset.ttf_bytes.len();
    let compressed_ttf = zlib_compress(&subset.ttf_bytes);
    let ff2_dict = format!(
        "<< /Filter /FlateDecode /Length {} /Length1 {} >>",
        compressed_ttf.len(),
        uncomp_len
    );
    let ff2_id = alloc_obj(objects, build_stream_object(&ff2_dict, &compressed_ttf));

    // 2. FontDescriptor dictionary (metrics scaled to 1000-unit PDF glyph space)
    let bbox = [
        (f64::from(subset.bbox[0]) * scale).round() as i32,
        (f64::from(subset.bbox[1]) * scale).round() as i32,
        (f64::from(subset.bbox[2]) * scale).round() as i32,
        (f64::from(subset.bbox[3]) * scale).round() as i32,
    ];
    let ascent = (f64::from(subset.ascender) * scale).round() as i32;
    let descent = (f64::from(subset.descender) * scale).round() as i32;
    let cap_height = ((f64::from(subset.ascender) * 0.78) * scale).round() as i32;
    let flags: u32 = if italic { 32 | 64 } else { 32 };
    let italic_angle = if italic { -12 } else { 0 };
    let stem_v = if bold { 120 } else { 80 };
    let fd_dict = format!(
        "<< /Type /FontDescriptor /FontName /{ps_name} /Flags {flags} /FontBBox [{} {} {} {}] /ItalicAngle {italic_angle} /Ascent {ascent} /Descent {descent} /CapHeight {cap_height} /StemV {stem_v} /FontFile2 {ff2_id} 0 R >>",
        bbox[0], bbox[1], bbox[2], bbox[3]
    );
    let fd_id = alloc_obj(objects, fd_dict.into_bytes());

    // 3. Extract exact horizontal advance widths from subsetted TTF and build /W array
    let glyph_count = usize::from(subset.glyph_count);
    let mut widths_1000 = vec![1000u16; glyph_count];
    if let Ok(parsed_face) = ttf_parser::Face::parse(&subset.ttf_bytes, 0) {
        for (gid, slot) in widths_1000.iter_mut().enumerate() {
            if let Some(adv) = parsed_face.glyph_hor_advance(ttf_parser::GlyphId(gid as u16)) {
                *slot = (f64::from(adv) * scale).round().clamp(0.0, 65535.0) as u16;
            }
        }
    }
    let default_w = widths_1000.first().copied().unwrap_or(1000);
    let w_array = build_pdf_width_array(&widths_1000, default_w);

    // 4. CIDFontType2 descendant font dictionary
    let cid_dict = if w_array.is_empty() {
        format!(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{ps_name} /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor {fd_id} 0 R /DW {default_w} /CIDToGIDMap /Identity >>"
        )
    } else {
        format!(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{ps_name} /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor {fd_id} 0 R /DW {default_w} /W [{w_array}] /CIDToGIDMap /Identity >>"
        )
    };
    let cid_id = alloc_obj(objects, cid_dict.into_bytes());

    // 5. /ToUnicode CMap stream
    let cmap_str = build_tounicode_cmap(&subset.unicode_to_new_gid);
    let cmap_id = if compress_cmap {
        let comp = zlib_compress(cmap_str.as_bytes());
        let dict = format!("<< /Filter /FlateDecode /Length {} >>", comp.len());
        alloc_obj(objects, build_stream_object(&dict, &comp))
    } else {
        let dict = format!("<< /Length {} >>", cmap_str.len());
        alloc_obj(objects, build_stream_object(&dict, cmap_str.as_bytes()))
    };

    // 6. Type0 root font dictionary
    let type0_dict = format!(
        "<< /Type /Font /Subtype /Type0 /BaseFont /{ps_name} /Encoding /Identity-H /DescendantFonts [{cid_id} 0 R] /ToUnicode {cmap_id} 0 R >>"
    );
    let type0_id = alloc_obj(objects, type0_dict.into_bytes());

    Some(PdfEmbeddedCidFont {
        type0_obj_id: type0_id,
        resource_name: format!("CF{}", resource_idx + 1),
        bold,
        italic,
        unicode_to_new_gid: subset.unicode_to_new_gid,
    })
}

fn build_document_subset_cid_fonts(
    doc: &PaintDocument,
    objects: &mut Vec<Vec<u8>>,
    compress_cmap: bool,
    font_env: &crate::renderer::font_env::FontEnvironment,
) -> PdfCidFontRegistry {
    let scan = scan_pdf_text_usage(doc);
    let mut reg = PdfCidFontRegistry::default();

    // 1. Explicitly attached PaintDocument font resources take priority.
    for font in doc.resources.fonts() {
        let mut chars: Vec<char> = if let Some(set) = scan.chars_by_id.get(&font.id) {
            set.iter().copied().collect()
        } else if let Some(set) = scan.chars_by_family.get(&font.family) {
            set.iter().copied().collect()
        } else {
            scan.all_chars.iter().copied().collect()
        };
        if chars.is_empty() {
            chars.push(' ');
        }
        let idx = reg.fonts.len();
        let Some(embedded) = embed_ttf_subset_cid_font(
            &font.data,
            0,
            font.bold,
            font.italic,
            &chars,
            objects,
            compress_cmap,
            idx,
        ) else {
            continue;
        };
        reg.fonts.push(embedded);
        reg.by_id.insert(font.id, idx);
        reg.by_style
            .entry((font.family.clone(), font.bold, font.italic))
            .or_insert(idx);
        reg.by_family.entry(font.family.clone()).or_insert(idx);
    }

    // 2. Automatically resolve remaining used font families through FontEnvironment
    //    (host-injected SharedFontDb first, then system catalog only when !isolated_mode)
    //    so Unicode/Hangul PDFs embed compact TrueType subsets with /ToUnicode by default.
    type ResolvedGroup = (std::sync::Arc<Vec<u8>>, u32, Vec<String>, BTreeSet<char>);
    let mut resolved_groups: BTreeMap<(usize, u32, [u8; 16]), ResolvedGroup> = BTreeMap::new();
    for (family, chars) in &scan.chars_by_family {
        if reg.by_family.contains_key(family) || chars.is_empty() {
            continue;
        }
        let Some((bytes, face_index, _metrics)) = font_env.resolve_font_bytes(family, false, false)
        else {
            continue;
        };
        let mut prefix = [0u8; 16];
        let copy_len = bytes.len().min(16);
        prefix[..copy_len].copy_from_slice(&bytes[..copy_len]);
        let key = (bytes.len(), face_index, prefix);
        let entry = resolved_groups
            .entry(key)
            .or_insert_with(|| (bytes, face_index, Vec::new(), BTreeSet::new()));
        entry.2.push(family.clone());
        entry.3.extend(chars.iter().copied());
    }
    if resolved_groups.is_empty() && reg.fonts.is_empty() && !scan.all_chars.is_empty() {
        let fallback_family = if scan.all_chars.iter().any(|c| !c.is_ascii()) {
            "함초롬바탕"
        } else {
            "Arial"
        };
        if let Some((bytes, face_index, _)) =
            font_env.resolve_font_bytes(fallback_family, false, false)
        {
            let mut prefix = [0u8; 16];
            let copy_len = bytes.len().min(16);
            prefix[..copy_len].copy_from_slice(&bytes[..copy_len]);
            resolved_groups.insert(
                (bytes.len(), face_index, prefix),
                (
                    bytes,
                    face_index,
                    vec![fallback_family.to_string()],
                    scan.all_chars.clone(),
                ),
            );
        }
    }

    for (_key, (bytes, face_index, families, char_set)) in resolved_groups {
        let mut chars: Vec<char> = char_set.into_iter().collect();
        if chars.is_empty() {
            chars.push(' ');
        }
        let idx = reg.fonts.len();
        let Some(embedded) = embed_ttf_subset_cid_font(
            &bytes,
            face_index,
            false,
            false,
            &chars,
            objects,
            compress_cmap,
            idx,
        ) else {
            continue;
        };
        reg.fonts.push(embedded);
        for fam in families {
            reg.by_style
                .entry((fam.clone(), false, false))
                .or_insert(idx);
            reg.by_family.entry(fam).or_insert(idx);
        }
    }

    reg
}

type PdfImageEffectKey = (u8, i8, i8, u8, bool);

struct PdfSharedResources {
    ext_gstates: BTreeMap<(u8, u8, u8), usize>,
    shadings: BTreeMap<String, usize>,
    patterns: BTreeMap<String, usize>,
    arena_images: BTreeMap<(ImageResourceId, PdfImageEffectKey), usize>,
    inline_images: BTreeMap<String, usize>,
}

#[derive(Default)]
struct PdfPageResources {
    cid_fonts: BTreeMap<String, usize>,
    ext_gstates: BTreeMap<String, usize>,
    ext_gstate_names: BTreeMap<usize, String>,
    shadings: BTreeMap<String, usize>,
    shading_names: BTreeMap<usize, String>,
    patterns: BTreeMap<String, usize>,
    pattern_names: BTreeMap<usize, String>,
    xobjects: BTreeMap<String, usize>,
    xobject_names: BTreeMap<usize, String>,
}

impl PdfPageResources {
    fn register_cid_font(&mut self, name: &str, obj_id: usize) {
        self.cid_fonts.entry(name.to_string()).or_insert(obj_id);
    }

    fn register_gstate(&mut self, obj_id: usize) -> String {
        if let Some(name) = self.ext_gstate_names.get(&obj_id) {
            return name.clone();
        }
        let name = format!("GS{}", self.ext_gstates.len() + 1);
        self.ext_gstates.insert(name.clone(), obj_id);
        self.ext_gstate_names.insert(obj_id, name.clone());
        name
    }

    fn register_shading(&mut self, obj_id: usize) -> String {
        if let Some(name) = self.shading_names.get(&obj_id) {
            return name.clone();
        }
        let name = format!("Sh{}", self.shadings.len() + 1);
        self.shadings.insert(name.clone(), obj_id);
        self.shading_names.insert(obj_id, name.clone());
        name
    }

    fn register_pattern(&mut self, obj_id: usize) -> String {
        if let Some(name) = self.pattern_names.get(&obj_id) {
            return name.clone();
        }
        let name = format!("P{}", self.patterns.len() + 1);
        self.patterns.insert(name.clone(), obj_id);
        self.pattern_names.insert(obj_id, name.clone());
        name
    }

    fn register_xobject(&mut self, obj_id: usize) -> String {
        if let Some(name) = self.xobject_names.get(&obj_id) {
            return name.clone();
        }
        let name = format!("Im{}", self.xobjects.len() + 1);
        self.xobjects.insert(name.clone(), obj_id);
        self.xobject_names.insert(obj_id, name.clone());
        name
    }
}

struct PdfV2Emitter<'a> {
    arena: &'a ResourceArena,
    options: &'a PdfRenderOptions,
    text_mode: PdfTextMode,
    cid_fonts: &'a PdfCidFontRegistry,
    profile: PaintProfile,
    page_h_pt: f64,
    objects: &'a mut Vec<Vec<u8>>,
    shared: &'a mut PdfSharedResources,
    page_res: &'a mut PdfPageResources,
    collected_links: &'a mut Vec<LinkAnnotation>,
    out: String,
    active_opacity: f32,
    active_blend: PaintBlendMode,
    opacity_stack: Vec<(f32, PaintBlendMode)>,
}

impl<'a> PdfV2Emitter<'a> {
    fn emit_scene_tree(&mut self, tree: &SceneLayerTree) {
        for plane in PaintPlane::ALL {
            if let Some(layer) = tree.plane(plane) {
                self.emit_nodes_sorted(&layer.nodes);
            }
        }
    }

    fn emit_nodes_sorted(&mut self, nodes: &[LayerNode]) {
        let needs_sort = nodes.windows(2).any(|w| w[0].z_order() > w[1].z_order());
        if !needs_sort {
            for node in nodes {
                self.emit_layer_node(node);
            }
        } else {
            let mut indexed: Vec<(usize, &LayerNode)> = nodes.iter().enumerate().collect();
            indexed.sort_by_key(|(idx, node)| (node.z_order(), *idx));
            for (_, node) in indexed {
                self.emit_layer_node(node);
            }
        }
    }

    fn emit_layer_node(&mut self, node: &LayerNode) {
        if self.profile == PaintProfile::Print && node.is_editor_only() {
            return;
        }
        match node {
            LayerNode::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                children,
                ..
            } => {
                let has_tf = transform.is_some_and(|m| !m.is_identity() && m.is_finite());
                let has_clip = clip.is_some();
                let has_op = (*opacity - 1.0).abs() > 1e-4 || *blend_mode != PaintBlendMode::Normal;

                if has_tf || has_clip || has_op {
                    self.out.push_str("q\n");
                }
                if let Some(m) = transform
                    && has_tf
                {
                    self.emit_css_transform_cm(m);
                }
                if let Some(shape) = clip {
                    self.emit_clip_shape(shape);
                }
                if has_op {
                    self.push_opacity_state(*opacity, *blend_mode);
                    self.apply_active_gstate(255, 255);
                }

                self.emit_nodes_sorted(children);

                if has_op {
                    self.pop_opacity_state();
                }
                if has_tf || has_clip || has_op {
                    self.out.push_str("Q\n");
                }
            }
            LayerNode::IsolationGroup {
                opacity,
                blend_mode,
                children,
                ..
            } => {
                self.out.push_str("q\n");
                self.push_opacity_state(*opacity, *blend_mode);
                self.apply_active_gstate(255, 255);
                self.emit_nodes_sorted(children);
                self.pop_opacity_state();
                self.out.push_str("Q\n");
            }
            LayerNode::Transform { matrix, child } => {
                if matrix.is_identity() || !matrix.is_finite() {
                    self.emit_layer_node(child);
                } else {
                    self.out.push_str("q\n");
                    self.emit_css_transform_cm(matrix);
                    self.emit_layer_node(child);
                    self.out.push_str("Q\n");
                }
            }
            LayerNode::Clip { shape, child } => {
                self.out.push_str("q\n");
                self.emit_clip_shape(shape);
                self.emit_layer_node(child);
                self.out.push_str("Q\n");
            }
            LayerNode::Opacity {
                opacity,
                blend_mode,
                child,
            } => {
                self.out.push_str("q\n");
                self.push_opacity_state(*opacity, *blend_mode);
                self.apply_active_gstate(255, 255);
                self.emit_layer_node(child);
                self.pop_opacity_state();
                self.out.push_str("Q\n");
            }
            LayerNode::Leaf { commands } => {
                self.emit_leaf_commands(commands);
            }
        }
    }

    fn emit_leaf_commands(&mut self, commands: &[PaintCommand]) {
        let mut q_depth = 0usize;
        let base_op_len = self.opacity_stack.len();

        for cmd in commands {
            match cmd {
                PaintCommand::Save => {
                    self.out.push_str("q\n");
                    q_depth += 1;
                }
                PaintCommand::Restore => {
                    if q_depth > 0 {
                        self.out.push_str("Q\n");
                        q_depth -= 1;
                    }
                }
                PaintCommand::ConcatTransform(m) => {
                    if !m.is_identity() && m.is_finite() {
                        self.emit_css_transform_cm(m);
                    }
                }
                PaintCommand::PushClip { shape } => {
                    self.out.push_str("q\n");
                    q_depth += 1;
                    self.emit_clip_shape(shape);
                }
                PaintCommand::PopClip => {
                    if q_depth > 0 {
                        self.out.push_str("Q\n");
                        q_depth -= 1;
                    }
                }
                PaintCommand::PushOpacity {
                    opacity,
                    blend_mode,
                    ..
                } => {
                    self.out.push_str("q\n");
                    q_depth += 1;
                    self.push_opacity_state(*opacity, *blend_mode);
                    self.apply_active_gstate(255, 255);
                }
                PaintCommand::PopOpacity => {
                    if self.opacity_stack.len() > base_op_len {
                        self.pop_opacity_state();
                    }
                    if q_depth > 0 {
                        self.out.push_str("Q\n");
                        q_depth -= 1;
                    }
                }
                _ => {
                    self.emit_draw_command(cmd);
                }
            }
        }

        while self.opacity_stack.len() > base_op_len {
            self.pop_opacity_state();
        }
        while q_depth > 0 {
            self.out.push_str("Q\n");
            q_depth -= 1;
        }
    }

    fn push_opacity_state(&mut self, opacity: f32, blend_mode: PaintBlendMode) {
        self.opacity_stack
            .push((self.active_opacity, self.active_blend));
        self.active_opacity = (self.active_opacity * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        if blend_mode != PaintBlendMode::Normal {
            self.active_blend = blend_mode;
        }
    }

    fn pop_opacity_state(&mut self) {
        if let Some((op, bm)) = self.opacity_stack.pop() {
            self.active_opacity = op;
            self.active_blend = bm;
        }
    }

    fn ensure_ext_gstate(&mut self, fill_a: u8, stroke_a: u8, blend: PaintBlendMode) -> String {
        let bm_tag = blend_mode_tag(blend);
        let key = (fill_a, stroke_a, bm_tag);
        let obj_id = if let Some(&id) = self.shared.ext_gstates.get(&key) {
            id
        } else {
            let mut dict = String::with_capacity(96);
            dict.push_str("<< /Type /ExtGState /ca ");
            write_f3(&mut dict, f64::from(fill_a) / 255.0);
            dict.push_str(" /CA ");
            write_f3(&mut dict, f64::from(stroke_a) / 255.0);
            if blend != PaintBlendMode::Normal {
                dict.push_str(" /BM /");
                dict.push_str(blend.pdf_name());
            }
            dict.push_str(" >>");
            let id = alloc_obj(self.objects, dict.into_bytes());
            self.shared.ext_gstates.insert(key, id);
            id
        };
        self.page_res.register_gstate(obj_id)
    }

    fn apply_active_gstate(&mut self, fill_alpha: u8, stroke_alpha: u8) -> bool {
        let eff_fill =
            ((f32::from(fill_alpha) * self.active_opacity).round()).clamp(0.0, 255.0) as u8;
        let eff_stroke =
            ((f32::from(stroke_alpha) * self.active_opacity).round()).clamp(0.0, 255.0) as u8;
        if eff_fill < 255 || eff_stroke < 255 || self.active_blend != PaintBlendMode::Normal {
            let gs = self.ensure_ext_gstate(eff_fill, eff_stroke, self.active_blend);
            self.out.push('/');
            self.out.push_str(&gs);
            self.out.push_str(" gs\n");
            true
        } else {
            false
        }
    }

    /// Conjugate a CSS-px Y-down [`Transform2D`] into PDF-pt Y-up CTM `cm` operator.
    fn emit_css_transform_cm(&mut self, m: &Transform2D) {
        let h = self.page_h_pt;
        let a_p = m.a;
        let b_p = -m.b;
        let c_p = -m.c;
        let d_p = m.d;
        let e_p = m.c * h + PX_TO_PT * m.e;
        let f_p = h * (1.0 - m.d) - PX_TO_PT * m.f;
        write_f4(&mut self.out, a_p);
        self.out.push(' ');
        write_f4(&mut self.out, b_p);
        self.out.push(' ');
        write_f4(&mut self.out, c_p);
        self.out.push(' ');
        write_f4(&mut self.out, d_p);
        self.out.push(' ');
        write_f2(&mut self.out, e_p);
        self.out.push(' ');
        write_f2(&mut self.out, f_p);
        self.out.push_str(" cm\n");
    }

    fn emit_clip_shape(&mut self, shape: &ClipShape) {
        match shape {
            ClipShape::Rect(r) => {
                let rx = r.x * PX_TO_PT;
                let rw = r.width.max(0.0) * PX_TO_PT;
                let rh = r.height.max(0.0) * PX_TO_PT;
                let ry = self.page_h_pt - r.y * PX_TO_PT - rh;
                write_f2(&mut self.out, rx);
                self.out.push(' ');
                write_f2(&mut self.out, ry);
                self.out.push(' ');
                write_f2(&mut self.out, rw);
                self.out.push(' ');
                write_f2(&mut self.out, rh);
                self.out.push_str(" re W n\n");
            }
            ClipShape::RoundedRect { .. } => {
                let vp = shape.to_vector_path();
                write_vector_path_pdf(&mut self.out, &vp, self.page_h_pt);
                self.out.push_str("W n\n");
            }
            ClipShape::VectorPath { path, fill_rule } => {
                if !path.is_empty() {
                    write_vector_path_pdf(&mut self.out, path, self.page_h_pt);
                    match fill_rule {
                        PaintFillRule::NonZero => self.out.push_str("W n\n"),
                        PaintFillRule::EvenOdd => self.out.push_str("W* n\n"),
                    }
                }
            }
        }
    }

    fn ensure_gradient_function(&mut self, stops: &[PaintGradientStop]) -> usize {
        let mut ordered = stops.to_vec();
        ordered.sort_by(|a, b| a.offset.total_cmp(&b.offset));
        if ordered.is_empty() {
            return alloc_obj(
                self.objects,
                b"<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0] /C1 [0 0 0] /N 1 >>".to_vec(),
            );
        }
        if ordered.len() == 1 {
            let mut f = String::with_capacity(96);
            f.push_str("<< /FunctionType 2 /Domain [0 1] /C0 [");
            write_paint_pdf_rgb(&mut f, ordered[0].color);
            f.push_str("] /C1 [");
            write_paint_pdf_rgb(&mut f, ordered[0].color);
            f.push_str("] /N 1 >>");
            return alloc_obj(self.objects, f.into_bytes());
        }

        // Normalize stops so domain strictly starts at 0.0 and ends at 1.0.
        let mut norm: Vec<(f64, PaintColor)> = Vec::with_capacity(ordered.len() + 2);
        if ordered[0].offset > 1e-4 {
            norm.push((0.0, ordered[0].color));
        }
        for s in &ordered {
            norm.push((s.offset.clamp(0.0, 1.0), s.color));
        }
        if let Some(&(t, last_col)) = norm.last()
            && t < 1.0 - 1e-4
        {
            norm.push((1.0, last_col));
        }

        if norm.len() == 2 {
            let mut f = String::with_capacity(96);
            f.push_str("<< /FunctionType 2 /Domain [0 1] /C0 [");
            write_paint_pdf_rgb(&mut f, norm[0].1);
            f.push_str("] /C1 [");
            write_paint_pdf_rgb(&mut f, norm[1].1);
            f.push_str("] /N 1 >>");
            return alloc_obj(self.objects, f.into_bytes());
        }

        let mut sub_fns: Vec<usize> = Vec::with_capacity(norm.len() - 1);
        let mut bounds: Vec<f64> = Vec::with_capacity(norm.len().saturating_sub(2));
        for (idx, win) in norm.windows(2).enumerate() {
            let (_, c0) = win[0];
            let (t1, c1) = win[1];
            let mut sub = String::with_capacity(96);
            sub.push_str("<< /FunctionType 2 /Domain [0 1] /C0 [");
            write_paint_pdf_rgb(&mut sub, c0);
            sub.push_str("] /C1 [");
            write_paint_pdf_rgb(&mut sub, c1);
            sub.push_str("] /N 1 >>");
            sub_fns.push(alloc_obj(self.objects, sub.into_bytes()));
            if idx + 2 < norm.len() {
                bounds.push(t1);
            }
        }

        let mut stitch = String::with_capacity(128 + sub_fns.len() * 14);
        stitch.push_str("<< /FunctionType 3 /Domain [0 1] /Functions [");
        for (i, fid) in sub_fns.iter().enumerate() {
            if i > 0 {
                stitch.push(' ');
            }
            let _ = write!(stitch, "{fid} 0 R");
        }
        stitch.push_str("] /Bounds [");
        for (i, b) in bounds.iter().enumerate() {
            if i > 0 {
                stitch.push(' ');
            }
            write_f4(&mut stitch, *b);
        }
        stitch.push_str("] /Encode [");
        for i in 0..sub_fns.len() {
            if i > 0 {
                stitch.push(' ');
            }
            stitch.push_str("0 1");
        }
        stitch.push_str("] >>");
        alloc_obj(self.objects, stitch.into_bytes())
    }

    fn ensure_linear_shading(
        &mut self,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        stops: &[PaintGradientStop],
    ) -> String {
        let px0 = x0 * PX_TO_PT;
        let py0 = self.page_h_pt - y0 * PX_TO_PT;
        let px1 = x1 * PX_TO_PT;
        let py1 = self.page_h_pt - y1 * PX_TO_PT;

        let mut key = String::with_capacity(96);
        key.push_str("SH2:");
        write_f2(&mut key, px0);
        key.push(',');
        write_f2(&mut key, py0);
        key.push(',');
        write_f2(&mut key, px1);
        key.push(',');
        write_f2(&mut key, py1);
        append_pdf_stops_key(&mut key, stops);

        let obj_id = if let Some(&id) = self.shared.shadings.get(&key) {
            id
        } else {
            let fn_id = self.ensure_gradient_function(stops);
            let mut sh = String::with_capacity(160);
            sh.push_str("<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [");
            write_f2(&mut sh, px0);
            sh.push(' ');
            write_f2(&mut sh, py0);
            sh.push(' ');
            write_f2(&mut sh, px1);
            sh.push(' ');
            write_f2(&mut sh, py1);
            let _ = write!(sh, "] /Extend [true true] /Function {fn_id} 0 R >>");
            let id = alloc_obj(self.objects, sh.into_bytes());
            self.shared.shadings.insert(key, id);
            id
        };
        self.page_res.register_shading(obj_id)
    }

    fn ensure_radial_shading(
        &mut self,
        cx: f64,
        cy: f64,
        r: f64,
        fx: f64,
        fy: f64,
        stops: &[PaintGradientStop],
    ) -> String {
        let pcx = cx * PX_TO_PT;
        let pcy = self.page_h_pt - cy * PX_TO_PT;
        let pfx = fx * PX_TO_PT;
        let pfy = self.page_h_pt - fy * PX_TO_PT;
        let pr = (r * PX_TO_PT).max(0.01);

        let mut key = String::with_capacity(96);
        key.push_str("SH3:");
        write_f2(&mut key, pfx);
        key.push(',');
        write_f2(&mut key, pfy);
        key.push(',');
        write_f2(&mut key, pcx);
        key.push(',');
        write_f2(&mut key, pcy);
        key.push(',');
        write_f2(&mut key, pr);
        append_pdf_stops_key(&mut key, stops);

        let obj_id = if let Some(&id) = self.shared.shadings.get(&key) {
            id
        } else {
            let fn_id = self.ensure_gradient_function(stops);
            let mut sh = String::with_capacity(176);
            sh.push_str("<< /ShadingType 3 /ColorSpace /DeviceRGB /Coords [");
            write_f2(&mut sh, pfx);
            sh.push(' ');
            write_f2(&mut sh, pfy);
            sh.push_str(" 0.00 ");
            write_f2(&mut sh, pcx);
            sh.push(' ');
            write_f2(&mut sh, pcy);
            sh.push(' ');
            write_f2(&mut sh, pr);
            let _ = write!(sh, "] /Extend [true true] /Function {fn_id} 0 R >>");
            let id = alloc_obj(self.objects, sh.into_bytes());
            self.shared.shadings.insert(key, id);
            id
        };
        self.page_res.register_shading(obj_id)
    }

    fn ensure_hatch_pattern(
        &mut self,
        kind: HatchStyle,
        fg: PaintColor,
        bg: Option<PaintColor>,
        spacing_pt: f64,
        line_width_pt: f64,
    ) -> String {
        let pitch = spacing_pt.clamp(2.0, 200.0);
        let lw = line_width_pt.clamp(0.25, pitch * 0.5);
        let mut key = String::with_capacity(64);
        let _ = write!(key, "PAT:{kind:?}:{:02X}{:02X}{:02X}:", fg.r, fg.g, fg.b);
        if let Some(b) = bg {
            let _ = write!(key, "{:02X}{:02X}{:02X}:", b.r, b.g, b.b);
        } else {
            key.push_str("none:");
        }
        write_f2(&mut key, pitch);
        key.push(':');
        write_f2(&mut key, lw);

        let obj_id = if let Some(&id) = self.shared.patterns.get(&key) {
            id
        } else {
            let half = pitch * 0.5;
            let mut pstream = String::with_capacity(192);
            if let Some(bg_col) = bg {
                write_paint_pdf_rgb(&mut pstream, bg_col);
                pstream.push_str(" rg 0 0 ");
                write_f2(&mut pstream, pitch);
                pstream.push(' ');
                write_f2(&mut pstream, pitch);
                pstream.push_str(" re f\n");
            }
            write_paint_pdf_rgb(&mut pstream, fg);
            pstream.push_str(" RG ");
            write_f2(&mut pstream, lw);
            pstream.push_str(" w ");
            let mut seg = |x1: f64, y1: f64, x2: f64, y2: f64| {
                write_f2(&mut pstream, x1);
                pstream.push(' ');
                write_f2(&mut pstream, y1);
                pstream.push_str(" m ");
                write_f2(&mut pstream, x2);
                pstream.push(' ');
                write_f2(&mut pstream, y2);
                pstream.push_str(" l ");
            };
            match kind {
                HatchStyle::Horizontal => seg(0.0, half, pitch, half),
                HatchStyle::Vertical => seg(half, 0.0, half, pitch),
                // PDF Y-up: Hancom Slash ＼ goes (0, pitch) -> (pitch, 0); BackSlash ／ goes (0, 0) -> (pitch, pitch)
                HatchStyle::Slash => seg(0.0, pitch, pitch, 0.0),
                HatchStyle::BackSlash => seg(0.0, 0.0, pitch, pitch),
                HatchStyle::Cross => {
                    seg(0.0, half, pitch, half);
                    seg(half, 0.0, half, pitch);
                }
                HatchStyle::CrossDiagonal => {
                    seg(0.0, pitch, pitch, 0.0);
                    seg(0.0, 0.0, pitch, pitch);
                }
            }
            pstream.push_str("S\n");

            let mut pdict = String::with_capacity(160);
            pdict.push_str(
                "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 ",
            );
            write_f2(&mut pdict, pitch);
            pdict.push(' ');
            write_f2(&mut pdict, pitch);
            pdict.push_str("] /XStep ");
            write_f2(&mut pdict, pitch);
            pdict.push_str(" /YStep ");
            write_f2(&mut pdict, pitch);
            let _ = write!(pdict, " /Resources << >> /Length {} >>", pstream.len());
            let id = alloc_obj(
                self.objects,
                build_stream_object(&pdict, pstream.as_bytes()),
            );
            self.shared.patterns.insert(key, id);
            id
        };
        self.page_res.register_pattern(obj_id)
    }

    fn ensure_arena_image_xobject(
        &mut self,
        id: ImageResourceId,
        effect: ImageEffectSpec,
    ) -> Option<String> {
        let kind_tag = match effect.kind {
            ImageEffectKind::RealPic => 0u8,
            ImageEffectKind::GrayScale => 1,
            ImageEffectKind::BlackWhite => 2,
            ImageEffectKind::Pattern8x8 => 3,
        };
        let eff_key = (
            kind_tag,
            effect.brightness,
            effect.contrast,
            effect.alpha,
            effect.watermark,
        );
        let cache_key = (id, eff_key);
        let obj_id = if let Some(&existing) = self.shared.arena_images.get(&cache_key) {
            existing
        } else {
            let img = self.arena.get_image(id)?;
            let mut decoded = decode_png_rgb_alpha(&img.data)?;
            let px_count = u64::from(decoded.width).saturating_mul(u64::from(decoded.height));
            if px_count > self.options.max_image_pixels {
                return None;
            }
            apply_image_effect_decoded(&mut decoded, effect);
            let allocated = alloc_decoded_image_xobject(self.objects, &decoded);
            self.shared.arena_images.insert(cache_key, allocated);
            allocated
        };
        Some(self.page_res.register_xobject(obj_id))
    }

    fn ensure_inline_image_xobject(&mut self, data_base64: &str) -> Option<String> {
        let obj_id = if let Some(&existing) = self.shared.inline_images.get(data_base64) {
            existing
        } else {
            let raw = base64::engine::general_purpose::STANDARD
                .decode(data_base64.trim())
                .ok()?;
            let decoded = decode_png_rgb_alpha(&raw)?;
            let px_count = u64::from(decoded.width).saturating_mul(u64::from(decoded.height));
            if px_count > self.options.max_image_pixels {
                return None;
            }
            let allocated = alloc_decoded_image_xobject(self.objects, &decoded);
            self.shared
                .inline_images
                .insert(data_base64.to_string(), allocated);
            allocated
        };
        Some(self.page_res.register_xobject(obj_id))
    }

    fn emit_stroke_style_ops(&mut self, stroke: &StrokeStyle, color: PaintColor) {
        let lw = (stroke.width * PX_TO_PT).max(0.1);
        write_paint_pdf_rgb(&mut self.out, color);
        self.out.push_str(" RG ");
        write_f2(&mut self.out, lw);
        self.out.push_str(" w ");
        let cap_code = match stroke.cap {
            PaintLineCap::Butt => 0,
            PaintLineCap::Round => 1,
            PaintLineCap::Square => 2,
        };
        let join_code = match stroke.join {
            PaintLineJoin::Miter => 0,
            PaintLineJoin::Round => 1,
            PaintLineJoin::Bevel => 2,
        };
        let _ = write!(self.out, "{cap_code} J {join_code} j ");
        if stroke.join == PaintLineJoin::Miter && (stroke.miter_limit - 10.0).abs() > 1e-3 {
            write_f2(&mut self.out, stroke.miter_limit.max(1.0));
            self.out.push_str(" M ");
        }
        if !stroke.dash_array.is_empty() {
            self.out.push('[');
            for (i, &d) in stroke.dash_array.iter().enumerate() {
                if i > 0 {
                    self.out.push(' ');
                }
                write_f2(&mut self.out, (d * PX_TO_PT).max(0.0));
            }
            self.out.push_str("] ");
            write_f2(&mut self.out, stroke.dash_offset * PX_TO_PT);
            self.out.push_str(" d ");
        } else {
            self.out.push_str("[] 0 d ");
        }
    }

    fn emit_fill_path_with_brush(
        &mut self,
        path: &VectorPath,
        fill_rule: PaintFillRule,
        brush: &PaintBrush,
        bbox: RectPx,
    ) {
        if path.is_empty() {
            return;
        }
        let fill_op = match fill_rule {
            PaintFillRule::NonZero => "f\n",
            PaintFillRule::EvenOdd => "f*\n",
        };
        let clip_op = match fill_rule {
            PaintFillRule::NonZero => "W n\n",
            PaintFillRule::EvenOdd => "W* n\n",
        };

        match brush {
            PaintBrush::Solid(c) => {
                let needs_q = c.a < 255;
                if needs_q {
                    self.out.push_str("q\n");
                    self.apply_active_gstate(c.a, 255);
                }
                write_paint_pdf_rgb(&mut self.out, *c);
                self.out.push_str(" rg ");
                write_vector_path_pdf(&mut self.out, path, self.page_h_pt);
                self.out.push_str(fill_op);
                if needs_q {
                    self.out.push_str("Q\n");
                }
            }
            PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                ..
            } => {
                if stops.is_empty() {
                    return;
                }
                let sh = self.ensure_linear_shading(*x0, *y0, *x1, *y1, stops);
                self.out.push_str("q ");
                write_vector_path_pdf(&mut self.out, path, self.page_h_pt);
                self.out.push_str(clip_op);
                self.out.push('/');
                self.out.push_str(&sh);
                self.out.push_str(" sh\nQ\n");
            }
            PaintBrush::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                stops,
                ..
            } => {
                if stops.is_empty() {
                    return;
                }
                let sh = self.ensure_radial_shading(*cx, *cy, *r, *fx, *fy, stops);
                self.out.push_str("q ");
                write_vector_path_pdf(&mut self.out, path, self.page_h_pt);
                self.out.push_str(clip_op);
                self.out.push('/');
                self.out.push_str(&sh);
                self.out.push_str(" sh\nQ\n");
            }
            PaintBrush::ConicalGradient { stops, .. }
            | PaintBrush::SquareGradient { stops, .. } => {
                let mid = crate::paint::sample_gradient_stops(stops, 0.5);
                write_paint_pdf_rgb(&mut self.out, mid);
                self.out.push_str(" rg ");
                write_vector_path_pdf(&mut self.out, path, self.page_h_pt);
                self.out.push_str(fill_op);
            }
            PaintBrush::HatchPattern {
                kind,
                fg,
                bg,
                spacing_pt,
                line_width_pt,
            } => {
                let pat = self.ensure_hatch_pattern(*kind, *fg, *bg, *spacing_pt, *line_width_pt);
                self.out.push_str("q /Pattern cs /");
                self.out.push_str(&pat);
                self.out.push_str(" scn ");
                write_vector_path_pdf(&mut self.out, path, self.page_h_pt);
                self.out.push_str(fill_op);
                self.out.push_str("Q\n");
            }
            PaintBrush::ImagePattern {
                resource_id,
                opacity,
                ..
            } => {
                if let Some(im) =
                    self.ensure_arena_image_xobject(*resource_id, ImageEffectSpec::default())
                {
                    let rx = bbox.x * PX_TO_PT;
                    let rw = bbox.width.max(0.0) * PX_TO_PT;
                    let rh = bbox.height.max(0.0) * PX_TO_PT;
                    let ry = self.page_h_pt - bbox.y * PX_TO_PT - rh;
                    self.out.push_str("q ");
                    write_vector_path_pdf(&mut self.out, path, self.page_h_pt);
                    self.out.push_str(clip_op);
                    let op_a = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
                    if op_a < 255 {
                        self.apply_active_gstate(op_a, 255);
                    }
                    write_f2(&mut self.out, rw);
                    self.out.push_str(" 0 0 ");
                    write_f2(&mut self.out, rh);
                    self.out.push(' ');
                    write_f2(&mut self.out, rx);
                    self.out.push(' ');
                    write_f2(&mut self.out, ry);
                    self.out.push_str(" cm /");
                    self.out.push_str(&im);
                    self.out.push_str(" Do\nQ\n");
                }
            }
        }
    }

    fn emit_stroke_path(&mut self, path: &VectorPath, stroke: &StrokeStyle, color: PaintColor) {
        if path.is_empty() || stroke.width <= 0.0 || !stroke.width.is_finite() {
            return;
        }
        self.out.push_str("q ");
        if color.a < 255 {
            self.apply_active_gstate(255, color.a);
        }
        self.emit_stroke_style_ops(stroke, color);
        write_vector_path_pdf(&mut self.out, path, self.page_h_pt);
        self.out.push_str("S\nQ\n");
    }

    fn emit_draw_command(&mut self, cmd: &PaintCommand) {
        match cmd {
            PaintCommand::FillRect { rect, brush } => {
                if rect.width <= 0.0 || rect.height <= 0.0 {
                    return;
                }
                let path = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
                self.emit_fill_path_with_brush(&path, PaintFillRule::NonZero, brush, *rect);
            }
            PaintCommand::StrokeRect {
                rect,
                stroke,
                color,
            } => {
                let path = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
                self.emit_stroke_path(&path, stroke, *color);
            }
            PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke,
                color,
                border_style,
            } => {
                if matches!(border_style, BorderLineStyle::None | BorderLineStyle::Solid) {
                    if *border_style == BorderLineStyle::None && stroke.width <= 0.0 {
                        return;
                    }
                    let mut p = VectorPath::with_capacity(2);
                    p.move_to(*x1, *y1).line_to(*x2, *y2);
                    self.emit_stroke_path(&p, stroke, *color);
                } else {
                    let plan =
                        border_style.resolve_stroke_plan(*x1, *y1, *x2, *y2, stroke.width, *color);
                    for pass in &plan.strokes {
                        match &pass.geometry {
                            StrokeGeometry::Line { x1, y1, x2, y2 } => {
                                let mut p = VectorPath::with_capacity(2);
                                p.move_to(*x1, *y1).line_to(*x2, *y2);
                                self.emit_stroke_path(&p, &pass.style, pass.color);
                            }
                            StrokeGeometry::Path(p) => {
                                self.emit_stroke_path(p, &pass.style, pass.color);
                            }
                        }
                    }
                }
            }
            PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            } => {
                let vp = VectorPath::from_ellipse(*cx, *cy, *rx, *ry);
                let bbox = RectPx {
                    x: cx - rx,
                    y: cy - ry,
                    width: rx * 2.0,
                    height: ry * 2.0,
                };
                if let Some(brush) = fill {
                    self.emit_fill_path_with_brush(&vp, PaintFillRule::NonZero, brush, bbox);
                }
                if let Some((st, col)) = stroke {
                    self.emit_stroke_path(&vp, st, *col);
                }
            }
            PaintCommand::FillPath {
                path,
                fill_rule,
                brush,
            } => {
                let bbox = path.bounding_box().unwrap_or(RectPx {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                });
                self.emit_fill_path_with_brush(path, *fill_rule, brush, bbox);
            }
            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } => {
                self.emit_stroke_path(path, stroke, *color);
            }
            PaintCommand::DrawImage {
                rect,
                resource_id,
                source_crop,
                opacity,
                effect,
            } => {
                if let Some(im) = self.ensure_arena_image_xobject(*resource_id, *effect) {
                    let rx = rect.x * PX_TO_PT;
                    let rw = rect.width.max(0.0) * PX_TO_PT;
                    let rh = rect.height.max(0.0) * PX_TO_PT;
                    let ry = self.page_h_pt - rect.y * PX_TO_PT - rh;
                    self.out.push_str("q ");
                    let eff_a = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
                    if eff_a < 255 {
                        self.apply_active_gstate(eff_a, 255);
                    }
                    if let Some(crop) = source_crop
                        && crop.width > 1e-6
                        && crop.height > 1e-6
                    {
                        write_f2(&mut self.out, rx);
                        self.out.push(' ');
                        write_f2(&mut self.out, ry);
                        self.out.push(' ');
                        write_f2(&mut self.out, rw);
                        self.out.push(' ');
                        write_f2(&mut self.out, rh);
                        self.out.push_str(" re W n ");
                    }
                    write_f2(&mut self.out, rw);
                    self.out.push_str(" 0 0 ");
                    write_f2(&mut self.out, rh);
                    self.out.push(' ');
                    write_f2(&mut self.out, rx);
                    self.out.push(' ');
                    write_f2(&mut self.out, ry);
                    self.out.push_str(" cm /");
                    self.out.push_str(&im);
                    self.out.push_str(" Do Q\n");
                }
            }
            PaintCommand::DrawInlineImage {
                rect,
                data_base64,
                opacity,
                ..
            } => {
                if let Some(im) = self.ensure_inline_image_xobject(data_base64) {
                    let rx = rect.x * PX_TO_PT;
                    let rw = rect.width.max(0.0) * PX_TO_PT;
                    let rh = rect.height.max(0.0) * PX_TO_PT;
                    let ry = self.page_h_pt - rect.y * PX_TO_PT - rh;
                    self.out.push_str("q ");
                    let eff_a = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
                    if eff_a < 255 {
                        self.apply_active_gstate(eff_a, 255);
                    }
                    write_f2(&mut self.out, rw);
                    self.out.push_str(" 0 0 ");
                    write_f2(&mut self.out, rh);
                    self.out.push(' ');
                    write_f2(&mut self.out, rx);
                    self.out.push(' ');
                    write_f2(&mut self.out, ry);
                    self.out.push_str(" cm /");
                    self.out.push_str(&im);
                    self.out.push_str(" Do Q\n");
                }
            }
            PaintCommand::DrawText {
                x,
                y,
                text,
                font_family,
                font_resource_id,
                font_size_px,
                bold,
                italic,
                color,
                width_px,
                ratio_percent,
                spacing_percent,
                decorations,
                editor_only,
                ..
            } => {
                if *editor_only && self.profile == PaintProfile::Print {
                    return;
                }
                self.emit_v2_pdf_text(
                    *x,
                    *y,
                    text,
                    font_family,
                    *font_resource_id,
                    *font_size_px,
                    *bold,
                    *italic,
                    *color,
                    *width_px,
                    *ratio_percent,
                    *spacing_percent,
                    decorations,
                );
            }
            PaintCommand::DrawGlyphOutline {
                x,
                y,
                path,
                fill,
                stroke,
            } => {
                let shifted = if x.abs() > 1e-6 || y.abs() > 1e-6 {
                    path.transform(&Transform2D::translate(*x, *y))
                } else {
                    path.clone()
                };
                if let Some(fc) = fill {
                    let bbox = shifted.bounding_box().unwrap_or(RectPx {
                        x: *x,
                        y: *y,
                        width: 1.0,
                        height: 1.0,
                    });
                    self.emit_fill_path_with_brush(
                        &shifted,
                        PaintFillRule::NonZero,
                        &PaintBrush::Solid(*fc),
                        bbox,
                    );
                }
                if let Some((st, sc)) = stroke {
                    self.emit_stroke_path(&shifted, st, *sc);
                }
            }
            PaintCommand::TabLeader {
                x1,
                x2,
                baseline_y,
                style,
                color,
                font_size_px,
            } => {
                if *style == BorderLineStyle::None || (x2 - x1).abs() <= 0.1 {
                    return;
                }
                let ly = baseline_y - font_size_px * 0.12;
                let lw = (font_size_px * 0.06).clamp(0.5, 1.8);
                self.emit_draw_command(&PaintCommand::StrokeLine {
                    x1: *x1,
                    y1: ly,
                    x2: *x2,
                    y2: ly,
                    stroke: StrokeStyle::solid(lw),
                    color: *color,
                    border_style: *style,
                });
            }
            PaintCommand::Annotation(link) => {
                if !self.collected_links.contains(link) {
                    self.collected_links.push(link.clone());
                }
            }
            PaintCommand::TextControlMark { .. }
            | PaintCommand::DebugBox { .. }
            | PaintCommand::Save
            | PaintCommand::Restore
            | PaintCommand::ConcatTransform(_)
            | PaintCommand::PushClip { .. }
            | PaintCommand::PopClip
            | PaintCommand::PushOpacity { .. }
            | PaintCommand::PopOpacity => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_v2_pdf_text(
        &mut self,
        x: f64,
        y: f64,
        text: &str,
        font_family: &str,
        font_resource_id: Option<FontResourceId>,
        font_size_px: f64,
        bold: bool,
        italic: bool,
        color: PaintColor,
        width_px: f64,
        ratio_percent: u16,
        spacing_percent: i16,
        decorations: &TextDecorations,
    ) {
        let has_rot = decorations
            .rotated
            .is_some_and(|r| r.angle_deg.abs() > 1e-6 && r.angle_deg.is_finite());
        if has_rot && let Some(rot) = decorations.rotated {
            self.out.push_str("q\n");
            let m =
                Transform2D::rotate_around(rot.angle_deg.to_radians(), rot.pivot_x, rot.pivot_y);
            self.emit_css_transform_cm(&m);
        }

        // 1. Shade color background rect
        if let Some(shade) = decorations.shade_color {
            let ascent = font_size_px * 0.85;
            let descent = font_size_px * 0.22;
            let rect = RectPx {
                x,
                y: y - ascent,
                width: width_px.max(0.0),
                height: ascent + descent,
            };
            let vp = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
            self.emit_fill_path_with_brush(
                &vp,
                PaintFillRule::NonZero,
                &PaintBrush::Solid(shade),
                rect,
            );
        }

        // 2. Shadow
        if let Some(shadow) = decorations.shadow {
            match shadow.kind {
                TextShadowKind::None => {}
                TextShadowKind::Drop => {
                    self.emit_v2_pdf_text_pass(
                        x + shadow.offset_x_px,
                        y + shadow.offset_y_px,
                        text,
                        font_family,
                        font_resource_id,
                        font_size_px,
                        bold,
                        italic,
                        Some(shadow.color),
                        None,
                        ratio_percent,
                        spacing_percent,
                        false,
                    );
                }
                TextShadowKind::Continuous => {
                    let steps = ((shadow.offset_x_px.hypot(shadow.offset_y_px)).ceil() as usize)
                        .clamp(2, 8);
                    for s in (1..=steps).rev() {
                        let t = (s as f64) / (steps as f64);
                        self.emit_v2_pdf_text_pass(
                            x + shadow.offset_x_px * t,
                            y + shadow.offset_y_px * t,
                            text,
                            font_family,
                            font_resource_id,
                            font_size_px,
                            bold,
                            italic,
                            Some(shadow.color),
                            None,
                            ratio_percent,
                            spacing_percent,
                            false,
                        );
                    }
                }
            }
        }

        // 3. Emboss / Engrave
        match decorations.emboss {
            EmbossMode::None => {}
            EmbossMode::Emboss => {
                let off = (font_size_px * 0.045).clamp(0.4, 1.2);
                self.emit_v2_pdf_text_pass(
                    x - off,
                    y - off,
                    text,
                    font_family,
                    font_resource_id,
                    font_size_px,
                    bold,
                    italic,
                    Some(color.lighten(0.75)),
                    None,
                    ratio_percent,
                    spacing_percent,
                    false,
                );
                self.emit_v2_pdf_text_pass(
                    x + off,
                    y + off,
                    text,
                    font_family,
                    font_resource_id,
                    font_size_px,
                    bold,
                    italic,
                    Some(color.darken(0.55)),
                    None,
                    ratio_percent,
                    spacing_percent,
                    false,
                );
            }
            EmbossMode::Engrave => {
                let off = (font_size_px * 0.045).clamp(0.4, 1.2);
                self.emit_v2_pdf_text_pass(
                    x - off,
                    y - off,
                    text,
                    font_family,
                    font_resource_id,
                    font_size_px,
                    bold,
                    italic,
                    Some(color.darken(0.55)),
                    None,
                    ratio_percent,
                    spacing_percent,
                    false,
                );
                self.emit_v2_pdf_text_pass(
                    x + off,
                    y + off,
                    text,
                    font_family,
                    font_resource_id,
                    font_size_px,
                    bold,
                    italic,
                    Some(color.lighten(0.75)),
                    None,
                    ratio_percent,
                    spacing_percent,
                    false,
                );
            }
        }

        // 4. Primary text or outlined text
        let outline_stroke = if decorations.outline != TextOutlineStyle::None {
            let q = (font_size_px * 0.045).clamp(0.4, 1.5);
            let st = match decorations.outline {
                TextOutlineStyle::None | TextOutlineStyle::Solid => StrokeStyle::solid(q),
                TextOutlineStyle::ThickSolid => StrokeStyle::solid(q * 1.9),
                TextOutlineStyle::Dotted => StrokeStyle::dashed(q, vec![q, q * 1.5]),
                TextOutlineStyle::Dashed => StrokeStyle::dashed(q, vec![q * 3.0, q * 2.0]),
                TextOutlineStyle::DashDot => {
                    StrokeStyle::dashed(q, vec![q * 3.5, q * 1.5, q, q * 1.5])
                }
                TextOutlineStyle::DashDotDot => {
                    StrokeStyle::dashed(q, vec![q * 3.5, q * 1.2, q, q * 1.2, q, q * 1.2])
                }
            };
            Some((st, decorations.outline_color.unwrap_or(color)))
        } else {
            None
        };
        let fill_col = if outline_stroke.is_some() {
            None
        } else {
            Some(color)
        };
        self.emit_v2_pdf_text_pass(
            x,
            y,
            text,
            font_family,
            font_resource_id,
            font_size_px,
            bold,
            italic,
            fill_col,
            outline_stroke.as_ref(),
            ratio_percent,
            spacing_percent,
            true,
        );

        // 5. Underline, Overline, Strikeout
        let deco_lw = (font_size_px * 0.065).clamp(0.6, 2.2);
        if let Some(ul) = decorations.underline
            && ul.style != UnderlineStyle::None
        {
            let uy = match ul.position {
                UnderlinePosition::Bottom => y + (font_size_px * 0.14).max(1.8),
                UnderlinePosition::Top => y - font_size_px * 0.88,
                UnderlinePosition::Center => y - font_size_px * 0.34,
            };
            let (bs, mul) = pdf_underline_style_to_border(ul.style);
            self.emit_draw_command(&PaintCommand::StrokeLine {
                x1: x,
                y1: uy,
                x2: x + width_px,
                y2: uy,
                stroke: StrokeStyle::solid(deco_lw * mul),
                color: ul.color.unwrap_or(color),
                border_style: bs,
            });
        }
        if let Some(ol) = decorations.overline
            && ol.style != UnderlineStyle::None
        {
            let oy = y - font_size_px * 0.90;
            let (bs, mul) = pdf_underline_style_to_border(ol.style);
            self.emit_draw_command(&PaintCommand::StrokeLine {
                x1: x,
                y1: oy,
                x2: x + width_px,
                y2: oy,
                stroke: StrokeStyle::solid(deco_lw * mul),
                color: ol.color.unwrap_or(color),
                border_style: bs,
            });
        }
        if let Some(st) = decorations.strikeout
            && st.style != StrikeoutStyle::None
        {
            let sy = y - font_size_px * 0.34;
            let bs = match st.style {
                StrikeoutStyle::None => BorderLineStyle::None,
                StrikeoutStyle::Single => BorderLineStyle::Solid,
                StrikeoutStyle::Double => BorderLineStyle::DoubleSlim,
                StrikeoutStyle::Dashed => BorderLineStyle::Dash,
                StrikeoutStyle::Dotted => BorderLineStyle::Dot,
            };
            self.emit_draw_command(&PaintCommand::StrokeLine {
                x1: x,
                y1: sy,
                x2: x + width_px,
                y2: sy,
                stroke: StrokeStyle::solid(deco_lw),
                color: st.color.unwrap_or(color),
                border_style: bs,
            });
        }

        // 6. Emphasis marks
        for mark in &decorations.sym_marks {
            self.emit_pdf_sym_mark(*mark, color);
        }

        // 7. Ruby / Dutmal
        if let Some(ruby) = &decorations.ruby
            && !ruby.sub_text.is_empty()
        {
            self.emit_v2_pdf_text_pass(
                ruby.sub_x,
                ruby.sub_y,
                &ruby.sub_text,
                font_family,
                font_resource_id,
                ruby.sub_font_size_px.max(4.0),
                false,
                false,
                Some(color),
                None,
                100,
                0,
                true,
            );
        }

        if has_rot {
            self.out.push_str("Q\n");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_v2_pdf_text_pass(
        &mut self,
        x: f64,
        y: f64,
        text: &str,
        font_family: &str,
        font_resource_id: Option<FontResourceId>,
        font_size_px: f64,
        bold: bool,
        italic: bool,
        fill: Option<PaintColor>,
        stroke: Option<&(StrokeStyle, PaintColor)>,
        ratio_percent: u16,
        spacing_percent: i16,
        emit_searchable_overlay: bool,
    ) {
        let mode = self.text_mode;

        // 1. In `EmbeddedSubset` mode (without custom decorative outline stroke), emit native
        //    compact subsetted TrueType CIDFontType2 `<GID_HEX> Tj` when a matching subset font exists!
        if mode == PdfTextMode::EmbeddedSubset
            && stroke.is_none()
            && let Some(fc) = fill
            && let Some(cid_font) =
                self.cid_fonts
                    .resolve(font_resource_id, font_family, bold, italic, text)
        {
            let res_name = cid_font.resource_name.clone();
            let obj_id = cid_font.type0_obj_id;
            let synth_bold = bold && !cid_font.bold;
            let synth_italic = italic && !cid_font.italic;
            let hex_gids = encode_text_as_cid_hex(text, &cid_font.unicode_to_new_gid);
            self.page_res.register_cid_font(&res_name, obj_id);
            self.emit_cid_text_run(
                &res_name,
                &hex_gids,
                x,
                y,
                font_size_px,
                fc,
                synth_bold,
                synth_italic,
                ratio_percent,
                spacing_percent,
                false,
            );
            return;
        }

        let force_outlines = mode == PdfTextMode::TextAsPaths
            || mode == PdfTextMode::SearchableOutlines
            || !text.is_ascii()
            || stroke.is_some();

        if force_outlines {
            let (raw_cmds, _) = font_metrics::outline_text_run_with_font(
                text,
                x,
                y,
                font_family,
                font_size_px,
                bold,
                italic,
                ratio_percent,
                spacing_percent,
            );
            let vp = VectorPath::from_path_cmds(&raw_cmds);
            if !vp.is_empty() {
                if let Some(fc) = fill {
                    let bbox = vp.bounding_box().unwrap_or(RectPx {
                        x,
                        y,
                        width: 1.0,
                        height: 1.0,
                    });
                    self.emit_fill_path_with_brush(
                        &vp,
                        PaintFillRule::NonZero,
                        &PaintBrush::Solid(fc),
                        bbox,
                    );
                }
                if let Some((st, sc)) = stroke {
                    self.emit_stroke_path(&vp, st, *sc);
                }

                // Hybrid `SearchableOutlines` mode: emit aligned invisible (`3 Tr`) text layer
                // directly over the visible vector outlines for Ctrl+F & copy-paste!
                if mode == PdfTextMode::SearchableOutlines && emit_searchable_overlay {
                    self.emit_invisible_searchable_text(
                        x,
                        y,
                        text,
                        font_family,
                        font_resource_id,
                        font_size_px,
                        bold,
                        italic,
                        ratio_percent,
                        spacing_percent,
                    );
                }
                return;
            }
        }

        let Some(fc) = fill else {
            return;
        };
        let font_name = match (bold, italic) {
            (false, false) => "F1",
            (true, false) => "F2",
            (false, true) => "F3",
            (true, true) => "F4",
        };
        let tx = x * PX_TO_PT;
        let ty = self.page_h_pt - y * PX_TO_PT;
        let fs = (font_size_px * PX_TO_PT).max(4.0);
        let escaped = pdf_ascii_escape(text);
        let needs_q = fc.a < 255;
        if needs_q {
            self.out.push_str("q\n");
            self.apply_active_gstate(fc.a, 255);
        }
        self.out.push_str("BT /");
        self.out.push_str(font_name);
        self.out.push(' ');
        write_f2(&mut self.out, fs);
        self.out.push_str(" Tf ");
        write_paint_pdf_rgb(&mut self.out, fc);
        self.out.push_str(" rg ");
        if ratio_percent != 100 {
            let _ = write!(self.out, "{} Tz ", ratio_percent.max(10));
        }
        if spacing_percent != 0 {
            let tc_pt = fs * (f64::from(spacing_percent) / 100.0);
            write_f2(&mut self.out, tc_pt);
            self.out.push_str(" Tc ");
        }
        write_f2(&mut self.out, tx);
        self.out.push(' ');
        write_f2(&mut self.out, ty);
        self.out.push_str(" Td (");
        self.out.push_str(&escaped);
        self.out.push_str(") Tj ");
        if ratio_percent != 100 {
            self.out.push_str("100 Tz ");
        }
        if spacing_percent != 0 {
            self.out.push_str("0 Tc ");
        }
        self.out.push_str("ET\n");
        if needs_q {
            self.out.push_str("Q\n");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_cid_text_run(
        &mut self,
        res_name: &str,
        hex_gids: &str,
        x: f64,
        y: f64,
        font_size_px: f64,
        fc: PaintColor,
        synth_bold: bool,
        synth_italic: bool,
        ratio_percent: u16,
        spacing_percent: i16,
        invisible: bool,
    ) {
        if hex_gids.is_empty() {
            return;
        }
        let tx = x * PX_TO_PT;
        let ty = self.page_h_pt - y * PX_TO_PT;
        let fs = (font_size_px * PX_TO_PT).max(4.0);
        let needs_q = (synth_bold || fc.a < 255) && !invisible;
        if needs_q {
            self.out.push_str("q\n");
            if !invisible && fc.a < 255 {
                self.apply_active_gstate(fc.a, fc.a);
            }
        }
        self.out.push_str("BT ");
        if invisible {
            self.out.push_str("3 Tr ");
        } else if synth_bold {
            write_paint_pdf_rgb(&mut self.out, fc);
            self.out.push_str(" rg ");
            write_paint_pdf_rgb(&mut self.out, fc);
            self.out.push_str(" RG ");
            write_f2(&mut self.out, (fs * 0.025).max(0.2));
            self.out.push_str(" w 2 Tr ");
        } else {
            write_paint_pdf_rgb(&mut self.out, fc);
            self.out.push_str(" rg ");
        }
        self.out.push('/');
        self.out.push_str(res_name);
        self.out.push(' ');
        write_f2(&mut self.out, fs);
        self.out.push_str(" Tf ");
        if spacing_percent != 0 {
            let tc_pt = fs * (f64::from(spacing_percent) / 100.0);
            write_f2(&mut self.out, tc_pt);
            self.out.push_str(" Tc ");
        }
        let sx = (f64::from(ratio_percent.max(10))) / 100.0;
        let shear = if synth_italic { 0.2309 } else { 0.0 };
        write_f4(&mut self.out, sx);
        self.out.push_str(" 0 ");
        write_f4(&mut self.out, shear);
        self.out.push_str(" 1 ");
        write_f2(&mut self.out, tx);
        self.out.push(' ');
        write_f2(&mut self.out, ty);
        self.out.push_str(" Tm <");
        self.out.push_str(hex_gids);
        self.out.push_str("> Tj ");
        if spacing_percent != 0 {
            self.out.push_str("0 Tc ");
        }
        if invisible || synth_bold {
            self.out.push_str("0 Tr ");
        }
        self.out.push_str("ET\n");
        if needs_q {
            self.out.push_str("Q\n");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_invisible_searchable_text(
        &mut self,
        x: f64,
        y: f64,
        text: &str,
        font_family: &str,
        font_resource_id: Option<FontResourceId>,
        font_size_px: f64,
        bold: bool,
        italic: bool,
        ratio_percent: u16,
        spacing_percent: i16,
    ) {
        if text.is_empty() {
            return;
        }
        if let Some(cid_font) =
            self.cid_fonts
                .resolve(font_resource_id, font_family, bold, italic, text)
        {
            let res_name = cid_font.resource_name.clone();
            let obj_id = cid_font.type0_obj_id;
            let synth_italic = italic && !cid_font.italic;
            let hex_gids = encode_text_as_cid_hex(text, &cid_font.unicode_to_new_gid);
            self.page_res.register_cid_font(&res_name, obj_id);
            self.emit_cid_text_run(
                &res_name,
                &hex_gids,
                x,
                y,
                font_size_px,
                PaintColor::BLACK,
                false,
                synth_italic,
                ratio_percent,
                spacing_percent,
                true,
            );
            return;
        }
        if text.is_ascii() {
            let font_name = match (bold, italic) {
                (false, false) => "F1",
                (true, false) => "F2",
                (false, true) => "F3",
                (true, true) => "F4",
            };
            let tx = x * PX_TO_PT;
            let ty = self.page_h_pt - y * PX_TO_PT;
            let fs = (font_size_px * PX_TO_PT).max(4.0);
            let escaped = pdf_ascii_escape(text);
            self.out.push_str("BT 3 Tr /");
            self.out.push_str(font_name);
            self.out.push(' ');
            write_f2(&mut self.out, fs);
            self.out.push_str(" Tf ");
            write_f2(&mut self.out, tx);
            self.out.push(' ');
            write_f2(&mut self.out, ty);
            self.out.push_str(" Td (");
            self.out.push_str(&escaped);
            self.out.push_str(") Tj 0 Tr ET\n");
        }
    }

    fn emit_pdf_sym_mark(&mut self, mark: SymMarkPosition, fallback_color: PaintColor) {
        if mark.kind == SymMarkKind::None {
            return;
        }
        let col = mark.color.unwrap_or(fallback_color);
        let r = (mark.size_px * 0.45).clamp(0.8, 6.0);
        match mark.kind {
            SymMarkKind::None => {}
            SymMarkKind::DotAbove | SymMarkKind::DotMiddle => {
                let vp = VectorPath::from_ellipse(mark.x, mark.y, r, r);
                let bb = RectPx {
                    x: mark.x - r,
                    y: mark.y - r,
                    width: r * 2.0,
                    height: r * 2.0,
                };
                self.emit_fill_path_with_brush(
                    &vp,
                    PaintFillRule::NonZero,
                    &PaintBrush::Solid(col),
                    bb,
                );
            }
            SymMarkKind::RingAbove => {
                let vp = VectorPath::from_ellipse(mark.x, mark.y, r, r);
                self.emit_stroke_path(&vp, &StrokeStyle::solid((r * 0.45).max(0.5)), col);
            }
            SymMarkKind::Caron => {
                let mut vp = VectorPath::new();
                vp.move_to(mark.x - r * 1.1, mark.y - r * 0.6)
                    .line_to(mark.x, mark.y + r * 0.7)
                    .line_to(mark.x + r * 1.1, mark.y - r * 0.6);
                self.emit_stroke_path(&vp, &StrokeStyle::solid((r * 0.45).max(0.5)), col);
            }
            SymMarkKind::Tilde => {
                let mut vp = VectorPath::new();
                vp.move_to(mark.x - r * 1.3, mark.y + r * 0.2).cubic_to(
                    mark.x - r * 0.5,
                    mark.y - r * 1.1,
                    mark.x + r * 0.5,
                    mark.y + r * 1.1,
                    mark.x + r * 1.3,
                    mark.y - r * 0.2,
                );
                self.emit_stroke_path(&vp, &StrokeStyle::solid((r * 0.45).max(0.5)), col);
            }
            SymMarkKind::Colon => {
                for dy in [-r * 0.85, r * 0.85] {
                    let vp = VectorPath::from_ellipse(mark.x, mark.y + dy, r * 0.65, r * 0.65);
                    let bb = RectPx {
                        x: mark.x - r,
                        y: mark.y + dy - r,
                        width: r * 2.0,
                        height: r * 2.0,
                    };
                    self.emit_fill_path_with_brush(
                        &vp,
                        PaintFillRule::NonZero,
                        &PaintBrush::Solid(col),
                        bb,
                    );
                }
            }
            SymMarkKind::Comma => {
                let mut vp = VectorPath::new();
                vp.move_to(mark.x + r * 0.2, mark.y - r * 0.4).quad_to(
                    mark.x + r * 0.4,
                    mark.y + r * 0.4,
                    mark.x - r * 0.4,
                    mark.y + r * 0.9,
                );
                self.emit_stroke_path(&vp, &StrokeStyle::solid((r * 0.55).max(0.6)), col);
            }
            SymMarkKind::SesameFilled | SymMarkKind::SesameOpen => {
                let vp = VectorPath::from_ellipse(mark.x, mark.y, r * 0.55, r * 1.15).transform(
                    &Transform2D::rotate_around(28.0f64.to_radians(), mark.x, mark.y),
                );
                if mark.kind == SymMarkKind::SesameFilled {
                    let bb = vp.bounding_box().unwrap_or(RectPx {
                        x: mark.x - r,
                        y: mark.y - r,
                        width: r * 2.0,
                        height: r * 2.0,
                    });
                    self.emit_fill_path_with_brush(
                        &vp,
                        PaintFillRule::NonZero,
                        &PaintBrush::Solid(col),
                        bb,
                    );
                } else {
                    self.emit_stroke_path(&vp, &StrokeStyle::solid((r * 0.4).max(0.5)), col);
                }
            }
        }
    }
}

fn encode_text_as_cid_hex(text: &str, unicode_to_new_gid: &BTreeMap<u32, u16>) -> String {
    let mut out = String::with_capacity(text.chars().count() * 4);
    for ch in text.chars() {
        if ch.is_control() {
            continue;
        }
        let gid = unicode_to_new_gid.get(&(ch as u32)).copied().unwrap_or(0);
        let _ = write!(out, "{gid:04X}");
    }
    out
}

fn pdf_underline_style_to_border(style: UnderlineStyle) -> (BorderLineStyle, f64) {
    match style {
        UnderlineStyle::None => (BorderLineStyle::None, 1.0),
        UnderlineStyle::Single => (BorderLineStyle::Solid, 1.0),
        UnderlineStyle::Double => (BorderLineStyle::DoubleSlim, 2.2),
        UnderlineStyle::Dotted => (BorderLineStyle::Dot, 1.0),
        UnderlineStyle::Dashed => (BorderLineStyle::Dash, 1.0),
        UnderlineStyle::DashDot => (BorderLineStyle::DashDot, 1.0),
        UnderlineStyle::DashDotDot => (BorderLineStyle::DashDotDot, 1.0),
        UnderlineStyle::Wave => (BorderLineStyle::Wave, 1.0),
        UnderlineStyle::DoubleWave => (BorderLineStyle::DoubleWave, 1.0),
        UnderlineStyle::Thick => (BorderLineStyle::Solid, 2.0),
    }
}

fn blend_mode_tag(bm: PaintBlendMode) -> u8 {
    match bm {
        PaintBlendMode::Normal => 0,
        PaintBlendMode::Multiply => 1,
        PaintBlendMode::Screen => 2,
        PaintBlendMode::Overlay => 3,
        PaintBlendMode::Darken => 4,
        PaintBlendMode::Lighten => 5,
        PaintBlendMode::ColorDodge => 6,
        PaintBlendMode::ColorBurn => 7,
        PaintBlendMode::HardLight => 8,
        PaintBlendMode::SoftLight => 9,
        PaintBlendMode::Difference => 10,
        PaintBlendMode::Exclusion => 11,
    }
}

fn append_pdf_stops_key(key: &mut String, stops: &[PaintGradientStop]) {
    let mut ordered = stops.to_vec();
    ordered.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    for s in ordered {
        key.push('|');
        write_f3(key, s.offset.clamp(0.0, 1.0));
        let _ = write!(key, "={:02X}{:02X}{:02X}", s.color.r, s.color.g, s.color.b);
    }
}

fn write_vector_path_pdf(out: &mut String, path: &VectorPath, page_h_pt: f64) {
    let mut cur_x = 0.0f64;
    let mut cur_y = 0.0f64;
    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                let px = x * PX_TO_PT;
                let py = page_h_pt - y * PX_TO_PT;
                write_f2(out, px);
                out.push(' ');
                write_f2(out, py);
                out.push_str(" m ");
                cur_x = px;
                cur_y = py;
            }
            PathVerb::LineTo { x, y } => {
                let px = x * PX_TO_PT;
                let py = page_h_pt - y * PX_TO_PT;
                write_f2(out, px);
                out.push(' ');
                write_f2(out, py);
                out.push_str(" l ");
                cur_x = px;
                cur_y = py;
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                let qx = x1 * PX_TO_PT;
                let qy = page_h_pt - y1 * PX_TO_PT;
                let px = x * PX_TO_PT;
                let py = page_h_pt - y * PX_TO_PT;
                let c1x = cur_x + (2.0 / 3.0) * (qx - cur_x);
                let c1y = cur_y + (2.0 / 3.0) * (qy - cur_y);
                let c2x = px + (2.0 / 3.0) * (qx - px);
                let c2y = py + (2.0 / 3.0) * (qy - py);
                write_f2(out, c1x);
                out.push(' ');
                write_f2(out, c1y);
                out.push(' ');
                write_f2(out, c2x);
                out.push(' ');
                write_f2(out, c2y);
                out.push(' ');
                write_f2(out, px);
                out.push(' ');
                write_f2(out, py);
                out.push_str(" c ");
                cur_x = px;
                cur_y = py;
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let c1x = x1 * PX_TO_PT;
                let c1y = page_h_pt - y1 * PX_TO_PT;
                let c2x = x2 * PX_TO_PT;
                let c2y = page_h_pt - y2 * PX_TO_PT;
                let px = x * PX_TO_PT;
                let py = page_h_pt - y * PX_TO_PT;
                write_f2(out, c1x);
                out.push(' ');
                write_f2(out, c1y);
                out.push(' ');
                write_f2(out, c2x);
                out.push(' ');
                write_f2(out, c2y);
                out.push(' ');
                write_f2(out, px);
                out.push(' ');
                write_f2(out, py);
                out.push_str(" c ");
                cur_x = px;
                cur_y = py;
            }
            PathVerb::Close => {
                out.push_str("h ");
            }
        }
    }
}

fn apply_image_effect_decoded(decoded: &mut DecodedPng, effect: ImageEffectSpec) {
    let is_noop = effect.kind == ImageEffectKind::RealPic
        && effect.brightness == 0
        && effect.contrast == 0
        && effect.alpha == 255
        && !effect.watermark;
    if is_noop {
        return;
    }
    let bright = if effect.watermark {
        (f32::from(effect.brightness) + 70.0).clamp(-100.0, 100.0)
    } else {
        f32::from(effect.brightness)
    };
    let contrast = if effect.watermark {
        (f32::from(effect.contrast) - 50.0).clamp(-100.0, 100.0)
    } else {
        f32::from(effect.contrast)
    };
    let slope = ((100.0 + contrast) / 100.0).clamp(0.1, 3.0);
    let offset = 127.5 * (1.0 - slope) + bright * 1.275;

    for rgb in decoded.rgb.as_chunks_mut::<3>().0 {
        let mut r = f32::from(rgb[0]);
        let mut g = f32::from(rgb[1]);
        let mut b = f32::from(rgb[2]);
        match effect.kind {
            ImageEffectKind::RealPic => {}
            ImageEffectKind::GrayScale => {
                let lum = 0.299 * r + 0.587 * g + 0.114 * b;
                r = lum;
                g = lum;
                b = lum;
            }
            ImageEffectKind::BlackWhite | ImageEffectKind::Pattern8x8 => {
                let lum = 0.299 * r + 0.587 * g + 0.114 * b;
                let bw = if lum >= 128.0 { 255.0 } else { 0.0 };
                r = bw;
                g = bw;
                b = bw;
            }
        }
        if bright.abs() > 0.5 || contrast.abs() > 0.5 {
            r = (r * slope + offset).clamp(0.0, 255.0);
            g = (g * slope + offset).clamp(0.0, 255.0);
            b = (b * slope + offset).clamp(0.0, 255.0);
        }
        rgb[0] = r.round() as u8;
        rgb[1] = g.round() as u8;
        rgb[2] = b.round() as u8;
    }

    if effect.alpha < 255 {
        let px_count = (decoded.width as usize).saturating_mul(decoded.height as usize);
        let alpha_buf = decoded.alpha.get_or_insert_with(|| vec![255u8; px_count]);
        for a in alpha_buf.iter_mut() {
            *a = ((u16::from(*a) * u16::from(effect.alpha) + 127) / 255) as u8;
        }
    }
}

fn alloc_decoded_image_xobject(objects: &mut Vec<Vec<u8>>, decoded: &DecodedPng) -> usize {
    let smask_id = decoded.alpha.as_ref().map(|alpha_bytes| {
        let compressed_alpha = zlib_compress(alpha_bytes);
        let smask_dict = format!(
            "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>",
            decoded.width,
            decoded.height,
            compressed_alpha.len()
        );
        alloc_obj(objects, build_stream_object(&smask_dict, &compressed_alpha))
    });

    let compressed_rgb = zlib_compress(&decoded.rgb);
    let mut img_dict = String::with_capacity(192);
    let _ = write!(
        img_dict,
        "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8",
        decoded.width, decoded.height
    );
    if let Some(sid) = smask_id {
        let _ = write!(img_dict, " /SMask {sid} 0 R");
    }
    let _ = write!(
        img_dict,
        " /Filter /FlateDecode /Length {} >>",
        compressed_rgb.len()
    );
    alloc_obj(objects, build_stream_object(&img_dict, &compressed_rgb))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        CharShape, Document, FieldControl, FieldKind, InlineControl, Paragraph, Run,
    };
    use crate::paint::{PAINT_IR_SCHEMA_VERSION, PaintLayer, ReplayPlane, build_page_layer_tree};
    use crate::renderer::pagination;

    fn make_test_png(rgba: bool) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, 2, 2);
            enc.set_color(if rgba {
                png::ColorType::Rgba
            } else {
                png::ColorType::Rgb
            });
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("png header");
            if rgba {
                let data = [
                    255, 0, 0, 255, // opaque red
                    0, 255, 0, 128, // semi-transparent green
                    0, 0, 255, 64, // translucent blue
                    255, 255, 0, 0, // fully transparent
                ];
                writer.write_image_data(&data).expect("rgba data");
            } else {
                let data = [
                    255, 0, 0, // red
                    0, 255, 0, // green
                    0, 0, 255, // blue
                    255, 255, 255, // white
                ];
                writer.write_image_data(&data).expect("rgb data");
            }
        }
        out
    }

    fn tree_with_image(png_bytes: &[u8]) -> PageLayerTree {
        let encoded = base64::engine::general_purpose::STANDARD.encode(png_bytes);
        PageLayerTree {
            schema_version: PAINT_IR_SCHEMA_VERSION,
            revision: 1,
            page_index: 0,
            width_px: 400.0,
            height_px: 300.0,
            layers: vec![PaintLayer {
                plane: ReplayPlane::Body,
                ops: vec![PaintOp::DrawImage {
                    x: 20.0,
                    y: 30.0,
                    width: 100.0,
                    height: 80.0,
                    mime: "image/png".to_string(),
                    data_base64: encoded,
                }],
            }],
            debug_ops: Vec::new(),
            text_ir_v2: Vec::new(),
        }
    }

    #[test]
    fn pdf_embeds_rgb_png_as_deterministic_image_xobject() {
        let tree = tree_with_image(&make_test_png(false));
        let pdf_a = render_pdf_bytes(std::slice::from_ref(&tree));
        let pdf_b = render_pdf_bytes(std::slice::from_ref(&tree));
        assert_eq!(
            pdf_a, pdf_b,
            "PDF with embedded image must be byte-reproducible"
        );

        let text = String::from_utf8_lossy(&pdf_a);
        assert!(text.contains("/Type /XObject /Subtype /Image"));
        assert!(text.contains("/ColorSpace /DeviceRGB"));
        assert!(text.contains("/XObject << /Im1"));
        assert!(text.contains("/Im1 Do Q"));
        assert!(
            !text.contains("/SMask"),
            "Opaque RGB PNG should not emit an unnecessary /SMask"
        );
    }

    #[test]
    fn pdf_embeds_rgba_png_with_smask_alpha_channel() {
        let tree = tree_with_image(&make_test_png(true));
        let pdf_a = render_pdf_bytes(std::slice::from_ref(&tree));
        let pdf_b = render_pdf_bytes(std::slice::from_ref(&tree));
        assert_eq!(
            pdf_a, pdf_b,
            "PDF with RGBA SMask must be byte-reproducible"
        );

        let text = String::from_utf8_lossy(&pdf_a);
        assert!(text.contains("/ColorSpace /DeviceRGB"));
        assert!(text.contains("/ColorSpace /DeviceGray"));
        assert!(text.contains("/SMask "));
        assert!(text.contains("/XObject << /Im1"));
        assert!(text.contains("/Im1 Do Q"));
    }

    #[test]
    fn pdf_applies_ratio_tz_spacing_tc_and_suppresses_unmodified_clickhere() {
        let mut doc = Document::new_blank();
        doc.sections[0].paragraphs.clear();
        let cs_id = doc.doc_info.push_char_shape(CharShape {
            ratio_percent: 85,
            spacing_percent: 10,
            ..CharShape::default()
        });
        doc.sections[0].paragraphs.push(Paragraph {
            runs: vec![
                Run::text(cs_id, "ScaledText"),
                Run::control(
                    0,
                    InlineControl::Field(FieldControl {
                        kind: FieldKind::ClickHere,
                        name: "g".to_string(),
                        command: "PlaceholderGuide;".to_string(),
                        instruction: "PlaceholderGuide".to_string(),
                        text: "PlaceholderGuide".to_string(),
                    }),
                ),
            ],
            ..Paragraph::default()
        });

        let pages = pagination::paginate_document(&doc);
        let tree = build_page_layer_tree(&pages[0], 1);
        let pdf_bytes = render_pdf_bytes(std::slice::from_ref(&tree));
        let text = String::from_utf8_lossy(&pdf_bytes);
        assert!(
            text.contains("85 Tz"),
            "PDF must emit horizontal scaling operator Tz"
        );
        assert!(
            text.contains(" Tc "),
            "PDF must emit character spacing operator Tc"
        );
        assert!(
            !text.contains("PlaceholderGuide"),
            "PDF Print profile must suppress unmodified ClickHere guide"
        );
    }

    #[test]
    fn pdf_renders_gradient_hatch_rotated_text_and_clip_deterministically() {
        let tree = PageLayerTree {
            schema_version: PAINT_IR_SCHEMA_VERSION,
            revision: 1,
            page_index: 0,
            width_px: 300.0,
            height_px: 200.0,
            layers: vec![PaintLayer {
                plane: ReplayPlane::Body,
                ops: vec![
                    PaintOp::FillGradient {
                        x: 10.0,
                        y: 10.0,
                        width: 100.0,
                        height: 40.0,
                        angle_deg: 30.0,
                        stops: vec![
                            (0.0, ColorRef::rgb(255, 0, 0)),
                            (1.0, ColorRef::rgb(0, 0, 255)),
                        ],
                    },
                    PaintOp::FillHatch {
                        x: 120.0,
                        y: 10.0,
                        width: 100.0,
                        height: 40.0,
                        style: HatchStyle::Cross,
                        fg: ColorRef::rgb(15, 23, 42),
                        bg: Some(ColorRef::rgb(248, 250, 252)),
                    },
                    PaintOp::ClipRectPush {
                        x: 10.0,
                        y: 60.0,
                        width: 120.0,
                        height: 60.0,
                    },
                    PaintOp::RotatedTextRun {
                        x: 50.0,
                        y: 80.0,
                        text: "ROT90".to_string(),
                        font_family: "sans-serif".to_string(),
                        font_size_px: 14.0,
                        bold: false,
                        italic: false,
                        underline: true,
                        strikeout: false,
                        color: ColorRef::BLACK,
                        width_px: 42.0,
                        angle_deg: 90.0,
                    },
                    PaintOp::ClipPop,
                ],
            }],
            debug_ops: Vec::new(),
            text_ir_v2: Vec::new(),
        };

        let pdf_a = render_pdf_bytes(std::slice::from_ref(&tree));
        let pdf_b = render_pdf_bytes(std::slice::from_ref(&tree));
        assert_eq!(pdf_a, pdf_b, "PDF output must be 100% byte-reproducible");

        let text = String::from_utf8_lossy(&pdf_a);
        assert!(text.contains(" re W n"), "PDF must emit clip path `re W n`");
        assert!(
            text.contains(" Tm (ROT90) Tj"),
            "PDF must emit rotated `Tm` text matrix"
        );
        assert!(text.contains("0.60 w "), "PDF must emit hatch stroke lines");
        assert!(
            text.contains(" cm\n"),
            "PDF must emit rotated CTM for gradient strips"
        );

        // Also verify text_as_paths mode for RotatedTextRun
        let pdf_paths = render_pdf_bytes_with_options(std::slice::from_ref(&tree), true);
        let paths_text = String::from_utf8_lossy(&pdf_paths);
        assert!(paths_text.contains(" re W n"));
        assert!(paths_text.contains(" m ") && paths_text.contains(" f\n"));
    }

    #[test]
    fn pdf_v2_emits_outlines_annots_extgstate_shadings_hatches_smask_and_is_deterministic() {
        let mut doc = PaintDocument::new(1, PaintProfile::Print);
        let rgba_id =
            doc.resources
                .insert_image("image/png", make_test_png(true), Some(2), Some(2));

        let mut page0 = crate::paint::PaintPage::new(0, 400.0, 300.0);
        // Linear 3-stop gradient -> /ShadingType 2 + /FunctionType 3 stitching function!
        page0.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 10.0,
                    y: 10.0,
                    width: 120.0,
                    height: 40.0,
                },
                brush: PaintBrush::LinearGradient {
                    x0: 10.0,
                    y0: 10.0,
                    x1: 130.0,
                    y1: 10.0,
                    stops: vec![
                        PaintGradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
                        PaintGradientStop::new(0.5, PaintColor::rgb(0, 255, 0)),
                        PaintGradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
                    ],
                    spread: crate::paint::SpreadMode::Pad,
                },
            },
        );
        // Radial 2-stop gradient -> /ShadingType 3 + /FunctionType 2
        page0.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::DrawEllipse {
                cx: 200.0,
                cy: 40.0,
                rx: 30.0,
                ry: 20.0,
                fill: Some(PaintBrush::RadialGradient {
                    cx: 200.0,
                    cy: 40.0,
                    r: 30.0,
                    fx: 195.0,
                    fy: 38.0,
                    stops: vec![
                        PaintGradientStop::new(0.0, PaintColor::WHITE),
                        PaintGradientStop::new(1.0, PaintColor::rgb(37, 99, 235)),
                    ],
                    spread: crate::paint::SpreadMode::Pad,
                }),
                stroke: Some((
                    StrokeStyle {
                        width: 1.5,
                        dash_array: vec![4.0, 2.0],
                        dash_offset: 1.0,
                        cap: PaintLineCap::Round,
                        join: PaintLineJoin::Bevel,
                        miter_limit: 4.0,
                    },
                    PaintColor::BLACK,
                )),
            },
        );
        // All 6 Hancom hatches -> /PatternType 1
        for (idx, kind) in [
            HatchStyle::Horizontal,
            HatchStyle::Vertical,
            HatchStyle::Slash,
            HatchStyle::BackSlash,
            HatchStyle::Cross,
            HatchStyle::CrossDiagonal,
        ]
        .into_iter()
        .enumerate()
        {
            page0.tree.push_command(
                PaintPlane::FlowContent,
                PaintCommand::FillRect {
                    rect: RectPx {
                        x: 10.0 + (idx as f64) * 30.0,
                        y: 70.0,
                        width: 24.0,
                        height: 24.0,
                    },
                    brush: PaintBrush::HatchPattern {
                        kind,
                        fg: PaintColor::rgb(30, 41, 59),
                        bg: Some(PaintColor::rgb(248, 250, 252)),
                        spacing_pt: 5.0,
                        line_width_pt: 0.6,
                    },
                },
            );
        }

        // Opacity + Multiply blend mode + affine transform + even-odd clip + RGBA image with /SMask
        let clip_poly =
            VectorPath::from_polygon(&[(20.0, 120.0), (140.0, 120.0), (80.0, 200.0)], true);
        page0.tree.push_node(
            PaintPlane::FloatOverlay,
            LayerNode::Group {
                transform: Some(Transform2D::translate(8.0, 4.0)),
                clip: Some(ClipShape::VectorPath {
                    path: clip_poly,
                    fill_rule: PaintFillRule::EvenOdd,
                }),
                opacity: 0.6,
                blend_mode: PaintBlendMode::Multiply,
                isolation: true,
                metadata: None,
                children: vec![LayerNode::leaf(vec![
                    PaintCommand::DrawImage {
                        rect: RectPx {
                            x: 30.0,
                            y: 130.0,
                            width: 60.0,
                            height: 40.0,
                        },
                        resource_id: rgba_id,
                        source_crop: None,
                        opacity: 1.0,
                        effect: ImageEffectSpec::default(),
                    },
                    PaintCommand::StrokeLine {
                        x1: 20.0,
                        y1: 210.0,
                        x2: 180.0,
                        y2: 210.0,
                        stroke: StrokeStyle::solid(2.0),
                        color: PaintColor::rgb(220, 38, 38),
                        border_style: BorderLineStyle::Wave,
                    },
                ])],
            },
        );

        // External URI link + internal GoTo link to page 1 + unsafe javascript link
        page0.links.push(LinkAnnotation::uri(
            RectPx {
                x: 10.0,
                y: 10.0,
                width: 120.0,
                height: 40.0,
            },
            "https://example.org/pdf-spec",
        ));
        page0.links.push(LinkAnnotation::internal(
            RectPx {
                x: 150.0,
                y: 10.0,
                width: 80.0,
                height: 30.0,
            },
            1,
            20.0,
            40.0,
        ));
        page0.links.push(LinkAnnotation::uri(
            RectPx {
                x: 240.0,
                y: 10.0,
                width: 40.0,
                height: 20.0,
            },
            "javascript:alert(1)",
        ));

        let page1 = crate::paint::PaintPage::new(1, 500.0, 350.0);
        doc.add_page(page0);
        doc.add_page(page1);
        doc.bookmarks.push(
            BookmarkNode::new("Chapter 1", 0, 10.0).with_children(vec![BookmarkNode::new(
                "한국어 부제목",
                1,
                20.0,
            )]),
        );

        let opts = PdfRenderOptions {
            title: Some("hwp2x PDF 1.7".to_string()),
            author: Some("hwp2x".to_string()),
            ..PdfRenderOptions::default()
        };
        let pdf_a = render_paint_document_to_pdf(&doc, &opts).expect("render v2 pdf");
        let pdf_b = render_paint_document_to_pdf(&doc, &opts).expect("render v2 pdf repeat");
        assert_eq!(
            pdf_a, pdf_b,
            "Paint IR v2 PDF must be 100% byte-deterministic"
        );

        let text = String::from_utf8_lossy(&pdf_a);
        assert!(text.starts_with("%PDF-1.7\n"));
        assert!(text.contains("/Outlines "));
        assert!(text.contains("/PageMode /UseOutlines"));
        assert!(text.contains("/Title (Chapter 1)"));
        assert!(
            text.contains("/Title <FEFF"),
            "Korean bookmark must be UTF-16BE encoded"
        );
        assert!(text.contains("/Annots ["));
        assert!(text.contains("/Subtype /Link"));
        assert!(text.contains("/S /URI /URI (https://example.org/pdf-spec)"));
        assert!(text.contains("/S /GoTo /D ["));
        assert!(!text.contains("javascript:alert(1)"));
        assert!(text.contains("/Type /ExtGState"));
        assert!(text.contains("/BM /Multiply"));
        assert!(text.contains("/ca 0.600"));
        assert!(text.contains("/ShadingType 2"));
        assert!(text.contains("/ShadingType 3"));
        assert!(text.contains("/FunctionType 3"));
        assert!(text.contains("/PatternType 1"));
        assert!(text.contains("/Pattern cs /P1 scn"));
        assert!(text.contains("/SMask "));
        assert!(text.contains("W* n"));
        assert!(text.contains("1 J 2 j"));
        assert!(text.contains("/ID [<"));
        assert!(pdf_capabilities().is_self_consistent());
    }

    #[test]
    fn pdf_v2_enforces_max_pages_and_supports_stream_compression() {
        let mut doc = PaintDocument::new(1, PaintProfile::Print);
        doc.add_page(crate::paint::PaintPage::new(0, 300.0, 200.0));
        doc.add_page(crate::paint::PaintPage::new(1, 300.0, 200.0));

        let err = render_paint_document_to_pdf(
            &doc,
            &PdfRenderOptions {
                max_pages: 1,
                ..PdfRenderOptions::default()
            },
        );
        assert!(err.is_err(), "max_pages guard must reject excess pages");

        let compressed = render_paint_document_to_pdf(
            &doc,
            &PdfRenderOptions {
                compress_streams: true,
                ..PdfRenderOptions::default()
            },
        )
        .expect("compressed pdf");
        let text = String::from_utf8_lossy(&compressed);
        assert!(text.contains("/Filter /FlateDecode"));
    }

    #[test]
    fn pdf_v2_embedded_subset_cidfont_tounicode_searchable_outlines_and_determinism() {
        let font_candidates = [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
            "/usr/share/fonts/opentype/ipafont-gothic/ipag.ttf",
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/System/Library/Fonts/Geneva.ttf",
            "/System/Library/Fonts/Monaco.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
        ];
        let font_bytes = font_candidates
            .iter()
            .find_map(|p| std::fs::read(p).ok())
            .expect("Expected a system TrueType font for CIDFontType2 subset test");
        let full_font_len = font_bytes.len();

        let mut doc = PaintDocument::new(1, PaintProfile::Print);
        let font_id = doc
            .resources
            .insert_font("TestDejaVu", false, false, font_bytes);
        let mut page = crate::paint::PaintPage::new(0, 400.0, 200.0);
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::DrawText {
                x: 24.0,
                y: 48.0,
                text: "Hello PDF 1.7!".to_string(),
                font_family: "TestDejaVu".to_string(),
                font_resource_id: Some(font_id),
                font_size_px: 16.0,
                bold: false,
                italic: false,
                color: PaintColor::rgb(20, 30, 40),
                width_px: 120.0,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::default(),
                source_id: None,
                editor_only: false,
            },
        );
        doc.add_page(page);

        // 1. EmbeddedSubset mode: compact CIDFontType2 + FontDescriptor + FontFile2 + /W + /ToUnicode
        let emb_opts = PdfRenderOptions {
            text_mode: PdfTextMode::EmbeddedSubset,
            ..PdfRenderOptions::default()
        };
        let pdf_emb_a = render_paint_document_to_pdf(&doc, &emb_opts).expect("embedded subset pdf");
        let pdf_emb_b =
            render_paint_document_to_pdf(&doc, &emb_opts).expect("embedded subset pdf repeat");
        assert_eq!(
            pdf_emb_a, pdf_emb_b,
            "EmbeddedSubset PDF must be 100% byte-reproducible"
        );
        assert!(
            pdf_emb_a.len() < full_font_len / 3,
            "Subsetted PDF ({} bytes) must be compact compared to full font ({} bytes)",
            pdf_emb_a.len(),
            full_font_len
        );
        let emb_str = String::from_utf8_lossy(&pdf_emb_a);
        assert!(emb_str.contains("/Subtype /Type0"));
        assert!(emb_str.contains("/Encoding /Identity-H"));
        assert!(emb_str.contains("/Subtype /CIDFontType2"));
        assert!(emb_str.contains("/CIDToGIDMap /Identity"));
        assert!(emb_str.contains("/Type /FontDescriptor"));
        assert!(emb_str.contains("/FontFile2 "));
        assert!(emb_str.contains("/Length1 "));
        assert!(emb_str.contains("/W ["));
        assert!(emb_str.contains("/ToUnicode "));
        assert!(emb_str.contains("begincodespacerange"));
        assert!(emb_str.contains("/CF1 "));
        assert!(emb_str.contains("Tm <"));
        assert!(emb_str.contains("> Tj"));

        // 2. SearchableOutlines mode: visible vector outlines PLUS invisible `3 Tr` searchable layer
        let search_opts = PdfRenderOptions {
            text_mode: PdfTextMode::SearchableOutlines,
            ..PdfRenderOptions::default()
        };
        let pdf_so_a =
            render_paint_document_to_pdf(&doc, &search_opts).expect("searchable outlines pdf");
        let pdf_so_b = render_paint_document_to_pdf(&doc, &search_opts)
            .expect("searchable outlines pdf repeat");
        assert_eq!(
            pdf_so_a, pdf_so_b,
            "SearchableOutlines PDF must be 100% byte-reproducible"
        );
        let so_str = String::from_utf8_lossy(&pdf_so_a);
        assert!(
            so_str.contains("BT 3 Tr /CF1 "),
            "SearchableOutlines must emit invisible `3 Tr` CID text overlay"
        );
        assert!(
            so_str.contains("/ToUnicode "),
            "SearchableOutlines must include /ToUnicode CMap for searchable copy-paste"
        );

        // 3. TextAsPaths mode: pure vector outlines, zero CIDFont embedding, zero `3 Tr`
        let paths_opts = PdfRenderOptions {
            text_mode: PdfTextMode::TextAsPaths,
            ..PdfRenderOptions::default()
        };
        let pdf_tp_a = render_paint_document_to_pdf(&doc, &paths_opts).expect("text as paths pdf");
        let pdf_tp_b =
            render_paint_document_to_pdf(&doc, &paths_opts).expect("text as paths pdf repeat");
        assert_eq!(
            pdf_tp_a, pdf_tp_b,
            "TextAsPaths PDF must be 100% byte-reproducible"
        );
        let tp_str = String::from_utf8_lossy(&pdf_tp_a);
        assert!(!tp_str.contains("/CIDFontType2"));
        assert!(!tp_str.contains("3 Tr"));
    }

    #[test]
    fn tounicode_cmap_handles_bmp_ranges_low_byte_rollover_and_non_bmp_surrogates() {
        let mut map = BTreeMap::new();
        // Contiguous BMP ASCII run -> single bfrange
        map.insert('A' as u32, 1u16);
        map.insert('B' as u32, 2u16);
        map.insert('C' as u32, 3u16);
        // Low-byte rollover across 0x00FF -> 0x0100 must NOT merge into one bfrange!
        map.insert(0x00FFu32, 10u16);
        map.insert(0x0100u32, 11u16);
        // Non-BMP emoji U+1F600 -> UTF-16BE surrogate pair <D83DDE00> in bfchar
        map.insert(0x1F600u32, 20u16);

        let cmap = build_tounicode_cmap(&map);
        assert!(cmap.contains("<0001> <0003> <0041>"));
        assert!(
            !cmap.contains("<000A> <000B>"),
            "Low-byte rollover 0x00FF -> 0x0100 must not be merged into one bfrange"
        );
        assert!(cmap.contains("<000A> <00FF>"));
        assert!(cmap.contains("<000B> <0100>"));
        assert!(
            cmap.contains("<0014> <D83DDE00>"),
            "Non-BMP U+1F600 must emit UTF-16BE surrogate pair <D83DDE00>"
        );
    }
}
