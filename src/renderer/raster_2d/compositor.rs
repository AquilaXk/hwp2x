//! Fast bit-packed `u32` premultiplied RGBA scanline compositor supporting all Porter-Duff
//! operators, all 12 W3C Compositing & Blending Level 1 `BlendMode`s, scissor rects, and alpha masks.

use crate::paint::{BlendMode, PaintColor};
use crate::renderer::raster_2d::shaders::FragmentShader;
use crate::renderer::raster_2d::spans::{AlphaMask, ScissorRect, SpanBuffer, div255};

/// Pack premultiplied `(r, g, b, a)` channels into little-endian RGBA `u32` (`0xAABBGGRR`).
#[inline(always)]
pub const fn pack_premul(r: u8, g: u8, b: u8, a: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16) | ((a as u32) << 24)
}

/// Unpack a bit-packed premultiplied `u32` into `(r, g, b, a)`.
#[inline(always)]
pub const fn unpack_premul(p: u32) -> (u8, u8, u8, u8) {
    (
        (p & 0xFF) as u8,
        ((p >> 8) & 0xFF) as u8,
        ((p >> 16) & 0xFF) as u8,
        ((p >> 24) & 0xFF) as u8,
    )
}

/// Premultiply straight 8-bit `(r, g, b, a)` into bit-packed premultiplied `u32`.
#[inline(always)]
pub const fn premultiply_rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    if a == 255 {
        return pack_premul(r, g, b, 255);
    }
    if a == 0 {
        return 0;
    }
    let a32 = a as u32;
    let pr = div255(r as u32 * a32) as u8;
    let pg = div255(g as u32 * a32) as u8;
    let pb = div255(b as u32 * a32) as u8;
    pack_premul(pr, pg, pb, a)
}

/// Premultiply a [`PaintColor`] into bit-packed premultiplied `u32`.
#[inline(always)]
pub const fn premultiply_color(c: PaintColor) -> u32 {
    premultiply_rgba(c.r, c.g, c.b, c.a)
}

/// Convert a bit-packed premultiplied `u32` back to straight RGBA8 `[r, g, b, a]`.
#[inline(always)]
pub const fn unpremultiply_to_rgba(p: u32) -> [u8; 4] {
    let (pr, pg, pb, a) = unpack_premul(p);
    if a == 0 {
        return [0, 0, 0, 0];
    }
    if a == 255 {
        return [pr, pg, pb, 255];
    }
    let a32 = a as u32;
    let half = a32 >> 1;
    let r = (pr as u32 * 255 + half) / a32;
    let g = (pg as u32 * 255 + half) / a32;
    let b = (pb as u32 * 255 + half) / a32;
    [
        if r > 255 { 255 } else { r as u8 },
        if g > 255 { 255 } else { g as u8 },
        if b > 255 { 255 } else { b as u8 },
        a,
    ]
}

/// SWAR scale of all 4 packed channels in `p` by `alpha / 255` with exact round-to-nearest.
#[inline(always)]
pub const fn modulate_premul(p: u32, alpha: u8) -> u32 {
    if alpha == 255 {
        return p;
    }
    if alpha == 0 || p == 0 {
        return 0;
    }
    let a = alpha as u32;
    let rb = p & 0x00FF_00FF;
    let ag = (p >> 8) & 0x00FF_00FF;

    let rb_t = rb * a + 0x0080_0080;
    let rb_out = ((rb_t + ((rb_t >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;

    let ag_t = ag * a + 0x0080_0080;
    let ag_out = (ag_t + ((ag_t >> 8) & 0x00FF_00FF)) & 0xFF00_FF00;

    rb_out | ag_out
}

/// Linearly interpolate two premultiplied pixels: `dst * (1 - t) + src * t` where `t = cov / 255`.
#[inline(always)]
pub const fn lerp_premul(dst: u32, src: u32, cov: u8) -> u32 {
    if cov == 0 {
        return dst;
    }
    if cov == 255 {
        return src;
    }
    let s = modulate_premul(src, cov);
    let d = modulate_premul(dst, 255 - cov);
    saturating_add_premul(s, d)
}

/// Saturating per-channel addition of two packed `u32` pixels.
#[inline(always)]
pub const fn saturating_add_premul(a: u32, b: u32) -> u32 {
    let (ar, ag, ab, aa) = unpack_premul(a);
    let (br, bg, bb, ba) = unpack_premul(b);
    pack_premul(
        ar.saturating_add(br),
        ag.saturating_add(bg),
        ab.saturating_add(bb),
        aa.saturating_add(ba),
    )
}

/// Fast premultiplied Porter-Duff `SrcOver`: `src + dst * (1 - src.a)`.
#[inline(always)]
pub const fn src_over_premul(src: u32, dst: u32) -> u32 {
    let sa = (src >> 24) as u8;
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let dst_scaled = modulate_premul(dst, 255 - sa);
    saturating_add_premul(src, dst_scaled)
}

/// Standard Porter-Duff alpha compositing operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PorterDuffOp {
    Clear,
    Src,
    Dst,
    #[default]
    SrcOver,
    DstOver,
    SrcIn,
    DstIn,
    SrcOut,
    DstOut,
    SrcAtop,
    DstAtop,
    Xor,
    Plus,
}

impl PorterDuffOp {
    pub const ALL: [Self; 13] = [
        Self::Clear,
        Self::Src,
        Self::Dst,
        Self::SrcOver,
        Self::DstOver,
        Self::SrcIn,
        Self::DstIn,
        Self::SrcOut,
        Self::DstOut,
        Self::SrcAtop,
        Self::DstAtop,
        Self::Xor,
        Self::Plus,
    ];
}

/// Unified pixel compositing operator: either a Porter-Duff alpha operator or a W3C [`BlendMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompositeMode {
    PorterDuff(PorterDuffOp),
    Blend(BlendMode),
}

impl Default for CompositeMode {
    fn default() -> Self {
        Self::PorterDuff(PorterDuffOp::SrcOver)
    }
}

impl From<PorterDuffOp> for CompositeMode {
    fn from(op: PorterDuffOp) -> Self {
        Self::PorterDuff(op)
    }
}

impl From<BlendMode> for CompositeMode {
    fn from(mode: BlendMode) -> Self {
        if mode == BlendMode::Normal {
            Self::PorterDuff(PorterDuffOp::SrcOver)
        } else {
            Self::Blend(mode)
        }
    }
}

/// Apply a Porter-Duff operator to premultiplied `(src, dst)` at full coverage.
#[inline(always)]
pub const fn apply_porter_duff(src: u32, dst: u32, op: PorterDuffOp) -> u32 {
    let sa = (src >> 24) as u8;
    let da = (dst >> 24) as u8;
    match op {
        PorterDuffOp::Clear => 0,
        PorterDuffOp::Src => src,
        PorterDuffOp::Dst => dst,
        PorterDuffOp::SrcOver => src_over_premul(src, dst),
        PorterDuffOp::DstOver => src_over_premul(dst, src),
        PorterDuffOp::SrcIn => modulate_premul(src, da),
        PorterDuffOp::DstIn => modulate_premul(dst, sa),
        PorterDuffOp::SrcOut => modulate_premul(src, 255 - da),
        PorterDuffOp::DstOut => modulate_premul(dst, 255 - sa),
        PorterDuffOp::SrcAtop => {
            saturating_add_premul(modulate_premul(src, da), modulate_premul(dst, 255 - sa))
        }
        PorterDuffOp::DstAtop => {
            saturating_add_premul(modulate_premul(dst, sa), modulate_premul(src, 255 - da))
        }
        PorterDuffOp::Xor => saturating_add_premul(
            modulate_premul(src, 255 - da),
            modulate_premul(dst, 255 - sa),
        ),
        PorterDuffOp::Plus => saturating_add_premul(src, dst),
    }
}

/// W3C Compositing & Blending Level 1 separable blend channel function `B(cb, cs)` in `[0.0, 1.0]`.
#[inline(always)]
fn w3c_blend_channel(cb: f32, cs: f32, mode: BlendMode) -> f32 {
    match mode {
        BlendMode::Normal => cs,
        BlendMode::Multiply => cb * cs,
        BlendMode::Screen => cb + cs - cb * cs,
        BlendMode::Overlay => {
            if cb <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        BlendMode::Darken => cb.min(cs),
        BlendMode::Lighten => cb.max(cs),
        BlendMode::ColorDodge => {
            if cb <= 0.0 {
                0.0
            } else if cs >= 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        BlendMode::ColorBurn => {
            if cb >= 1.0 {
                1.0
            } else if cs <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - cb) / cs).min(1.0)
            }
        }
        BlendMode::HardLight => {
            if cs <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        BlendMode::SoftLight => {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let d = if cb <= 0.25 {
                    ((16.0 * cb - 12.0) * cb + 4.0) * cb
                } else {
                    cb.sqrt()
                };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        }
        BlendMode::Difference => (cb - cs).abs(),
        BlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
    }
}

/// Apply any of the 12 W3C [`BlendMode`]s to premultiplied `(src, dst)` pixels.
#[inline]
pub fn apply_blend_mode(src: u32, dst: u32, mode: BlendMode) -> u32 {
    if mode == BlendMode::Normal {
        return src_over_premul(src, dst);
    }
    let (sr8, sg8, sb8, sa8) = unpack_premul(src);
    if sa8 == 0 {
        return dst;
    }
    let (dr8, dg8, db8, da8) = unpack_premul(dst);
    if da8 == 0 {
        return src;
    }

    let inv255 = 1.0_f32 / 255.0;
    let sr = f32::from(sr8) * inv255;
    let sg = f32::from(sg8) * inv255;
    let sb = f32::from(sb8) * inv255;
    let sa = f32::from(sa8) * inv255;

    let dr = f32::from(dr8) * inv255;
    let dg = f32::from(dg8) * inv255;
    let db = f32::from(db8) * inv255;
    let da = f32::from(da8) * inv255;

    let cs_r = (sr / sa).clamp(0.0, 1.0);
    let cs_g = (sg / sa).clamp(0.0, 1.0);
    let cs_b = (sb / sa).clamp(0.0, 1.0);

    let cb_r = (dr / da).clamp(0.0, 1.0);
    let cb_g = (dg / da).clamp(0.0, 1.0);
    let cb_b = (db / da).clamp(0.0, 1.0);

    let br = w3c_blend_channel(cb_r, cs_r, mode);
    let bg = w3c_blend_channel(cb_g, cs_g, mode);
    let bb = w3c_blend_channel(cb_b, cs_b, mode);

    // W3C general premultiplied compositing formula:
    // Co = (1 - da) * S + (1 - sa) * D + sa * da * B(Cb, Cs)
    // ao = sa + da - sa * da
    let one_minus_da = 1.0 - da;
    let one_minus_sa = 1.0 - sa;
    let sa_da = sa * da;

    let out_a = (sa + da - sa_da).clamp(0.0, 1.0);
    let out_r = (one_minus_da * sr + one_minus_sa * dr + sa_da * br).clamp(0.0, out_a);
    let out_g = (one_minus_da * sg + one_minus_sa * dg + sa_da * bg).clamp(0.0, out_a);
    let out_b = (one_minus_da * sb + one_minus_sa * db + sa_da * bb).clamp(0.0, out_a);

    pack_premul(
        (out_r * 255.0 + 0.5) as u8,
        (out_g * 255.0 + 0.5) as u8,
        (out_b * 255.0 + 0.5) as u8,
        (out_a * 255.0 + 0.5) as u8,
    )
}

/// Composite a single premultiplied `src` pixel over `dst` with shape coverage `cov` (`0..=255`).
#[inline]
pub fn composite_pixel(src: u32, dst: u32, cov: u8, mode: CompositeMode) -> u32 {
    if cov == 0 {
        return dst;
    }
    match mode {
        CompositeMode::PorterDuff(op) => match op {
            PorterDuffOp::SrcOver => {
                let s = modulate_premul(src, cov);
                src_over_premul(s, dst)
            }
            PorterDuffOp::DstOver => {
                let s = modulate_premul(src, cov);
                src_over_premul(dst, s)
            }
            PorterDuffOp::Plus => {
                let s = modulate_premul(src, cov);
                saturating_add_premul(s, dst)
            }
            PorterDuffOp::Dst => dst,
            _ => {
                let res = apply_porter_duff(src, dst, op);
                lerp_premul(dst, res, cov)
            }
        },
        CompositeMode::Blend(bm) => {
            let s = modulate_premul(src, cov);
            apply_blend_mode(s, dst, bm)
        }
    }
}

/// Composite a solid-color horizontal span onto `dst_row`.
pub fn composite_solid_span(
    dst_row: &mut [u32],
    x: u32,
    len: u32,
    color: u32,
    coverage: u8,
    mode: CompositeMode,
    mask_row: Option<&[u8]>,
) {
    if coverage == 0 || len == 0 {
        return;
    }
    let start = x as usize;
    let end = (start + len as usize).min(dst_row.len());
    if start >= end {
        return;
    }

    match mask_row {
        None => {
            // Fast path: uniform coverage across entire span.
            if matches!(
                mode,
                CompositeMode::PorterDuff(PorterDuffOp::SrcOver)
                    | CompositeMode::Blend(BlendMode::Normal)
            ) {
                let src = modulate_premul(color, coverage);
                let sa = (src >> 24) as u8;
                if sa == 0 {
                    return;
                }
                if sa == 255 {
                    dst_row[start..end].fill(src);
                    return;
                }
                let inv_sa = 255 - sa;
                for dst in &mut dst_row[start..end] {
                    let d = modulate_premul(*dst, inv_sa);
                    *dst = saturating_add_premul(src, d);
                }
                return;
            }
            for dst in &mut dst_row[start..end] {
                *dst = composite_pixel(color, *dst, coverage, mode);
            }
        }
        Some(mask) => {
            let cov32 = u32::from(coverage);
            for (dst, &m) in dst_row[start..end].iter_mut().zip(&mask[start..end]) {
                if m == 0 {
                    continue;
                }
                let eff_cov = if m == 255 {
                    coverage
                } else {
                    div255(cov32 * u32::from(m)) as u8
                };
                if eff_cov > 0 {
                    *dst = composite_pixel(color, *dst, eff_cov, mode);
                }
            }
        }
    }
}

/// Composite a per-pixel shaded horizontal span `src_span` onto `dst_row`.
pub fn composite_shader_span(
    dst_row: &mut [u32],
    x: u32,
    src_span: &[u32],
    coverage: u8,
    mode: CompositeMode,
    mask_row: Option<&[u8]>,
) {
    if coverage == 0 || src_span.is_empty() {
        return;
    }
    let start = x as usize;
    let count = src_span.len().min(dst_row.len().saturating_sub(start));
    if count == 0 {
        return;
    }
    let dst_slice = &mut dst_row[start..start + count];
    let src_slice = &src_span[..count];

    match mask_row {
        None => {
            if matches!(
                mode,
                CompositeMode::PorterDuff(PorterDuffOp::SrcOver)
                    | CompositeMode::Blend(BlendMode::Normal)
            ) {
                if coverage == 255 {
                    for (dst, &src) in dst_slice.iter_mut().zip(src_slice.iter()) {
                        *dst = src_over_premul(src, *dst);
                    }
                } else {
                    for (dst, &src) in dst_slice.iter_mut().zip(src_slice.iter()) {
                        *dst = src_over_premul(modulate_premul(src, coverage), *dst);
                    }
                }
                return;
            }
            for (dst, &src) in dst_slice.iter_mut().zip(src_slice.iter()) {
                *dst = composite_pixel(src, *dst, coverage, mode);
            }
        }
        Some(mask) => {
            let cov32 = u32::from(coverage);
            let mask_slice = &mask[start..start + count];
            for ((dst, &src), &m) in dst_slice
                .iter_mut()
                .zip(src_slice.iter())
                .zip(mask_slice.iter())
            {
                if m == 0 {
                    continue;
                }
                let eff_cov = if m == 255 {
                    coverage
                } else {
                    div255(cov32 * u32::from(m)) as u8
                };
                if eff_cov > 0 {
                    *dst = composite_pixel(src, *dst, eff_cov, mode);
                }
            }
        }
    }
}

/// Composite all RLE spans in `spans` using `shader` into the destination RGBA buffer,
/// honoring both `scissor` and optional anti-aliased [`AlphaMask`] clipping.
#[allow(clippy::too_many_arguments)]
pub fn composite_spans<S: FragmentShader + ?Sized>(
    dst: &mut [u32],
    width: u32,
    height: u32,
    spans: &SpanBuffer,
    shader: &S,
    mode: CompositeMode,
    scissor: ScissorRect,
    mask: Option<&AlphaMask>,
    scratch: &mut Vec<u32>,
) {
    let clip = scissor.intersect(&ScissorRect::full(width, height));
    if clip.is_empty() || spans.is_empty() {
        return;
    }

    let w = width as usize;
    let solid = shader.constant_color();

    for y in clip.y..clip.bottom() {
        let row_spans = spans.row_spans(y);
        if row_spans.is_empty() {
            continue;
        }
        let row_start = y as usize * w;
        let dst_row = &mut dst[row_start..row_start + w];
        let mask_row = mask.map(|m| m.row(y));

        for span in row_spans {
            let Some((cx, clen)) = clip.clip_horizontal(span.x, span.len) else {
                continue;
            };
            if let Some(color) = solid {
                composite_solid_span(dst_row, cx, clen, color, span.coverage, mode, mask_row);
            } else {
                let clen_usize = clen as usize;
                if scratch.len() < clen_usize {
                    scratch.resize(clen_usize, 0);
                }
                let src_buf = &mut scratch[..clen_usize];
                shader.shade_span(cx, y, src_buf);
                composite_shader_span(dst_row, cx, src_buf, span.coverage, mode, mask_row);
            }
        }
    }
}

/// Composite an entire offscreen premultiplied RGBA layer buffer back onto `dst`
/// with group `opacity`, [`CompositeMode`], `scissor`, and optional [`AlphaMask`].
#[allow(clippy::too_many_arguments)]
pub fn composite_layer(
    dst: &mut [u32],
    src: &[u32],
    width: u32,
    height: u32,
    opacity: f32,
    mode: CompositeMode,
    scissor: ScissorRect,
    mask: Option<&AlphaMask>,
) {
    let clip = scissor.intersect(&ScissorRect::full(width, height));
    if clip.is_empty() {
        return;
    }
    let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    if op_u8 == 0 && matches!(mode, CompositeMode::PorterDuff(PorterDuffOp::SrcOver)) {
        return;
    }
    let w = width as usize;
    let x0 = clip.x as usize;
    let x1 = clip.right() as usize;

    for y in clip.y..clip.bottom() {
        let row_start = y as usize * w;
        let dst_row = &mut dst[row_start..row_start + w];
        let src_row = &src[row_start..row_start + w];
        let mask_row = mask.map(|m| m.row(y));
        composite_shader_span(dst_row, clip.x, &src_row[x0..x1], op_u8, mode, mask_row);
    }
}
