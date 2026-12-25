//! 16-Bit Linear-Light Q16 Fixed-Point Compositing, Porter-Duff (13 ops), All 16 W3C Blend
//! Modes (12 Separable + 4 Non-Separable HSL), sRGB ↔ Linear16 LUTs, and Soft-Mask Engine.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.

use std::sync::OnceLock;

use crate::paint::BlendMode;
use crate::renderer::raster_2d::compositor::{CompositeMode, PorterDuffOp};
use crate::renderer::raster_2d::spans::{AlphaMask, ScissorRect, SpanBuffer};

use super::{
    CompositorError, CompositorResult, LinearSurface16, Rgba16Premul, Rgba16Straight,
    validate_surface_dimensions,
};

/// Normalized Q16 unit value representing `1.0` in 16-bit linear-light channels (`65535`).
pub const Q16_ONE: u32 = 65_535;

/// Normalized Q16 half value representing `~0.5` (`32768`).
pub const Q16_HALF: u32 = 32_768;

/// Exact round-to-nearest integer division by `65535` for products `a * b` (`v <= 65535 * 65535`).
///
/// Uses the exact bit-shift identity `((v + 32768) + ((v + 32768) >> 16)) >> 16`, which is
/// mathematically identical to `(v + 32767) / 65535` for every `v` in `0..=65535*65535` with
/// zero hardware division instructions.
#[inline(always)]
pub const fn div65535(v: u32) -> u16 {
    let t = v as u64 + 32_768;
    ((t + (t >> 16)) >> 16) as u16
}

/// Exact round-to-nearest division by `65535` for `u64` intermediates, clamping to `65535`.
#[inline(always)]
pub const fn div65535_u64(v: u64) -> u16 {
    const MAX_PROD: u64 = 65_535 * 65_535;
    if v >= MAX_PROD {
        return u16::MAX;
    }
    let t = v + 32_768;
    ((t + (t >> 16)) >> 16) as u16
}

/// Exact normalized 16-bit multiplication: `round(a * b / 65535)`.
#[inline(always)]
pub const fn mul_norm_u16(a: u16, b: u16) -> u16 {
    div65535((a as u32) * (b as u32))
}

/// Exact 16-bit complement: `65535 - a`.
#[inline(always)]
pub const fn inv_u16(a: u16) -> u16 {
    u16::MAX - a
}

/// Exact integer square root `floor(sqrt(n))` for `u64` (pure integer, zero float).
#[inline]
const fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    // Start with an upper bound `1 << ceil(bits / 2)` for rapid Newton convergence.
    let shift = (64 - n.leading_zeros()).div_ceil(2);
    let mut x = 1u64 << shift;
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

/// Exact integer Q16 square root: `round(sqrt(v / 65535.0) * 65535.0)` in `0..=65535`.
///
/// Used by exact integer Q16 [`BlendMode16::SoftLight`] evaluation (`D(Cb)` for `Cb > 0.25`).
#[inline]
pub const fn isqrt_q16(v: u16) -> u16 {
    if v == 0 {
        return 0;
    }
    if v == u16::MAX {
        return u16::MAX;
    }
    // round(sqrt(v * 65535)) == (floor(sqrt(4 * v * 65535)) + 1) >> 1
    let scaled = 4u64 * (v as u64) * 65_535u64;
    let r = (isqrt_u64(scaled) + 1) >> 1;
    if r > 65_535 { 65_535 } else { r as u16 }
}

/// Premultiply a straight 16-bit linear pixel `(r, g, b, a)` into [`Rgba16Premul`].
#[inline(always)]
pub const fn premultiply_u16(straight: Rgba16Straight) -> Rgba16Premul {
    let a = straight.a;
    if a == u16::MAX {
        return Rgba16Premul {
            r: straight.r,
            g: straight.g,
            b: straight.b,
            a: u16::MAX,
        };
    }
    if a == 0 {
        return Rgba16Premul::TRANSPARENT;
    }
    Rgba16Premul {
        r: mul_norm_u16(straight.r, a),
        g: mul_norm_u16(straight.g, a),
        b: mul_norm_u16(straight.b, a),
        a,
    }
}

/// Unpremultiply a 16-bit linear premultiplied pixel back into [`Rgba16Straight`].
#[inline(always)]
pub const fn unpremultiply_u16(premul: Rgba16Premul) -> Rgba16Straight {
    let a = premul.a;
    if a == 0 {
        return Rgba16Straight::TRANSPARENT;
    }
    if a == u16::MAX {
        return Rgba16Straight {
            r: premul.r,
            g: premul.g,
            b: premul.b,
            a: u16::MAX,
        };
    }
    let a64 = a as u64;
    let half = a64 >> 1;
    let r = ((premul.r as u64) * 65_535 + half) / a64;
    let g = ((premul.g as u64) * 65_535 + half) / a64;
    let b = ((premul.b as u64) * 65_535 + half) / a64;
    Rgba16Straight {
        r: if r > 65_535 { 65_535 } else { r as u16 },
        g: if g > 65_535 { 65_535 } else { g as u16 },
        b: if b > 65_535 { 65_535 } else { b as u16 },
        a,
    }
}

/// Scale all four channels of a premultiplied 16-bit pixel by `factor / 65535`.
#[inline(always)]
pub const fn modulate_premul_16(px: Rgba16Premul, factor: u16) -> Rgba16Premul {
    if factor == u16::MAX {
        return px;
    }
    if factor == 0 || px.a == 0 {
        return Rgba16Premul::TRANSPARENT;
    }
    Rgba16Premul {
        r: mul_norm_u16(px.r, factor),
        g: mul_norm_u16(px.g, factor),
        b: mul_norm_u16(px.b, factor),
        a: mul_norm_u16(px.a, factor),
    }
}

/// Saturating per-channel addition of two 16-bit premultiplied pixels.
#[inline(always)]
pub const fn saturating_add_premul_16(a: Rgba16Premul, b: Rgba16Premul) -> Rgba16Premul {
    Rgba16Premul {
        r: a.r.saturating_add(b.r),
        g: a.g.saturating_add(b.g),
        b: a.b.saturating_add(b.b),
        a: a.a.saturating_add(b.a),
    }
}

/// Linearly interpolate two premultiplied 16-bit pixels: `dst * (1 - t) + src * t` (`t in 0..=65535`).
#[inline(always)]
pub const fn lerp_premul_16(dst: Rgba16Premul, src: Rgba16Premul, t: u16) -> Rgba16Premul {
    if t == 0 {
        return dst;
    }
    if t == u16::MAX {
        return src;
    }
    let inv_t = inv_u16(t);
    let r = div65535_u64((dst.r as u64) * (inv_t as u64) + (src.r as u64) * (t as u64));
    let g = div65535_u64((dst.g as u64) * (inv_t as u64) + (src.g as u64) * (t as u64));
    let b = div65535_u64((dst.b as u64) * (inv_t as u64) + (src.b as u64) * (t as u64));
    let a = div65535_u64((dst.a as u64) * (inv_t as u64) + (src.a as u64) * (t as u64));
    Rgba16Premul { r, g, b, a }
}

// ============================================================================
// Exact sRGB <-> Linear16 Lookup Tables (256 / 4096 / 65536 entries)
// ============================================================================

/// Exact IEC 61966-2-1 sRGB `[0.0, 1.0]` → linear-light `[0.0, 1.0]` in `f64`.
#[inline]
fn iec_srgb_to_linear_f64(c: f64) -> f64 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Exact IEC 61966-2-1 linear-light `[0.0, 1.0]` → sRGB `[0.0, 1.0]` in `f64`.
#[inline]
fn iec_linear_to_srgb_f64(c: f64) -> f64 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Precomputed sRGB ↔ Linear16 lookup tables:
/// - `srgb8_to_linear16`: 256-entry exact decode table (`u8 -> u16`).
/// - `linear16_to_srgb8`: 65,536-entry exact encode table (`u16 -> u8`).
/// - `linear12_to_srgb16`: 4,097-entry fast piecewise-linear LUT for `u16 -> sRGB u16` (12-bit index + 4-bit lerp).
/// - `srgb12_to_linear16`: 4,097-entry fast piecewise-linear LUT for `sRGB u16 -> linear u16`.
#[derive(Debug)]
pub struct LinearSrgbLuts {
    pub srgb8_to_linear16: [u16; 256],
    pub linear16_to_srgb8: Box<[u8; 65_536]>,
    pub linear12_to_srgb16: Box<[u16; 4_097]>,
    pub srgb12_to_linear16: Box<[u16; 4_097]>,
}

impl LinearSrgbLuts {
    /// Build all four LUTs deterministically from the exact IEC 61966-2-1 transfer function.
    pub fn build() -> Self {
        let mut srgb8_to_linear16 = [0u16; 256];
        for (i, slot) in srgb8_to_linear16.iter_mut().enumerate() {
            let s = (i as f64) / 255.0;
            let lin = iec_srgb_to_linear_f64(s);
            *slot = (lin * 65_535.0 + 0.5).clamp(0.0, 65_535.0) as u16;
        }
        srgb8_to_linear16[0] = 0;
        srgb8_to_linear16[255] = u16::MAX;

        let mut linear16_to_srgb8_vec = vec![0u8; 65_536];
        for (i, slot) in linear16_to_srgb8_vec.iter_mut().enumerate() {
            let lin = (i as f64) / 65_535.0;
            let s = iec_linear_to_srgb_f64(lin);
            *slot = (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
        linear16_to_srgb8_vec[0] = 0;
        linear16_to_srgb8_vec[65_535] = 255;
        let linear16_to_srgb8: Box<[u8; 65_536]> = linear16_to_srgb8_vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("vector length is exactly 65536"));

        let mut linear12_to_srgb16_vec = vec![0u16; 4_097];
        let mut srgb12_to_linear16_vec = vec![0u16; 4_097];
        for k in 0..=4_096usize {
            let x = ((k * 16).min(65_535) as f64) / 65_535.0;
            linear12_to_srgb16_vec[k] =
                (iec_linear_to_srgb_f64(x) * 65_535.0 + 0.5).clamp(0.0, 65_535.0) as u16;
            srgb12_to_linear16_vec[k] =
                (iec_srgb_to_linear_f64(x) * 65_535.0 + 0.5).clamp(0.0, 65_535.0) as u16;
        }
        linear12_to_srgb16_vec[0] = 0;
        linear12_to_srgb16_vec[4_096] = u16::MAX;
        srgb12_to_linear16_vec[0] = 0;
        srgb12_to_linear16_vec[4_096] = u16::MAX;

        let linear12_to_srgb16: Box<[u16; 4_097]> = linear12_to_srgb16_vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("vector length is exactly 4097"));
        let srgb12_to_linear16: Box<[u16; 4_097]> = srgb12_to_linear16_vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("vector length is exactly 4097"));

        Self {
            srgb8_to_linear16,
            linear16_to_srgb8,
            linear12_to_srgb16,
            srgb12_to_linear16,
        }
    }

    /// Fast interpolated Linear16 → sRGB16 lookup using the 4096-segment table.
    #[inline(always)]
    pub fn linear16_to_srgb16(&self, v: u16) -> u16 {
        let idx = usize::from(v >> 4);
        let frac = u32::from(v & 0x0F);
        let a = u32::from(self.linear12_to_srgb16[idx]);
        let b = u32::from(self.linear12_to_srgb16[idx + 1]);
        ((a * (16 - frac) + b * frac + 8) >> 4) as u16
    }

    /// Fast interpolated sRGB16 → Linear16 lookup using the 4096-segment table.
    #[inline(always)]
    pub fn srgb16_to_linear16(&self, v: u16) -> u16 {
        let idx = usize::from(v >> 4);
        let frac = u32::from(v & 0x0F);
        let a = u32::from(self.srgb12_to_linear16[idx]);
        let b = u32::from(self.srgb12_to_linear16[idx + 1]);
        ((a * (16 - frac) + b * frac + 8) >> 4) as u16
    }
}

static GLOBAL_LUTS: OnceLock<LinearSrgbLuts> = OnceLock::new();

/// Access the lazily-initialized global [`LinearSrgbLuts`] singleton (thread-safe & WASM-safe).
#[inline]
pub fn global_luts() -> &'static LinearSrgbLuts {
    GLOBAL_LUTS.get_or_init(LinearSrgbLuts::build)
}

/// Decode an 8-bit sRGB channel value to 16-bit linear-light (`0..=65535`) via the 256-entry LUT.
#[inline(always)]
pub fn srgb_u8_to_linear16(v: u8) -> u16 {
    global_luts().srgb8_to_linear16[usize::from(v)]
}

/// Encode a 16-bit linear-light channel (`0..=65535`) to 8-bit sRGB via the 65536-entry LUT.
#[inline(always)]
pub fn linear16_to_srgb_u8(v: u16) -> u8 {
    global_luts().linear16_to_srgb8[usize::from(v)]
}

/// Encode a 16-bit linear-light channel to 16-bit sRGB (`0..=65535`) via the 4096-entry LUT.
#[inline(always)]
pub fn linear16_to_srgb16_fast(v: u16) -> u16 {
    global_luts().linear16_to_srgb16(v)
}

/// Decode a 16-bit sRGB channel to 16-bit linear-light (`0..=65535`) via the 4096-entry LUT.
#[inline(always)]
pub fn srgb16_to_linear16_fast(v: u16) -> u16 {
    global_luts().srgb16_to_linear16(v)
}

/// Decode a normalized sRGB `f32` in `[0.0, 1.0]` to 16-bit linear-light `u16`.
#[inline]
pub fn srgb_f32_to_linear16(v: f32) -> u16 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    if v >= 1.0 {
        return u16::MAX;
    }
    let s16 = (v * 65_535.0 + 0.5) as u16;
    srgb16_to_linear16_fast(s16)
}

/// Encode a 16-bit linear-light `u16` to normalized sRGB `f32` in `[0.0, 1.0]`.
#[inline]
pub fn linear16_to_srgb_f32(v: u16) -> f32 {
    f32::from(linear16_to_srgb16_fast(v)) * (1.0 / 65_535.0)
}

/// Convert a 16-bit linear-light `u16` to normalized `f32` in `[0.0, 1.0]`.
#[inline(always)]
pub fn linear16_to_f32(v: u16) -> f32 {
    f32::from(v) * (1.0 / 65_535.0)
}

/// Convert a normalized linear-light `f32` in `[0.0, 1.0]` to 16-bit `u16` (round-to-nearest).
#[inline(always)]
pub fn f32_to_linear16(v: f32) -> u16 {
    if !v.is_finite() || v <= 0.0 {
        0
    } else if v >= 1.0 {
        u16::MAX
    } else {
        (v * 65_535.0 + 0.5) as u16
    }
}

/// Decode a straight sRGB8 `[r, g, b, a]` pixel into premultiplied linear-light [`Rgba16Premul`].
#[inline]
pub fn srgb_straight_rgba8_to_linear16_premul(rgba: [u8; 4]) -> Rgba16Premul {
    let a8 = rgba[3];
    if a8 == 0 {
        return Rgba16Premul::TRANSPARENT;
    }
    let luts = global_luts();
    let lr = luts.srgb8_to_linear16[usize::from(rgba[0])];
    let lg = luts.srgb8_to_linear16[usize::from(rgba[1])];
    let lb = luts.srgb8_to_linear16[usize::from(rgba[2])];
    if a8 == 255 {
        return Rgba16Premul::opaque(lr, lg, lb);
    }
    let a16 = u16::from(a8) * 257;
    Rgba16Premul {
        r: mul_norm_u16(lr, a16),
        g: mul_norm_u16(lg, a16),
        b: mul_norm_u16(lb, a16),
        a: a16,
    }
}

/// Decode a premultiplied sRGB8 `[r, g, b, a]` pixel into premultiplied linear-light [`Rgba16Premul`].
///
/// Unpremultiplies in sRGB space first (because legacy 8-bit buffers store `sRGB(C) * A`),
/// decodes the straight sRGB channels to linear light, and re-premultiplies in linear space.
#[inline]
pub fn srgb_premul_rgba8_to_linear16_premul(rgba: [u8; 4]) -> Rgba16Premul {
    let a8 = rgba[3];
    if a8 == 0 {
        return Rgba16Premul::TRANSPARENT;
    }
    if a8 == 255 {
        return srgb_straight_rgba8_to_linear16_premul(rgba);
    }
    let a32 = u32::from(a8);
    let half = a32 >> 1;
    let sr = ((u32::from(rgba[0]) * 255 + half) / a32).min(255) as u8;
    let sg = ((u32::from(rgba[1]) * 255 + half) / a32).min(255) as u8;
    let sb = ((u32::from(rgba[2]) * 255 + half) / a32).min(255) as u8;
    srgb_straight_rgba8_to_linear16_premul([sr, sg, sb, a8])
}

/// Encode a premultiplied linear-light [`Rgba16Premul`] to straight sRGB8 `[r, g, b, a]`.
#[inline]
pub fn linear16_premul_to_srgb_straight_rgba8(px: Rgba16Premul) -> [u8; 4] {
    if px.a == 0 {
        return [0, 0, 0, 0];
    }
    let luts = global_luts();
    if px.a == u16::MAX {
        return [
            luts.linear16_to_srgb8[usize::from(px.r)],
            luts.linear16_to_srgb8[usize::from(px.g)],
            luts.linear16_to_srgb8[usize::from(px.b)],
            255,
        ];
    }
    let st = unpremultiply_u16(px);
    let a8 = ((u32::from(st.a) * 255 + 32_768) / 65_535) as u8;
    [
        luts.linear16_to_srgb8[usize::from(st.r)],
        luts.linear16_to_srgb8[usize::from(st.g)],
        luts.linear16_to_srgb8[usize::from(st.b)],
        a8,
    ]
}

/// Encode a premultiplied linear-light [`Rgba16Premul`] to premultiplied sRGB8 `[r, g, b, a]`.
#[inline]
pub fn linear16_premul_to_srgb_premul_rgba8(px: Rgba16Premul) -> [u8; 4] {
    let [sr, sg, sb, sa] = linear16_premul_to_srgb_straight_rgba8(px);
    if sa == 0 {
        return [0, 0, 0, 0];
    }
    if sa == 255 {
        return [sr, sg, sb, 255];
    }
    let a32 = u32::from(sa);
    let r = u32::from(sr) * a32 + 128;
    let g = u32::from(sg) * a32 + 128;
    let b = u32::from(sb) * a32 + 128;
    [
        ((r + (r >> 8)) >> 8) as u8,
        ((g + (g >> 8)) >> 8) as u8,
        ((b + (b >> 8)) >> 8) as u8,
        sa,
    ]
}

// ============================================================================
// Porter-Duff 13 Operators (16-Bit Linear-Light Q16 Fixed-Point)
// ============================================================================

/// All 13 standard Porter-Duff alpha compositing operators for 16-bit linear-light surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PorterDuffOp16 {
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

impl PorterDuffOp16 {
    /// Complete list of all 13 Porter-Duff operators.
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

impl From<PorterDuffOp> for PorterDuffOp16 {
    #[inline]
    fn from(op: PorterDuffOp) -> Self {
        match op {
            PorterDuffOp::Clear => Self::Clear,
            PorterDuffOp::Src => Self::Src,
            PorterDuffOp::Dst => Self::Dst,
            PorterDuffOp::SrcOver => Self::SrcOver,
            PorterDuffOp::DstOver => Self::DstOver,
            PorterDuffOp::SrcIn => Self::SrcIn,
            PorterDuffOp::DstIn => Self::DstIn,
            PorterDuffOp::SrcOut => Self::SrcOut,
            PorterDuffOp::DstOut => Self::DstOut,
            PorterDuffOp::SrcAtop => Self::SrcAtop,
            PorterDuffOp::DstAtop => Self::DstAtop,
            PorterDuffOp::Xor => Self::Xor,
            PorterDuffOp::Plus => Self::Plus,
        }
    }
}

impl From<PorterDuffOp16> for PorterDuffOp {
    #[inline]
    fn from(op: PorterDuffOp16) -> Self {
        match op {
            PorterDuffOp16::Clear => Self::Clear,
            PorterDuffOp16::Src => Self::Src,
            PorterDuffOp16::Dst => Self::Dst,
            PorterDuffOp16::SrcOver => Self::SrcOver,
            PorterDuffOp16::DstOver => Self::DstOver,
            PorterDuffOp16::SrcIn => Self::SrcIn,
            PorterDuffOp16::DstIn => Self::DstIn,
            PorterDuffOp16::SrcOut => Self::SrcOut,
            PorterDuffOp16::DstOut => Self::DstOut,
            PorterDuffOp16::SrcAtop => Self::SrcAtop,
            PorterDuffOp16::DstAtop => Self::DstAtop,
            PorterDuffOp16::Xor => Self::Xor,
            PorterDuffOp16::Plus => Self::Plus,
        }
    }
}

/// Fast premultiplied 16-bit `SrcOver`: `src + dst * (1 - src.a)`.
#[inline(always)]
pub const fn src_over_premul_16(src: Rgba16Premul, dst: Rgba16Premul) -> Rgba16Premul {
    if src.a == u16::MAX {
        return src;
    }
    if src.a == 0 {
        return dst;
    }
    if dst.a == 0 {
        return src;
    }
    let inv_sa = inv_u16(src.a);
    Rgba16Premul {
        r: src.r.saturating_add(mul_norm_u16(dst.r, inv_sa)),
        g: src.g.saturating_add(mul_norm_u16(dst.g, inv_sa)),
        b: src.b.saturating_add(mul_norm_u16(dst.b, inv_sa)),
        a: src.a.saturating_add(mul_norm_u16(dst.a, inv_sa)),
    }
}

/// Exact two-term premultiplied linear combination: `(src * fa + dst * fb) / 65535`, clamped to `65535`.
#[inline(always)]
const fn combine_premul_16(src: Rgba16Premul, fa: u16, dst: Rgba16Premul, fb: u16) -> Rgba16Premul {
    let fa64 = fa as u64;
    let fb64 = fb as u64;
    Rgba16Premul {
        r: div65535_u64((src.r as u64) * fa64 + (dst.r as u64) * fb64),
        g: div65535_u64((src.g as u64) * fa64 + (dst.g as u64) * fb64),
        b: div65535_u64((src.b as u64) * fa64 + (dst.b as u64) * fb64),
        a: div65535_u64((src.a as u64) * fa64 + (dst.a as u64) * fb64),
    }
}

/// Apply any of the 13 Porter-Duff operators to premultiplied 16-bit linear `(src, dst)` pixels.
#[inline(always)]
pub const fn apply_porter_duff_16(
    src: Rgba16Premul,
    dst: Rgba16Premul,
    op: PorterDuffOp16,
) -> Rgba16Premul {
    match op {
        PorterDuffOp16::Clear => Rgba16Premul::TRANSPARENT,
        PorterDuffOp16::Src => src,
        PorterDuffOp16::Dst => dst,
        PorterDuffOp16::SrcOver => src_over_premul_16(src, dst),
        PorterDuffOp16::DstOver => src_over_premul_16(dst, src),
        PorterDuffOp16::SrcIn => modulate_premul_16(src, dst.a),
        PorterDuffOp16::DstIn => modulate_premul_16(dst, src.a),
        PorterDuffOp16::SrcOut => modulate_premul_16(src, inv_u16(dst.a)),
        PorterDuffOp16::DstOut => modulate_premul_16(dst, inv_u16(src.a)),
        PorterDuffOp16::SrcAtop => combine_premul_16(src, dst.a, dst, inv_u16(src.a)),
        PorterDuffOp16::DstAtop => combine_premul_16(dst, src.a, src, inv_u16(dst.a)),
        PorterDuffOp16::Xor => combine_premul_16(src, inv_u16(dst.a), dst, inv_u16(src.a)),
        PorterDuffOp16::Plus => saturating_add_premul_16(src, dst),
    }
}

// ============================================================================
// W3C Compositing & Blending Level 1: All 16 Blend Modes (Integer Q16)
// ============================================================================

/// Complete set of all 16 W3C Compositing & Blending Level 1 blend modes:
/// 12 separable modes + 4 non-separable HSL modes (`Hue`, `Saturation`, `Color`, `Luminosity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendMode16 {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl BlendMode16 {
    /// All 16 W3C Compositing & Blending Level 1 blend modes.
    pub const ALL: [Self; 16] = [
        Self::Normal,
        Self::Multiply,
        Self::Screen,
        Self::Overlay,
        Self::Darken,
        Self::Lighten,
        Self::ColorDodge,
        Self::ColorBurn,
        Self::HardLight,
        Self::SoftLight,
        Self::Difference,
        Self::Exclusion,
        Self::Hue,
        Self::Saturation,
        Self::Color,
        Self::Luminosity,
    ];

    /// The 12 separable per-channel blend modes.
    pub const SEPARABLE: [Self; 12] = [
        Self::Normal,
        Self::Multiply,
        Self::Screen,
        Self::Overlay,
        Self::Darken,
        Self::Lighten,
        Self::ColorDodge,
        Self::ColorBurn,
        Self::HardLight,
        Self::SoftLight,
        Self::Difference,
        Self::Exclusion,
    ];

    /// The 4 non-separable HSL blend modes.
    pub const NON_SEPARABLE: [Self; 4] =
        [Self::Hue, Self::Saturation, Self::Color, Self::Luminosity];

    /// Returns `true` if this mode operates independently on each RGB channel.
    #[inline(always)]
    pub const fn is_separable(self) -> bool {
        !matches!(
            self,
            Self::Hue | Self::Saturation | Self::Color | Self::Luminosity
        )
    }

    /// Standard CSS `mix-blend-mode` identifier string.
    pub const fn css_name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Multiply => "multiply",
            Self::Screen => "screen",
            Self::Overlay => "overlay",
            Self::Darken => "darken",
            Self::Lighten => "lighten",
            Self::ColorDodge => "color-dodge",
            Self::ColorBurn => "color-burn",
            Self::HardLight => "hard-light",
            Self::SoftLight => "soft-light",
            Self::Difference => "difference",
            Self::Exclusion => "exclusion",
            Self::Hue => "hue",
            Self::Saturation => "saturation",
            Self::Color => "color",
            Self::Luminosity => "luminosity",
        }
    }
}

impl From<BlendMode> for BlendMode16 {
    #[inline]
    fn from(mode: BlendMode) -> Self {
        match mode {
            BlendMode::Normal => Self::Normal,
            BlendMode::Multiply => Self::Multiply,
            BlendMode::Screen => Self::Screen,
            BlendMode::Overlay => Self::Overlay,
            BlendMode::Darken => Self::Darken,
            BlendMode::Lighten => Self::Lighten,
            BlendMode::ColorDodge => Self::ColorDodge,
            BlendMode::ColorBurn => Self::ColorBurn,
            BlendMode::HardLight => Self::HardLight,
            BlendMode::SoftLight => Self::SoftLight,
            BlendMode::Difference => Self::Difference,
            BlendMode::Exclusion => Self::Exclusion,
        }
    }
}

/// Unified 16-bit compositing operator: either a Porter-Duff op or a W3C 16-mode blend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompositeMode16 {
    PorterDuff(PorterDuffOp16),
    Blend(BlendMode16),
}

impl Default for CompositeMode16 {
    #[inline]
    fn default() -> Self {
        Self::PorterDuff(PorterDuffOp16::SrcOver)
    }
}

impl From<PorterDuffOp16> for CompositeMode16 {
    #[inline]
    fn from(op: PorterDuffOp16) -> Self {
        Self::PorterDuff(op)
    }
}

impl From<PorterDuffOp> for CompositeMode16 {
    #[inline]
    fn from(op: PorterDuffOp) -> Self {
        Self::PorterDuff(PorterDuffOp16::from(op))
    }
}

impl From<BlendMode16> for CompositeMode16 {
    #[inline]
    fn from(mode: BlendMode16) -> Self {
        if mode == BlendMode16::Normal {
            Self::PorterDuff(PorterDuffOp16::SrcOver)
        } else {
            Self::Blend(mode)
        }
    }
}

impl From<BlendMode> for CompositeMode16 {
    #[inline]
    fn from(mode: BlendMode) -> Self {
        Self::from(BlendMode16::from(mode))
    }
}

impl From<CompositeMode> for CompositeMode16 {
    #[inline]
    fn from(mode: CompositeMode) -> Self {
        match mode {
            CompositeMode::PorterDuff(op) => Self::PorterDuff(PorterDuffOp16::from(op)),
            CompositeMode::Blend(bm) => Self::from(BlendMode16::from(bm)),
        }
    }
}

/// Exact integer Q16 HardLight helper (`cb` = backdrop, `cs` = source, both in `0..=65535`).
#[inline(always)]
const fn hard_light_q16(cb: u16, cs: u16) -> u16 {
    let cb64 = cb as u64;
    let cs64 = cs as u64;
    if cs <= 32_767 {
        // 2 * cb * cs / 65535
        div65535_u64(2 * cb64 * cs64)
    } else {
        // 65535 - 2 * (65535 - cb) * (65535 - cs) / 65535
        let inv_cb = 65_535 - cb64;
        let inv_cs = 65_535 - cs64;
        let term = div65535_u64(2 * inv_cb * inv_cs);
        u16::MAX - term
    }
}

/// Exact integer Q16 SoftLight helper per W3C Compositing & Blending Level 1 Section 10.1.
#[inline]
const fn soft_light_q16(cb: u16, cs: u16) -> u16 {
    const S: i64 = 65_535;
    let cb_i = cb as i64;
    let cs_i = cs as i64;
    if cs <= 32_767 {
        // cb - (1 - 2*cs) * cb * (1 - cb)
        let factor = S - 2 * cs_i; // in [1, 65535]
        let cb_term = ((cb_i * (S - cb_i)) + (S >> 1)) / S; // cb*(1-cb) in Q16
        let delta = ((factor * cb_term) + (S >> 1)) / S;
        let res = cb_i - delta;
        if res < 0 {
            0
        } else if res > S {
            u16::MAX
        } else {
            res as u16
        }
    } else {
        // D(cb):
        //   if cb <= 0.25: ((16 * cb - 12) * cb + 4) * cb
        //   else:          sqrt(cb)
        let d_i: i64 = if cb <= 16_383 {
            // t1 = 16*cb - 12*S  (scaled by S)
            let t1 = 16 * cb_i - 12 * S;
            // t2 = (t1 * cb / S) + 4*S
            let t2 = (t1 * cb_i) / S + 4 * S;
            // d = (t2 * cb + S/2) / S
            let d = (t2 * cb_i + (S >> 1)) / S;
            if d < 0 {
                0
            } else if d > S {
                S
            } else {
                d
            }
        } else {
            isqrt_q16(cb) as i64
        };
        // cb + (2*cs - 1) * (D(cb) - cb)
        let factor = 2 * cs_i - S; // in [1, 65535]
        let diff = d_i - cb_i;
        let prod = factor * diff;
        let delta = if prod >= 0 {
            (prod + (S >> 1)) / S
        } else {
            (prod - (S >> 1)) / S
        };
        let res = cb_i + delta;
        if res < 0 {
            0
        } else if res > S {
            u16::MAX
        } else {
            res as u16
        }
    }
}

/// Evaluate any of the 12 separable W3C blend functions `B(cb, cs)` in exact Q16 integer arithmetic.
#[inline]
pub const fn blend_channel_separable_q16(cb: u16, cs: u16, mode: BlendMode16) -> u16 {
    match mode {
        BlendMode16::Normal => cs,
        BlendMode16::Multiply => mul_norm_u16(cb, cs),
        BlendMode16::Screen => {
            let prod = mul_norm_u16(cb, cs);
            (cb as u32 + cs as u32 - prod as u32) as u16
        }
        BlendMode16::Overlay => hard_light_q16(cs, cb),
        BlendMode16::Darken => {
            if cb < cs {
                cb
            } else {
                cs
            }
        }
        BlendMode16::Lighten => {
            if cb > cs {
                cb
            } else {
                cs
            }
        }
        BlendMode16::ColorDodge => {
            if cb == 0 {
                0
            } else if cs == u16::MAX {
                u16::MAX
            } else {
                let denom = (u16::MAX - cs) as u64;
                let num = (cb as u64) * 65_535 + (denom >> 1);
                let q = num / denom;
                if q > 65_535 { u16::MAX } else { q as u16 }
            }
        }
        BlendMode16::ColorBurn => {
            if cb == u16::MAX {
                u16::MAX
            } else if cs == 0 {
                0
            } else {
                let denom = cs as u64;
                let num = ((u16::MAX - cb) as u64) * 65_535 + (denom >> 1);
                let q = num / denom;
                if q >= 65_535 {
                    0
                } else {
                    u16::MAX - (q as u16)
                }
            }
        }
        BlendMode16::HardLight => hard_light_q16(cb, cs),
        BlendMode16::SoftLight => soft_light_q16(cb, cs),
        BlendMode16::Difference => cb.abs_diff(cs),
        BlendMode16::Exclusion => {
            let prod2 = 2u64 * (cb as u64) * (cs as u64);
            let sub = ((prod2 + 32_767) / 65_535) as i64;
            let res = (cb as i64) + (cs as i64) - sub;
            if res < 0 {
                0
            } else if res > 65_535 {
                u16::MAX
            } else {
                res as u16
            }
        }
        // Non-separable modes should go through `blend_nonseparable_q16`; fallback to source.
        BlendMode16::Hue
        | BlendMode16::Saturation
        | BlendMode16::Color
        | BlendMode16::Luminosity => cs,
    }
}

/// W3C Compositing & Blending Level 1 `Lum(C) = 0.3*R + 0.59*G + 0.11*B` in signed Q16 (`0..=65535`).
#[inline(always)]
const fn w3c_lum_i64(c: [i64; 3]) -> i64 {
    let raw = 30 * c[0] + 59 * c[1] + 11 * c[2];
    if raw >= 0 {
        (raw + 50) / 100
    } else {
        (raw - 50) / 100
    }
}

/// W3C `Sat(C) = max(R, G, B) - min(R, G, B)` in signed Q16.
#[inline(always)]
const fn w3c_sat_i64(c: [i64; 3]) -> i64 {
    let max_v = if c[0] >= c[1] && c[0] >= c[2] {
        c[0]
    } else if c[1] >= c[2] {
        c[1]
    } else {
        c[2]
    };
    let min_v = if c[0] <= c[1] && c[0] <= c[2] {
        c[0]
    } else if c[1] <= c[2] {
        c[1]
    } else {
        c[2]
    };
    max_v - min_v
}

/// Signed round-to-nearest integer division (`denom > 0`).
#[inline(always)]
const fn div_round_i64(num: i64, denom: i64) -> i64 {
    let half = denom >> 1;
    if num >= 0 {
        (num + half) / denom
    } else {
        (num - half) / denom
    }
}

/// Clamp a signed Q16 value to `0..=65535`.
#[inline(always)]
const fn clamp_i64_to_u16(v: i64) -> u16 {
    if v <= 0 {
        0
    } else if v >= 65_535 {
        u16::MAX
    } else {
        v as u16
    }
}

/// W3C `ClipColor(C)` in signed Q16 (`0..=65535`).
#[inline]
const fn w3c_clip_color_i64(mut c: [i64; 3]) -> [u16; 3] {
    const S: i64 = 65_535;
    let l = w3c_lum_i64(c);
    let n = if c[0] <= c[1] && c[0] <= c[2] {
        c[0]
    } else if c[1] <= c[2] {
        c[1]
    } else {
        c[2]
    };
    let x = if c[0] >= c[1] && c[0] >= c[2] {
        c[0]
    } else if c[1] >= c[2] {
        c[1]
    } else {
        c[2]
    };

    if n < 0 {
        let denom = l - n;
        if denom > 0 {
            c[0] = l + div_round_i64((c[0] - l) * l, denom);
            c[1] = l + div_round_i64((c[1] - l) * l, denom);
            c[2] = l + div_round_i64((c[2] - l) * l, denom);
        }
    }
    if x > S {
        let denom = x - l;
        if denom > 0 {
            let s_minus_l = S - l;
            c[0] = l + div_round_i64((c[0] - l) * s_minus_l, denom);
            c[1] = l + div_round_i64((c[1] - l) * s_minus_l, denom);
            c[2] = l + div_round_i64((c[2] - l) * s_minus_l, denom);
        }
    }

    [
        clamp_i64_to_u16(c[0]),
        clamp_i64_to_u16(c[1]),
        clamp_i64_to_u16(c[2]),
    ]
}

/// W3C `SetLum(C, l)` in signed Q16.
#[inline]
const fn w3c_set_lum_i64(c: [i64; 3], l: i64) -> [u16; 3] {
    let d = l - w3c_lum_i64(c);
    w3c_clip_color_i64([c[0] + d, c[1] + d, c[2] + d])
}

/// W3C `SetSat(C, s)` in signed Q16.
#[inline]
const fn w3c_set_sat_i64(c: [i64; 3], s: i64) -> [i64; 3] {
    // Identify (min_idx, mid_idx, max_idx) ordering of the 3 channels.
    let (min_i, mid_i, max_i) = if c[0] <= c[1] {
        if c[1] <= c[2] {
            (0, 1, 2)
        } else if c[0] <= c[2] {
            (0, 2, 1)
        } else {
            (2, 0, 1)
        }
    } else if c[0] <= c[2] {
        (1, 0, 2)
    } else if c[1] <= c[2] {
        (1, 2, 0)
    } else {
        (2, 1, 0)
    };

    let mut out = [0i64; 3];
    let span = c[max_i] - c[min_i];
    if span > 0 {
        out[mid_i] = div_round_i64((c[mid_i] - c[min_i]) * s, span);
        out[max_i] = s;
    }
    out
}

/// Evaluate the 4 non-separable W3C HSL blend modes (`Hue`, `Saturation`, `Color`, `Luminosity`)
/// in exact Q16 fixed-point arithmetic.
#[inline]
pub const fn blend_nonseparable_q16(cb: [u16; 3], cs: [u16; 3], mode: BlendMode16) -> [u16; 3] {
    let cb_i = [cb[0] as i64, cb[1] as i64, cb[2] as i64];
    let cs_i = [cs[0] as i64, cs[1] as i64, cs[2] as i64];
    match mode {
        BlendMode16::Hue => {
            let sat_b = w3c_sat_i64(cb_i);
            let lum_b = w3c_lum_i64(cb_i);
            w3c_set_lum_i64(w3c_set_sat_i64(cs_i, sat_b), lum_b)
        }
        BlendMode16::Saturation => {
            let sat_s = w3c_sat_i64(cs_i);
            let lum_b = w3c_lum_i64(cb_i);
            w3c_set_lum_i64(w3c_set_sat_i64(cb_i, sat_s), lum_b)
        }
        BlendMode16::Color => {
            let lum_b = w3c_lum_i64(cb_i);
            w3c_set_lum_i64(cs_i, lum_b)
        }
        BlendMode16::Luminosity => {
            let lum_s = w3c_lum_i64(cs_i);
            w3c_set_lum_i64(cb_i, lum_s)
        }
        _ => [
            blend_channel_separable_q16(cb[0], cs[0], mode),
            blend_channel_separable_q16(cb[1], cs[1], mode),
            blend_channel_separable_q16(cb[2], cs[2], mode),
        ],
    }
}

/// Apply any of the 16 W3C [`BlendMode16`]s to premultiplied 16-bit linear `(src, dst)` pixels
/// using exact Q16 fixed-point arithmetic and the general W3C compositing equation:
///
/// - `Co = (1 - da) * S + (1 - sa) * D + sa * da * B(Cb, Cs)`
/// - `ao = sa + da - sa * da`
#[inline]
pub const fn apply_blend_mode_16(
    src: Rgba16Premul,
    dst: Rgba16Premul,
    mode: BlendMode16,
) -> Rgba16Premul {
    if matches!(mode, BlendMode16::Normal) {
        return src_over_premul_16(src, dst);
    }
    if src.a == 0 {
        return dst;
    }
    if dst.a == 0 {
        return src;
    }

    // Fast opaque path: sa == 65535 && da == 65535 -> Co = B(D, S), ao = 65535.
    if src.a == u16::MAX && dst.a == u16::MAX {
        let [br, bg, bb] = if mode.is_separable() {
            [
                blend_channel_separable_q16(dst.r, src.r, mode),
                blend_channel_separable_q16(dst.g, src.g, mode),
                blend_channel_separable_q16(dst.b, src.b, mode),
            ]
        } else {
            blend_nonseparable_q16([dst.r, dst.g, dst.b], [src.r, src.g, src.b], mode)
        };
        return Rgba16Premul::opaque(br, bg, bb);
    }

    // General translucent path: unpremultiply to straight Cb and Cs in Q16.
    let cs = unpremultiply_u16(src);
    let cb = unpremultiply_u16(dst);

    let [br, bg, bb] = if mode.is_separable() {
        [
            blend_channel_separable_q16(cb.r, cs.r, mode),
            blend_channel_separable_q16(cb.g, cs.g, mode),
            blend_channel_separable_q16(cb.b, cs.b, mode),
        ]
    } else {
        blend_nonseparable_q16([cb.r, cb.g, cb.b], [cs.r, cs.g, cs.b], mode)
    };

    let sa = src.a as u64;
    let da = dst.a as u64;
    let inv_da = (u16::MAX - dst.a) as u64;
    let inv_sa = (u16::MAX - src.a) as u64;
    let sa_da = div65535_u64(sa * da) as u64;

    let out_a = src.a.saturating_add(mul_norm_u16(dst.a, inv_u16(src.a)));
    let out_r =
        div65535_u64(inv_da * (src.r as u64) + inv_sa * (dst.r as u64) + sa_da * (br as u64));
    let out_g =
        div65535_u64(inv_da * (src.g as u64) + inv_sa * (dst.g as u64) + sa_da * (bg as u64));
    let out_b =
        div65535_u64(inv_da * (src.b as u64) + inv_sa * (dst.b as u64) + sa_da * (bb as u64));

    Rgba16Premul::new_clamped(out_r, out_g, out_b, out_a)
}

/// Composite a single 16-bit premultiplied `src` pixel over `dst` with 16-bit coverage `cov` (`0..=65535`).
#[inline]
pub const fn composite_pixel_16(
    src: Rgba16Premul,
    dst: Rgba16Premul,
    cov: u16,
    mode: CompositeMode16,
) -> Rgba16Premul {
    if cov == 0 {
        return dst;
    }
    match mode {
        CompositeMode16::PorterDuff(op) => match op {
            PorterDuffOp16::SrcOver => {
                let s = modulate_premul_16(src, cov);
                src_over_premul_16(s, dst)
            }
            PorterDuffOp16::DstOver => {
                let s = modulate_premul_16(src, cov);
                src_over_premul_16(dst, s)
            }
            PorterDuffOp16::Plus => {
                let s = modulate_premul_16(src, cov);
                saturating_add_premul_16(s, dst)
            }
            PorterDuffOp16::Dst => dst,
            _ => {
                let res = apply_porter_duff_16(src, dst, op);
                lerp_premul_16(dst, res, cov)
            }
        },
        CompositeMode16::Blend(bm) => {
            let s = modulate_premul_16(src, cov);
            apply_blend_mode_16(s, dst, bm)
        }
    }
}

/// Composite `src` over `dst` with coverage `cov` and an additional 16-bit mask value `mask`.
#[inline]
pub const fn composite_pixel_masked_16(
    src: Rgba16Premul,
    dst: Rgba16Premul,
    cov: u16,
    mask: u16,
    mode: CompositeMode16,
) -> Rgba16Premul {
    if cov == 0 || mask == 0 {
        return dst;
    }
    let eff = mul_norm_u16(cov, mask);
    composite_pixel_16(src, dst, eff, mode)
}

// ============================================================================
// Exact Soft Masking (MaskMode::Alpha & MaskMode::Luminance)
// ============================================================================

/// Interpretation mode for deriving an opacity mask from a raster surface (CSS/SVG/PDF `mask-mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MaskMode {
    /// Use the mask pixel's alpha channel directly (`m = mask.a`).
    #[default]
    Alpha,
    /// Use the mask pixel's Rec. 709 linear-light luminance weighted by alpha
    /// (`m = 0.2126 * R_premul + 0.7152 * G_premul + 0.0722 * B_premul`).
    Luminance,
}

/// Dense 16-bit anti-aliased soft mask (`0..=65535` per pixel) supporting both
/// [`MaskMode::Alpha`] and [`MaskMode::Luminance`] derivation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoftMask16 {
    width: u32,
    height: u32,
    data: Vec<u16>,
}

impl SoftMask16 {
    /// Create a fully opaque (`65535`) soft mask.
    pub fn full(width: u32, height: u32) -> CompositorResult<Self> {
        let count = validate_surface_dimensions(width, height)?;
        Ok(Self {
            width,
            height,
            data: vec![u16::MAX; count],
        })
    }

    /// Create a fully transparent (`0`) soft mask.
    pub fn empty(width: u32, height: u32) -> CompositorResult<Self> {
        let count = validate_surface_dimensions(width, height)?;
        Ok(Self {
            width,
            height,
            data: vec![0; count],
        })
    }

    /// Construct from raw 16-bit mask values after validating exact dimensions.
    pub fn from_raw(width: u32, height: u32, data: Vec<u16>) -> CompositorResult<Self> {
        let count = validate_surface_dimensions(width, height)?;
        if data.len() != count {
            return Err(CompositorError::BufferLengthMismatch {
                expected: count,
                actual: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Derive a 16-bit soft mask from a [`LinearSurface16`] using [`MaskMode::Alpha`] or
    /// [`MaskMode::Luminance`].
    ///
    /// For [`MaskMode::Luminance`], premultiplied linear RGB already carries the pixel alpha
    /// factor: `0.2126 * (R * A) + 0.7152 * (G * A) + 0.0722 * (B * A) = Lum(RGB) * A`,
    /// matching SVG/CSS `mask-type: luminance` in linear-light space.
    pub fn from_surface(surface: &LinearSurface16, mode: MaskMode) -> Self {
        let mut data = Vec::with_capacity(surface.pixel_count());
        match mode {
            MaskMode::Alpha => {
                for &px in surface.pixels() {
                    data.push(px.a);
                }
            }
            MaskMode::Luminance => {
                for &px in surface.pixels() {
                    data.push(px.linear_luminance());
                }
            }
        }
        Self {
            width: surface.width(),
            height: surface.height(),
            data,
        }
    }

    /// Promote an 8-bit [`AlphaMask`] to a 16-bit [`SoftMask16`] (`v * 257`).
    pub fn from_alpha_mask(mask: &AlphaMask) -> Self {
        let data = mask.data().iter().map(|&v| u16::from(v) * 257).collect();
        Self {
            width: mask.width(),
            height: mask.height(),
            data,
        }
    }

    /// Materialize an RLE [`SpanBuffer`] directly into a 16-bit [`SoftMask16`].
    pub fn from_spans(spans: &SpanBuffer) -> CompositorResult<Self> {
        let mut mask = Self::empty(spans.width(), spans.height())?;
        let w = spans.width() as usize;
        for (y, row_spans) in spans.non_empty_rows() {
            let row = &mut mask.data[y as usize * w..(y as usize + 1) * w];
            for span in row_spans {
                let start = span.x as usize;
                let end = (span.x_end() as usize).min(w);
                row[start..end].fill(u16::from(span.coverage) * 257);
            }
        }
        Ok(mask)
    }

    #[inline(always)]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[inline(always)]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[inline(always)]
    pub fn data(&self) -> &[u16] {
        &self.data
    }

    #[inline(always)]
    pub fn data_mut(&mut self) -> &mut [u16] {
        &mut self.data
    }

    /// Access scanline `y` if in bounds.
    #[inline]
    pub fn row(&self, y: u32) -> Option<&[u16]> {
        if y >= self.height {
            return None;
        }
        let w = self.width as usize;
        let start = y as usize * w;
        Some(&self.data[start..start + w])
    }

    /// Sample mask opacity at `(x, y)` (returns `0` if out of bounds).
    #[inline]
    pub fn sample(&self, x: u32, y: u32) -> u16 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        self.data[y as usize * self.width as usize + x as usize]
    }

    /// Sample mask opacity at signed coordinates `(x, y)` (returns `0` if out of bounds).
    #[inline]
    pub fn sample_signed(&self, x: i32, y: i32) -> u16 {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return 0;
        }
        self.data[y as usize * self.width as usize + x as usize]
    }

    /// Write a mask value at `(x, y)` if in bounds.
    #[inline]
    pub fn set(&mut self, x: u32, y: u32, value: u16) {
        if x < self.width && y < self.height {
            let idx = y as usize * self.width as usize + x as usize;
            self.data[idx] = value;
        }
    }

    /// Invert every mask sample (`m = 65535 - m`).
    pub fn invert_in_place(&mut self) {
        for m in &mut self.data {
            *m = inv_u16(*m);
        }
    }

    /// Intersect this mask in-place with another same-sized soft mask (`m = m * other / 65535`).
    pub fn intersect_in_place(&mut self, other: &Self) -> CompositorResult<()> {
        if self.width != other.width || self.height != other.height {
            return Err(CompositorError::DimensionMismatch {
                expected_w: self.width,
                expected_h: self.height,
                actual_w: other.width,
                actual_h: other.height,
            });
        }
        for (dst, &src) in self.data.iter_mut().zip(other.data.iter()) {
            *dst = mul_norm_u16(*dst, src);
        }
        Ok(())
    }

    /// Mean normalized mask opacity in `[0.0, 1.0]`.
    pub fn mean_opacity(&self) -> f64 {
        if self.data.is_empty() {
            return 0.0;
        }
        let sum: u64 = self.data.iter().map(|&v| u64::from(v)).sum();
        (sum as f64) / (self.data.len() as f64 * 65_535.0)
    }
}

/// Modulate every pixel in `surface` in-place by `mask` positioned at `(mask_offset_x, mask_offset_y)`.
pub fn apply_soft_mask_in_place(
    surface: &mut LinearSurface16,
    mask: &SoftMask16,
    mask_offset_x: i32,
    mask_offset_y: i32,
) {
    let h = surface.height();
    for y in 0..h {
        let my = y as i32 - mask_offset_y;
        let row = surface.row_mut(y);
        if my < 0 || my >= mask.height() as i32 {
            row.fill(Rgba16Premul::TRANSPARENT);
            continue;
        }
        for (x, px) in row.iter_mut().enumerate() {
            let mx = x as i32 - mask_offset_x;
            let m = mask.sample_signed(mx, my);
            *px = modulate_premul_16(*px, m);
        }
    }
}

// ============================================================================
// Scanline & Surface Compositors (16-Bit Linear-Light)
// ============================================================================

/// Composite a solid 16-bit linear-light horizontal span onto `dst_row`.
pub fn composite_span_solid_16(
    dst_row: &mut [Rgba16Premul],
    x: u32,
    len: u32,
    color: Rgba16Premul,
    coverage: u16,
    mode: CompositeMode16,
    mask_row: Option<&[u16]>,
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
            if matches!(
                mode,
                CompositeMode16::PorterDuff(PorterDuffOp16::SrcOver)
                    | CompositeMode16::Blend(BlendMode16::Normal)
            ) {
                let src = modulate_premul_16(color, coverage);
                if src.a == 0 {
                    return;
                }
                if src.a == u16::MAX {
                    dst_row[start..end].fill(src);
                    return;
                }
                let inv_sa = inv_u16(src.a);
                for dst in &mut dst_row[start..end] {
                    *dst = Rgba16Premul {
                        r: src.r.saturating_add(mul_norm_u16(dst.r, inv_sa)),
                        g: src.g.saturating_add(mul_norm_u16(dst.g, inv_sa)),
                        b: src.b.saturating_add(mul_norm_u16(dst.b, inv_sa)),
                        a: src.a.saturating_add(mul_norm_u16(dst.a, inv_sa)),
                    };
                }
                return;
            }
            for dst in &mut dst_row[start..end] {
                *dst = composite_pixel_16(color, *dst, coverage, mode);
            }
        }
        Some(mask) => {
            let mask_end = end.min(mask.len());
            if start >= mask_end {
                return;
            }
            for (dst, &m) in dst_row[start..mask_end]
                .iter_mut()
                .zip(&mask[start..mask_end])
            {
                if m == 0 {
                    continue;
                }
                let eff = if m == u16::MAX {
                    coverage
                } else {
                    mul_norm_u16(coverage, m)
                };
                if eff > 0 {
                    *dst = composite_pixel_16(color, *dst, eff, mode);
                }
            }
        }
    }
}

/// Composite a per-pixel 16-bit linear-light span `src_span` onto `dst_row`.
pub fn composite_span_slice_16(
    dst_row: &mut [Rgba16Premul],
    x: u32,
    src_span: &[Rgba16Premul],
    coverage: u16,
    mode: CompositeMode16,
    mask_row: Option<&[u16]>,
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
                CompositeMode16::PorterDuff(PorterDuffOp16::SrcOver)
                    | CompositeMode16::Blend(BlendMode16::Normal)
            ) {
                if coverage == u16::MAX {
                    for (dst, &src) in dst_slice.iter_mut().zip(src_slice.iter()) {
                        *dst = src_over_premul_16(src, *dst);
                    }
                } else {
                    for (dst, &src) in dst_slice.iter_mut().zip(src_slice.iter()) {
                        *dst = src_over_premul_16(modulate_premul_16(src, coverage), *dst);
                    }
                }
                return;
            }
            for (dst, &src) in dst_slice.iter_mut().zip(src_slice.iter()) {
                *dst = composite_pixel_16(src, *dst, coverage, mode);
            }
        }
        Some(mask) => {
            let valid = count.min(mask.len().saturating_sub(start));
            if valid == 0 {
                return;
            }
            for ((dst, &src), &m) in dst_slice[..valid]
                .iter_mut()
                .zip(src_slice[..valid].iter())
                .zip(mask[start..start + valid].iter())
            {
                if m == 0 {
                    continue;
                }
                let eff = if m == u16::MAX {
                    coverage
                } else {
                    mul_norm_u16(coverage, m)
                };
                if eff > 0 {
                    *dst = composite_pixel_16(src, *dst, eff, mode);
                }
            }
        }
    }
}

/// Composite a same-sized `src` surface onto `dst` with group `opacity`, [`CompositeMode16`],
/// `scissor`, and optional [`SoftMask16`].
pub fn composite_surface_16(
    dst: &mut LinearSurface16,
    src: &LinearSurface16,
    opacity: f32,
    mode: CompositeMode16,
    scissor: ScissorRect,
    mask: Option<&SoftMask16>,
) -> CompositorResult<()> {
    if dst.width() != src.width() || dst.height() != src.height() {
        return Err(CompositorError::DimensionMismatch {
            expected_w: dst.width(),
            expected_h: dst.height(),
            actual_w: src.width(),
            actual_h: src.height(),
        });
    }
    let clip = scissor.intersect(&dst.full_bounds());
    if clip.is_empty() {
        return Ok(());
    }
    let op16 = f32_to_linear16(opacity);
    if op16 == 0 && matches!(mode, CompositeMode16::PorterDuff(PorterDuffOp16::SrcOver)) {
        return Ok(());
    }
    let x0 = clip.x as usize;
    let x1 = clip.right() as usize;

    for y in clip.y..clip.bottom() {
        let src_row = src.row(y);
        let dst_row = dst.row_mut(y);
        let mask_row = mask.and_then(|m| m.row(y));
        composite_span_slice_16(dst_row, clip.x, &src_row[x0..x1], op16, mode, mask_row);
    }
    Ok(())
}

/// Composite a tight-bounds `src` surface onto `dst` at signed destination origin `(dst_x, dst_y)`,
/// honoring `opacity`, [`CompositeMode16`], destination `scissor`, optional [`SoftMask16`] (in
/// `dst` coordinates), and optional 8-bit [`AlphaMask`] (in `dst` coordinates).
#[allow(clippy::too_many_arguments)]
pub fn composite_surface_offset_16(
    dst: &mut LinearSurface16,
    src: &LinearSurface16,
    dst_x: i32,
    dst_y: i32,
    opacity: f32,
    mode: CompositeMode16,
    scissor: ScissorRect,
    soft_mask: Option<&SoftMask16>,
    clip_mask: Option<&AlphaMask>,
) {
    let op16 = f32_to_linear16(opacity);
    if op16 == 0 && matches!(mode, CompositeMode16::PorterDuff(PorterDuffOp16::SrcOver)) {
        return;
    }

    let clip = scissor.intersect(&dst.full_bounds());
    if clip.is_empty() {
        return;
    }

    let x0 = i64::from(dst_x).max(i64::from(clip.x));
    let y0 = i64::from(dst_y).max(i64::from(clip.y));
    let x1 = (i64::from(dst_x) + i64::from(src.width())).min(i64::from(clip.right()));
    let y1 = (i64::from(dst_y) + i64::from(src.height())).min(i64::from(clip.bottom()));
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let span_len = (x1 - x0) as usize;
    let src_x0 = (x0 - i64::from(dst_x)) as usize;
    let dst_x0_u32 = x0 as u32;
    let dst_x0 = x0 as usize;

    for dy in y0..y1 {
        let dy_u32 = dy as u32;
        let sy_u32 = (dy - i64::from(dst_y)) as u32;
        let src_slice = &src.row(sy_u32)[src_x0..src_x0 + span_len];
        let dst_row = dst.row_mut(dy_u32);

        match (soft_mask, clip_mask) {
            (None, None) => {
                composite_span_slice_16(dst_row, dst_x0_u32, src_slice, op16, mode, None);
            }
            (Some(sm), None) => {
                let sm_row = sm.row(dy_u32);
                composite_span_slice_16(dst_row, dst_x0_u32, src_slice, op16, mode, sm_row);
            }
            (None, Some(cm)) => {
                if dy_u32 >= cm.height() {
                    continue;
                }
                let cm_row = cm.row(dy_u32);
                for (i, &src_px) in src_slice.iter().enumerate().take(span_len) {
                    let dx = dst_x0 + i;
                    if dx >= cm_row.len() {
                        break;
                    }
                    let m8 = cm_row[dx];
                    if m8 == 0 {
                        continue;
                    }
                    let m16 = u16::from(m8) * 257;
                    let eff = mul_norm_u16(op16, m16);
                    dst_row[dx] = composite_pixel_16(src_px, dst_row[dx], eff, mode);
                }
            }
            (Some(sm), Some(cm)) => {
                if dy_u32 >= cm.height() {
                    continue;
                }
                let cm_row = cm.row(dy_u32);
                let sm_row = sm.row(dy_u32);
                for (i, &src_px) in src_slice.iter().enumerate().take(span_len) {
                    let dx = dst_x0 + i;
                    if dx >= cm_row.len() {
                        break;
                    }
                    let m8 = cm_row[dx];
                    if m8 == 0 {
                        continue;
                    }
                    let m_clip = u16::from(m8) * 257;
                    let m_soft = sm_row.and_then(|r| r.get(dx).copied()).unwrap_or(0);
                    if m_soft == 0 {
                        continue;
                    }
                    let eff = mul_norm_u16(op16, mul_norm_u16(m_clip, m_soft));
                    if eff > 0 {
                        dst_row[dx] = composite_pixel_16(src_px, dst_row[dx], eff, mode);
                    }
                }
            }
        }
    }
}
