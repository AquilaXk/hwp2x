//! Pure-Rust OpenType `gvar` (Glyph Variations Table) Parser & Outline Interpolator.
//!
//! Implements the complete OpenType `gvar` specification (version 1.0):
//! - Header parsing (`axisCount`, `sharedTupleCount`, `glyphCount`, 16-bit/32-bit
//!   `glyphVariationDataOffsets`).
//! - Shared and embedded tuple peak coordinates (`F2DOT14`), plus optional
//!   intermediate variation regions `(start, peak, end)`.
//! - Packed point numbers (all-points `0x00`, 1-byte/2-byte count header, 8-bit/16-bit runs).
//! - Packed delta runs (`DELTAS_ARE_ZERO`, `DELTAS_ARE_WORDS`, and signed byte runs).
//! - Multi-axis normalized scalar weight evaluation.
//! - Per-tuple contour-local Inferred Unreferenced Point (IUP) delta interpolation
//!   for outline points plus explicit phantom point metric variation.
//! - Binary [`GvarBuilder`] for constructing spec-compliant `gvar` tables.

use crate::renderer::shaping::adv::var_font::VariableFontFace;

use super::{GlyphOutline, OutlineContour, OutlinePoint, Point2D};

/// `TupleVariationHeader::tupleIndex` flag: peak tuple coordinates are embedded inline.
pub const TUPLE_EMBEDDED_PEAK: u16 = 0x8000;
/// `TupleVariationHeader::tupleIndex` flag: intermediate start/end region tuples follow inline.
pub const TUPLE_INTERMEDIATE_REGION: u16 = 0x4000;
/// `TupleVariationHeader::tupleIndex` flag: private packed point numbers lead this tuple's data.
pub const TUPLE_PRIVATE_POINT_NUMBERS: u16 = 0x2000;
/// `TupleVariationHeader::tupleIndex` bitmask for shared tuple index.
pub const TUPLE_INDEX_MASK: u16 = 0x0FFF;

/// `GlyphVariationData::tupleVariationCount` flag: shared packed point numbers lead serialized data.
pub const SHARED_POINT_NUMBERS_FLAG: u16 = 0x8000;
/// `GlyphVariationData::tupleVariationCount` bitmask for tuple count.
pub const TUPLE_COUNT_MASK: u16 = 0x0FFF;

/// Packed point numbers run flag: point deltas are 16-bit unsigned words.
const POINTS_ARE_WORDS: u8 = 0x80;
/// Packed point numbers run count mask (`run_len = (b & 0x7F) + 1`).
const POINT_RUN_COUNT_MASK: u8 = 0x7F;

/// Packed delta run flag: all deltas in this run are zero.
const DELTAS_ARE_ZERO: u8 = 0x80;
/// Packed delta run flag: deltas in this run are 16-bit signed big-endian words.
const DELTAS_ARE_WORDS: u8 = 0x40;
/// Packed delta run count mask (`run_len = (b & 0x3F) + 1`).
const DELTA_RUN_COUNT_MASK: u8 = 0x3F;

/// Maximum variation axes permitted for safety against malformed inputs.
const MAX_GVAR_AXES: usize = 64;
/// Maximum tuple variations per glyph permitted for safety.
const MAX_GVAR_TUPLES_PER_GLYPH: usize = 4096;

// ============================================================================
// 1. Error & Header Types
// ============================================================================

/// Errors produced while parsing or evaluating an OpenType `gvar` table.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GvarError {
    #[error("gvar table truncated at offset {0}")]
    Truncated(usize),
    #[error("unsupported gvar version {major}.{minor} (expected 1.0)")]
    UnsupportedVersion { major: u16, minor: u16 },
    #[error("axis count {0} exceeds safety limit ({MAX_GVAR_AXES})")]
    TooManyAxes(u16),
    #[error("glyph id {gid} out of bounds (glyph_count={glyph_count})")]
    GlyphOutOfBounds { gid: u16, glyph_count: u16 },
    #[error("invalid gvar offset range [{start}..{end}) within table of {table_len} bytes")]
    InvalidOffsetRange {
        start: usize,
        end: usize,
        table_len: usize,
    },
    #[error("shared tuple index {index} out of bounds (count={count})")]
    SharedTupleOutOfBounds { index: u16, count: u16 },
    #[error("tuple count {0} exceeds safety limit ({MAX_GVAR_TUPLES_PER_GLYPH})")]
    TooManyTuples(u16),
    #[error("packed point number run overflows declared count")]
    PointNumberOverflow,
    #[error("packed point index exceeds u16::MAX")]
    PointIndexOverflow,
    #[error("packed delta run overflows expected delta count")]
    DeltaCountOverflow,
    #[error("tuple serialized data slice exceeds GlyphVariationData bounds")]
    TupleDataOutOfBounds,
}

/// Parsed 20-byte OpenType `gvar` table header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GvarHeader {
    pub major_version: u16,
    pub minor_version: u16,
    pub axis_count: u16,
    pub shared_tuple_count: u16,
    pub shared_tuples_offset: u32,
    pub glyph_count: u16,
    pub flags: u16,
    pub glyph_variation_data_array_offset: u32,
}

impl GvarHeader {
    /// Returns `true` if `glyphVariationDataOffsets` entries are 32-bit (`flags & 1 != 0`).
    #[inline]
    pub const fn uses_32bit_offsets(&self) -> bool {
        (self.flags & 0x0001) != 0
    }
}

/// Four OpenType phantom points appended conceptually after a glyph's outline points.
///
/// Per OpenType `gvar` §"Phantom Points":
/// - Index `N + 0`: Left side bearing origin `(x_min - lsb, 0)`
/// - Index `N + 1`: Right side bearing origin `(x_min - lsb + advance_width, 0)`
/// - Index `N + 2`: Top side bearing vertical origin
/// - Index `N + 3`: Bottom side bearing vertical origin
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PhantomPoints {
    pub left_side_bearing: Point2D,
    pub right_side_bearing: Point2D,
    pub top_side_bearing: Point2D,
    pub bottom_side_bearing: Point2D,
}

impl PhantomPoints {
    /// Derive default phantom points from a [`GlyphOutline`]'s horizontal bounds and advance width.
    pub fn from_outline(outline: &GlyphOutline) -> Self {
        let bounds = outline.bounds();
        let x_origin = if bounds.is_valid() {
            bounds.x_min - outline.left_side_bearing
        } else {
            0.0
        };
        let upem = f64::from(outline.units_per_em.max(1));
        Self {
            left_side_bearing: Point2D::new(x_origin, 0.0),
            right_side_bearing: Point2D::new(x_origin + outline.advance_width, 0.0),
            top_side_bearing: Point2D::new(0.0, upem * 0.88),
            bottom_side_bearing: Point2D::new(0.0, -upem * 0.12),
        }
    }

    /// Access phantom point by local index `0..4`.
    #[inline]
    pub const fn get(&self, idx: usize) -> Option<Point2D> {
        match idx {
            0 => Some(self.left_side_bearing),
            1 => Some(self.right_side_bearing),
            2 => Some(self.top_side_bearing),
            3 => Some(self.bottom_side_bearing),
            _ => None,
        }
    }

    /// Translate phantom point `idx` (`0..4`) by `(dx, dy)`.
    #[inline]
    pub fn add_delta(&mut self, idx: usize, dx: f64, dy: f64) {
        let target = match idx {
            0 => &mut self.left_side_bearing,
            1 => &mut self.right_side_bearing,
            2 => &mut self.top_side_bearing,
            3 => &mut self.bottom_side_bearing,
            _ => return,
        };
        target.x += dx;
        target.y += dy;
    }

    /// Effective horizontal advance width `(right_side_bearing.x - left_side_bearing.x)`.
    #[inline]
    pub fn horizontal_advance(&self) -> f64 {
        (self.right_side_bearing.x - self.left_side_bearing.x).max(0.0)
    }
}

/// Multi-axis variation region for a single `gvar` tuple (peak + optional intermediate `[start, end]`).
#[derive(Debug, Clone, PartialEq)]
pub struct TupleRegion {
    pub peak: Vec<f32>,
    pub intermediate_start: Option<Vec<f32>>,
    pub intermediate_end: Option<Vec<f32>>,
}

impl TupleRegion {
    /// Construct a default tent region peaking at `peak` (implicit start/end between `0.0` and `peak`).
    pub fn new(peak: Vec<f32>) -> Self {
        Self {
            peak,
            intermediate_start: None,
            intermediate_end: None,
        }
    }

    /// Construct an intermediate variation region with explicit `start`, `peak`, and `end` vectors.
    pub fn with_intermediate(peak: Vec<f32>, start: Vec<f32>, end: Vec<f32>) -> Self {
        Self {
            peak,
            intermediate_start: Some(start),
            intermediate_end: Some(end),
        }
    }
}

/// Set of point indices referenced by a tuple variation record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointNumberSet {
    /// Encoded as `0x00`: deltas are explicitly supplied for every outline point + all 4 phantom points.
    All,
    /// Explicit sorted/cumulative list of referenced point indices (unreferenced points use IUP).
    Indexed(Vec<u16>),
}

/// Parsed raw `TupleVariationHeader` record prior to serialized delta decoding.
#[derive(Debug, Clone, PartialEq)]
pub struct TupleVariationHeader {
    pub variation_data_size: u16,
    pub tuple_index: u16,
    pub region: TupleRegion,
    pub has_private_points: bool,
}

/// Fully decoded single tuple variation (region, point set, X deltas, Y deltas).
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedTupleVariation {
    pub region: TupleRegion,
    pub points: PointNumberSet,
    pub deltas_x: Vec<i32>,
    pub deltas_y: Vec<i32>,
}

/// All decoded tuple variations belonging to a single glyph ID.
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphVariationSet {
    pub glyph_id: u16,
    pub shared_points: Option<PointNumberSet>,
    pub tuples: Vec<DecodedTupleVariation>,
}

/// Result of interpolating a glyph outline through `gvar` at a specific variation coordinate.
#[derive(Debug, Clone, PartialEq)]
pub struct InterpolatedGlyphOutline {
    pub outline: GlyphOutline,
    pub phantom: PhantomPoints,
    pub applied_tuple_count: usize,
    pub active_scalars: Vec<f64>,
}

// ============================================================================
// 2. Axis Scalar Evaluation & Packed Number / Delta Codecs
// ============================================================================

/// Evaluate the OpenType `gvar` multi-axis scalar weight in `[0.0, 1.0]` for `region`
/// at normalized variation coordinates `normalized_coords` (each in `[-1.0, 1.0]`).
pub fn compute_tuple_scalar(region: &TupleRegion, normalized_coords: &[f32]) -> f64 {
    let axis_count = region.peak.len();
    if axis_count == 0 {
        return 0.0;
    }

    let mut scalar = 1.0f64;
    let has_inter = region.intermediate_start.is_some() && region.intermediate_end.is_some();

    for axis in 0..axis_count {
        let peak = f64::from(region.peak[axis]);
        let v = f64::from(normalized_coords.get(axis).copied().unwrap_or(0.0));

        // Per OpenType spec: a peak of 0.0 means this axis does not participate (multiplier = 1.0).
        if peak == 0.0 {
            continue;
        }
        // If current coordinate matches peak exactly, contribution is 1.0 (unless intermediate invalid).
        if !has_inter {
            if v == 0.0 {
                return 0.0;
            }
            if v == peak {
                continue;
            }
            if peak > 0.0 {
                if v < 0.0 || v > peak {
                    return 0.0;
                }
                scalar *= v / peak;
            } else {
                if v > 0.0 || v < peak {
                    return 0.0;
                }
                scalar *= v / peak;
            }
        } else {
            let start = f64::from(
                region
                    .intermediate_start
                    .as_ref()
                    .and_then(|s| s.get(axis))
                    .copied()
                    .unwrap_or(0.0),
            );
            let end = f64::from(
                region
                    .intermediate_end
                    .as_ref()
                    .and_then(|e| e.get(axis))
                    .copied()
                    .unwrap_or(0.0),
            );

            // Spec validity rules: ignore malformed intermediate region crossing 0 or disordered.
            if start > peak || peak > end {
                continue;
            }
            if start < 0.0 && end > 0.0 && peak != 0.0 {
                continue;
            }
            if v < start || v > end {
                return 0.0;
            }
            if v == peak {
                continue;
            }
            if v < peak {
                let span = peak - start;
                if span <= 1e-12 {
                    return 0.0;
                }
                scalar *= (v - start) / span;
            } else {
                let span = end - peak;
                if span <= 1e-12 {
                    return 0.0;
                }
                scalar *= (end - v) / span;
            }
        }

        if scalar == 0.0 {
            return 0.0;
        }
    }

    scalar
}

/// Decode OpenType packed point numbers from `data` starting at `*cursor`, advancing `*cursor`.
pub fn decode_packed_point_numbers(
    data: &[u8],
    cursor: &mut usize,
) -> Result<PointNumberSet, GvarError> {
    let first = *data.get(*cursor).ok_or(GvarError::Truncated(*cursor))?;
    *cursor += 1;

    if first == 0 {
        return Ok(PointNumberSet::All);
    }

    let count = if (first & 0x80) == 0 {
        usize::from(first)
    } else {
        let second = *data.get(*cursor).ok_or(GvarError::Truncated(*cursor))?;
        *cursor += 1;
        (usize::from(first & 0x7F) << 8) | usize::from(second)
    };

    let mut points = Vec::with_capacity(count.min(4096));
    let mut prev: u32 = 0;

    while points.len() < count {
        let ctrl = *data.get(*cursor).ok_or(GvarError::Truncated(*cursor))?;
        *cursor += 1;
        let is_words = (ctrl & POINTS_ARE_WORDS) != 0;
        let run_len = usize::from(ctrl & POINT_RUN_COUNT_MASK) + 1;
        if points.len() + run_len > count {
            return Err(GvarError::PointNumberOverflow);
        }

        for _ in 0..run_len {
            let delta = if is_words {
                let s = data
                    .get(*cursor..*cursor + 2)
                    .ok_or(GvarError::Truncated(*cursor))?;
                *cursor += 2;
                u32::from(u16::from_be_bytes([s[0], s[1]]))
            } else {
                let b = *data.get(*cursor).ok_or(GvarError::Truncated(*cursor))?;
                *cursor += 1;
                u32::from(b)
            };
            prev = prev
                .checked_add(delta)
                .ok_or(GvarError::PointIndexOverflow)?;
            let pt = u16::try_from(prev).map_err(|_| GvarError::PointIndexOverflow)?;
            points.push(pt);
        }
    }

    Ok(PointNumberSet::Indexed(points))
}

/// Encode a [`PointNumberSet`] into OpenType packed point number bytes.
pub fn encode_packed_point_numbers(points: &PointNumberSet, out: &mut Vec<u8>) {
    match points {
        PointNumberSet::All => {
            out.push(0);
        }
        PointNumberSet::Indexed(indices) => {
            let count = indices.len();
            if count == 0 {
                out.push(0);
                return;
            }
            if count < 128 {
                out.push(count as u8);
            } else {
                let hi = ((count >> 8) as u8 & 0x7F) | 0x80;
                let lo = (count & 0xFF) as u8;
                out.push(hi);
                out.push(lo);
            }

            // Convert sorted indices to cumulative unsigned deltas.
            let mut deltas = Vec::with_capacity(count);
            let mut prev = 0u16;
            for &idx in indices {
                let d = idx.saturating_sub(prev);
                deltas.push(d);
                prev = idx;
            }

            let mut pos = 0usize;
            while pos < deltas.len() {
                let use_words = deltas[pos] > 255;
                let mut run_len = 1usize;
                while pos + run_len < deltas.len() && run_len < 128 {
                    let next_word = deltas[pos + run_len] > 255;
                    if next_word != use_words {
                        break;
                    }
                    run_len += 1;
                }
                let ctrl = ((run_len - 1) as u8) | if use_words { POINTS_ARE_WORDS } else { 0 };
                out.push(ctrl);
                for &d in &deltas[pos..pos + run_len] {
                    if use_words {
                        out.extend_from_slice(&d.to_be_bytes());
                    } else {
                        out.push(d as u8);
                    }
                }
                pos += run_len;
            }
        }
    }
}

/// Decode `count` OpenType packed signed deltas (`DELTAS_ARE_ZERO`, `DELTAS_ARE_WORDS`, or `i8`)
/// from `data` starting at `*cursor`, advancing `*cursor`.
pub fn decode_packed_deltas(
    data: &[u8],
    cursor: &mut usize,
    count: usize,
) -> Result<Vec<i32>, GvarError> {
    let mut out = Vec::with_capacity(count.min(4096));
    while out.len() < count {
        let ctrl = *data.get(*cursor).ok_or(GvarError::Truncated(*cursor))?;
        *cursor += 1;
        let run_len = usize::from(ctrl & DELTA_RUN_COUNT_MASK) + 1;
        if out.len() + run_len > count {
            return Err(GvarError::DeltaCountOverflow);
        }

        if (ctrl & DELTAS_ARE_ZERO) != 0 {
            out.resize(out.len() + run_len, 0);
        } else if (ctrl & DELTAS_ARE_WORDS) != 0 {
            let needed = run_len * 2;
            let slice = data
                .get(*cursor..*cursor + needed)
                .ok_or(GvarError::Truncated(*cursor))?;
            *cursor += needed;
            for pair in slice.as_chunks::<2>().0 {
                out.push(i32::from(i16::from_be_bytes(*pair)));
            }
        } else {
            let slice = data
                .get(*cursor..*cursor + run_len)
                .ok_or(GvarError::Truncated(*cursor))?;
            *cursor += run_len;
            for &b in slice {
                out.push(i32::from(b as i8));
            }
        }
    }
    Ok(out)
}

/// Encode signed `i32` deltas into compact OpenType packed delta runs (zero / byte / word runs).
pub fn encode_packed_deltas(deltas: &[i32], out: &mut Vec<u8>) {
    let mut pos = 0usize;
    while pos < deltas.len() {
        let v = deltas[pos];
        if v == 0 {
            let mut run = 1usize;
            while pos + run < deltas.len() && run < 64 && deltas[pos + run] == 0 {
                run += 1;
            }
            out.push(DELTAS_ARE_ZERO | ((run - 1) as u8));
            pos += run;
        } else if (-128..=127).contains(&v) {
            let mut run = 1usize;
            while pos + run < deltas.len() && run < 64 {
                let nv = deltas[pos + run];
                if nv == 0 || !(-128..=127).contains(&nv) {
                    break;
                }
                run += 1;
            }
            out.push((run - 1) as u8);
            for &d in &deltas[pos..pos + run] {
                out.push((d as i8) as u8);
            }
            pos += run;
        } else {
            let mut run = 1usize;
            while pos + run < deltas.len() && run < 64 {
                let nv = deltas[pos + run];
                if nv == 0 || (-128..=127).contains(&nv) {
                    break;
                }
                run += 1;
            }
            out.push(DELTAS_ARE_WORDS | ((run - 1) as u8));
            for &d in &deltas[pos..pos + run] {
                let clamped = d.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
                out.extend_from_slice(&clamped.to_be_bytes());
            }
            pos += run;
        }
    }
}

// ============================================================================
// 3. Inferred Unreferenced Point (IUP) Delta Interpolation (OpenType `gvar`)
// ============================================================================

/// Apply OpenType `gvar` Inferred Unreferenced Point (IUP) delta interpolation to a single
/// contour's `(delta_x, delta_y)` arrays using the glyph's original coordinates `(orig_x, orig_y)`.
///
/// Exact OpenType `gvar` specification rules per axis independently:
/// - **0 touched points**: all contour deltas remain `0.0`.
/// - **1 touched point `t0`**: every untouched point receives `delta[t0]`.
/// - **>= 2 touched points**: for each untouched point `p` cyclically between touched
///   points `t_prev` and `t_next`:
///   - If `orig[t_prev] == orig[t_next]`: `delta[p] = delta[t_prev]` if `delta[t_prev] == delta[t_next]`, else `0.0`.
///   - If `orig[p] <= min(orig[t_prev], orig[t_next])`: `delta[p]` equals the delta of the smaller-coordinate reference.
///   - If `orig[p] >= max(orig[t_prev], orig[t_next])`: `delta[p]` equals the delta of the larger-coordinate reference.
///   - Otherwise: linear interpolation `delta[t_prev] + ((orig[p] - orig[t_prev]) / (orig[t_next] - orig[t_prev])) * (delta[t_next] - delta[t_prev])`.
pub fn apply_gvar_iup_contour(
    orig_x: &[f64],
    orig_y: &[f64],
    delta_x: &mut [f64],
    delta_y: &mut [f64],
    touched: &[bool],
) {
    apply_gvar_iup_axis(orig_x, delta_x, touched);
    apply_gvar_iup_axis(orig_y, delta_y, touched);
}

fn apply_gvar_iup_axis(orig: &[f64], delta: &mut [f64], touched: &[bool]) {
    let n = orig.len().min(delta.len()).min(touched.len());
    if n == 0 {
        return;
    }

    let touched_indices: Vec<usize> = (0..n).filter(|&i| touched[i]).collect();
    if touched_indices.is_empty() {
        return;
    }

    if touched_indices.len() == 1 {
        let t0 = touched_indices[0];
        let d0 = delta[t0];
        for i in 0..n {
            if !touched[i] {
                delta[i] = d0;
            }
        }
        return;
    }

    let k = touched_indices.len();
    for seg_i in 0..k {
        let t_prev = touched_indices[seg_i];
        let t_next = touched_indices[(seg_i + 1) % k];

        let o_prev = orig[t_prev];
        let o_next = orig[t_next];
        let d_prev = delta[t_prev];
        let d_next = delta[t_next];

        let mut idx = (t_prev + 1) % n;
        while idx != t_next {
            if !touched[idx] {
                let o_p = orig[idx];
                delta[idx] = if (o_prev - o_next).abs() <= 1e-12 {
                    if (d_prev - d_next).abs() <= 1e-12 {
                        d_prev
                    } else {
                        0.0
                    }
                } else if o_prev < o_next {
                    if o_p <= o_prev {
                        d_prev
                    } else if o_p >= o_next {
                        d_next
                    } else {
                        let t = (o_p - o_prev) / (o_next - o_prev);
                        d_prev + t * (d_next - d_prev)
                    }
                } else if o_p <= o_next {
                    d_next
                } else if o_p >= o_prev {
                    d_prev
                } else {
                    let t = (o_p - o_next) / (o_prev - o_next);
                    d_next + t * (d_prev - d_next)
                };
            }
            idx = (idx + 1) % n;
        }
    }
}

// ============================================================================
// 4. Zero-Copy `GvarTable` Parser & Interpolator
// ============================================================================

/// Zero-copy view over an OpenType `gvar` (Glyph Variations) table.
#[derive(Debug, Clone, Copy)]
pub struct GvarTable<'a> {
    data: &'a [u8],
    header: GvarHeader,
}

impl<'a> GvarTable<'a> {
    /// Parse and validate an OpenType `gvar` table from raw table bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, GvarError> {
        if data.len() < 20 {
            return Err(GvarError::Truncated(data.len()));
        }
        let major_version = read_u16_be(data, 0)?;
        let minor_version = read_u16_be(data, 2)?;
        if major_version != 1 || minor_version != 0 {
            return Err(GvarError::UnsupportedVersion {
                major: major_version,
                minor: minor_version,
            });
        }
        let axis_count = read_u16_be(data, 4)?;
        if usize::from(axis_count) > MAX_GVAR_AXES {
            return Err(GvarError::TooManyAxes(axis_count));
        }
        let shared_tuple_count = read_u16_be(data, 6)?;
        let shared_tuples_offset = read_u32_be(data, 8)?;
        let glyph_count = read_u16_be(data, 12)?;
        let flags = read_u16_be(data, 14)?;
        let glyph_variation_data_array_offset = read_u32_be(data, 16)?;

        let header = GvarHeader {
            major_version,
            minor_version,
            axis_count,
            shared_tuple_count,
            shared_tuples_offset,
            glyph_count,
            flags,
            glyph_variation_data_array_offset,
        };

        // Validate glyphVariationDataOffsets array fits in buffer.
        let offset_entry_size = if header.uses_32bit_offsets() {
            4usize
        } else {
            2usize
        };
        let offsets_bytes = (usize::from(glyph_count) + 1)
            .checked_mul(offset_entry_size)
            .ok_or(GvarError::Truncated(data.len()))?;
        let offsets_end = 20usize
            .checked_add(offsets_bytes)
            .ok_or(GvarError::Truncated(data.len()))?;
        if offsets_end > data.len() {
            return Err(GvarError::Truncated(offsets_end));
        }

        // Validate shared tuples table bounds when non-empty.
        if shared_tuple_count > 0 && axis_count > 0 {
            let shared_start = shared_tuples_offset as usize;
            let shared_bytes = usize::from(shared_tuple_count)
                .checked_mul(usize::from(axis_count))
                .and_then(|v| v.checked_mul(2))
                .ok_or(GvarError::Truncated(data.len()))?;
            let shared_end = shared_start
                .checked_add(shared_bytes)
                .ok_or(GvarError::Truncated(data.len()))?;
            if shared_end > data.len() {
                return Err(GvarError::InvalidOffsetRange {
                    start: shared_start,
                    end: shared_end,
                    table_len: data.len(),
                });
            }
        }

        Ok(Self { data, header })
    }

    /// Return the parsed 20-byte [`GvarHeader`].
    #[inline]
    pub const fn header(&self) -> GvarHeader {
        self.header
    }

    /// Read shared tuple peak coordinates at `index` (in `[-2.0, +2.0)`, typically `[-1.0, 1.0]`).
    pub fn shared_tuple(&self, index: u16) -> Result<Vec<f32>, GvarError> {
        if index >= self.header.shared_tuple_count {
            return Err(GvarError::SharedTupleOutOfBounds {
                index,
                count: self.header.shared_tuple_count,
            });
        }
        let axes = usize::from(self.header.axis_count);
        let base = (self.header.shared_tuples_offset as usize) + usize::from(index) * axes * 2;
        let mut peak = Vec::with_capacity(axes);
        for a in 0..axes {
            peak.push(read_f2dot14_be(self.data, base + a * 2)?);
        }
        Ok(peak)
    }

    /// Return the raw byte slice of `GlyphVariationData` for `gid`, or `None` if the glyph has no variations.
    pub fn raw_glyph_variation_slice(&self, gid: u16) -> Result<Option<&'a [u8]>, GvarError> {
        if gid >= self.header.glyph_count {
            return Err(GvarError::GlyphOutOfBounds {
                gid,
                glyph_count: self.header.glyph_count,
            });
        }
        let idx = usize::from(gid);
        let (rel_start, rel_end) = if self.header.uses_32bit_offsets() {
            let s = read_u32_be(self.data, 20 + idx * 4)? as usize;
            let e = read_u32_be(self.data, 20 + (idx + 1) * 4)? as usize;
            (s, e)
        } else {
            let s = usize::from(read_u16_be(self.data, 20 + idx * 2)?) * 2;
            let e = usize::from(read_u16_be(self.data, 20 + (idx + 1) * 2)?) * 2;
            (s, e)
        };

        if rel_start == rel_end {
            return Ok(None);
        }
        if rel_end < rel_start {
            return Err(GvarError::InvalidOffsetRange {
                start: rel_start,
                end: rel_end,
                table_len: self.data.len(),
            });
        }

        let base = self.header.glyph_variation_data_array_offset as usize;
        let abs_start = base
            .checked_add(rel_start)
            .ok_or(GvarError::Truncated(self.data.len()))?;
        let abs_end = base
            .checked_add(rel_end)
            .ok_or(GvarError::Truncated(self.data.len()))?;
        if abs_end > self.data.len() {
            return Err(GvarError::InvalidOffsetRange {
                start: abs_start,
                end: abs_end,
                table_len: self.data.len(),
            });
        }

        Ok(Some(&self.data[abs_start..abs_end]))
    }

    /// Decode all tuple variation headers, point numbers, and X/Y deltas for `gid`.
    ///
    /// `total_points_with_phantoms` must equal `outline.total_point_count() + 4`.
    pub fn glyph_variation_set(
        &self,
        gid: u16,
        total_points_with_phantoms: usize,
    ) -> Result<Option<GlyphVariationSet>, GvarError> {
        let Some(gvd) = self.raw_glyph_variation_slice(gid)? else {
            return Ok(None);
        };
        if gvd.len() < 4 {
            return Err(GvarError::Truncated(gvd.len()));
        }

        let raw_count = read_u16_be(gvd, 0)?;
        let has_shared_points = (raw_count & SHARED_POINT_NUMBERS_FLAG) != 0;
        let tuple_count = raw_count & TUPLE_COUNT_MASK;
        if usize::from(tuple_count) > MAX_GVAR_TUPLES_PER_GLYPH {
            return Err(GvarError::TooManyTuples(tuple_count));
        }

        let data_offset = usize::from(read_u16_be(gvd, 2)?);
        if data_offset > gvd.len() {
            return Err(GvarError::TupleDataOutOfBounds);
        }

        // Parse tuple variation headers.
        let axes = usize::from(self.header.axis_count);
        let mut hdr_cursor = 4usize;
        let mut headers = Vec::with_capacity(usize::from(tuple_count));

        for _ in 0..tuple_count {
            let variation_data_size = read_u16_be(gvd, hdr_cursor)?;
            let tuple_index = read_u16_be(gvd, hdr_cursor + 2)?;
            hdr_cursor += 4;

            let peak = if (tuple_index & TUPLE_EMBEDDED_PEAK) != 0 {
                let mut v = Vec::with_capacity(axes);
                for _ in 0..axes {
                    v.push(read_f2dot14_be(gvd, hdr_cursor)?);
                    hdr_cursor += 2;
                }
                v
            } else {
                let shared_idx = tuple_index & TUPLE_INDEX_MASK;
                self.shared_tuple(shared_idx)?
            };

            let (intermediate_start, intermediate_end) =
                if (tuple_index & TUPLE_INTERMEDIATE_REGION) != 0 {
                    let mut start = Vec::with_capacity(axes);
                    for _ in 0..axes {
                        start.push(read_f2dot14_be(gvd, hdr_cursor)?);
                        hdr_cursor += 2;
                    }
                    let mut end = Vec::with_capacity(axes);
                    for _ in 0..axes {
                        end.push(read_f2dot14_be(gvd, hdr_cursor)?);
                        hdr_cursor += 2;
                    }
                    (Some(start), Some(end))
                } else {
                    (None, None)
                };

            headers.push(TupleVariationHeader {
                variation_data_size,
                tuple_index,
                region: TupleRegion {
                    peak,
                    intermediate_start,
                    intermediate_end,
                },
                has_private_points: (tuple_index & TUPLE_PRIVATE_POINT_NUMBERS) != 0,
            });
        }

        // Decode serialized data block (optional shared point numbers + per-tuple payloads).
        let mut ser_cursor = data_offset;
        let shared_points = if has_shared_points {
            Some(decode_packed_point_numbers(gvd, &mut ser_cursor)?)
        } else {
            None
        };

        let mut tuples = Vec::with_capacity(headers.len());
        for hdr in headers {
            let slice_end = ser_cursor
                .checked_add(usize::from(hdr.variation_data_size))
                .ok_or(GvarError::TupleDataOutOfBounds)?;
            if slice_end > gvd.len() {
                return Err(GvarError::TupleDataOutOfBounds);
            }
            let tuple_slice = &gvd[ser_cursor..slice_end];
            ser_cursor = slice_end;

            let mut local_cursor = 0usize;
            let points = if hdr.has_private_points {
                decode_packed_point_numbers(tuple_slice, &mut local_cursor)?
            } else {
                shared_points.clone().unwrap_or(PointNumberSet::All)
            };

            let expected_deltas = match &points {
                PointNumberSet::All => total_points_with_phantoms,
                PointNumberSet::Indexed(indices) => indices.len(),
            };

            let deltas_x = decode_packed_deltas(tuple_slice, &mut local_cursor, expected_deltas)?;
            let deltas_y = decode_packed_deltas(tuple_slice, &mut local_cursor, expected_deltas)?;

            tuples.push(DecodedTupleVariation {
                region: hdr.region,
                points,
                deltas_x,
                deltas_y,
            });
        }

        Ok(Some(GlyphVariationSet {
            glyph_id: gid,
            shared_points,
            tuples,
        }))
    }

    /// Interpolate `base_outline` and its 4 [`PhantomPoints`] at `normalized_coords`
    /// using exact tuple scalar weights and per-tuple contour-local IUP.
    pub fn interpolate_outline(
        &self,
        gid: u16,
        base_outline: &GlyphOutline,
        mut phantom: PhantomPoints,
        normalized_coords: &[f32],
    ) -> Result<InterpolatedGlyphOutline, GvarError> {
        let outline_pt_count = base_outline.total_point_count();
        let total_pts = outline_pt_count + 4;

        let Some(var_set) = self.glyph_variation_set(gid, total_pts)? else {
            return Ok(InterpolatedGlyphOutline {
                outline: base_outline.clone(),
                phantom,
                applied_tuple_count: 0,
                active_scalars: Vec::new(),
            });
        };

        // Flatten original outline coordinates and record contour boundaries for IUP.
        let mut orig_x = Vec::with_capacity(outline_pt_count);
        let mut orig_y = Vec::with_capacity(outline_pt_count);
        let mut contour_ranges = Vec::with_capacity(base_outline.contours.len());
        let mut running = 0usize;
        for c in &base_outline.contours {
            let start = running;
            for pt in &c.points {
                orig_x.push(pt.x);
                orig_y.push(pt.y);
            }
            running += c.points.len();
            contour_ranges.push(start..running);
        }

        let mut acc_dx = vec![0.0f64; outline_pt_count];
        let mut acc_dy = vec![0.0f64; outline_pt_count];
        let mut acc_phantom_dx = [0.0f64; 4];
        let mut acc_phantom_dy = [0.0f64; 4];

        let mut applied_tuple_count = 0usize;
        let mut active_scalars = Vec::new();

        for tuple in &var_set.tuples {
            let scalar = compute_tuple_scalar(&tuple.region, normalized_coords);
            if scalar == 0.0 {
                continue;
            }
            applied_tuple_count += 1;
            active_scalars.push(scalar);

            let mut t_dx = vec![0.0f64; outline_pt_count];
            let mut t_dy = vec![0.0f64; outline_pt_count];
            let mut touched = vec![false; outline_pt_count];

            match &tuple.points {
                PointNumberSet::All => {
                    for i in 0..outline_pt_count {
                        t_dx[i] = f64::from(tuple.deltas_x.get(i).copied().unwrap_or(0));
                        t_dy[i] = f64::from(tuple.deltas_y.get(i).copied().unwrap_or(0));
                        touched[i] = true;
                    }
                    for p_idx in 0..4 {
                        let global_idx = outline_pt_count + p_idx;
                        let px = f64::from(tuple.deltas_x.get(global_idx).copied().unwrap_or(0));
                        let py = f64::from(tuple.deltas_y.get(global_idx).copied().unwrap_or(0));
                        acc_phantom_dx[p_idx] += px * scalar;
                        acc_phantom_dy[p_idx] += py * scalar;
                    }
                }
                PointNumberSet::Indexed(indices) => {
                    for (k, &pt_idx_u16) in indices.iter().enumerate() {
                        let pt_idx = usize::from(pt_idx_u16);
                        let dx = f64::from(tuple.deltas_x.get(k).copied().unwrap_or(0));
                        let dy = f64::from(tuple.deltas_y.get(k).copied().unwrap_or(0));
                        if pt_idx < outline_pt_count {
                            t_dx[pt_idx] = dx;
                            t_dy[pt_idx] = dy;
                            touched[pt_idx] = true;
                        } else if pt_idx < total_pts {
                            let p_idx = pt_idx - outline_pt_count;
                            acc_phantom_dx[p_idx] += dx * scalar;
                            acc_phantom_dy[p_idx] += dy * scalar;
                        }
                    }

                    // Run exact per-contour OpenType IUP on all untouched outline points!
                    for range in &contour_ranges {
                        let s = range.start;
                        let e = range.end;
                        if e > s {
                            apply_gvar_iup_contour(
                                &orig_x[s..e],
                                &orig_y[s..e],
                                &mut t_dx[s..e],
                                &mut t_dy[s..e],
                                &touched[s..e],
                            );
                        }
                    }
                }
            }

            // Accumulate weighted tuple deltas into total glyph deltas.
            for i in 0..outline_pt_count {
                acc_dx[i] += t_dx[i] * scalar;
                acc_dy[i] += t_dy[i] * scalar;
            }
        }

        // Apply accumulated phantom point deltas.
        for p_idx in 0..4 {
            phantom.add_delta(p_idx, acc_phantom_dx[p_idx], acc_phantom_dy[p_idx]);
        }

        // Reconstruct interpolated contours.
        let mut new_contours = Vec::with_capacity(base_outline.contours.len());
        let mut cursor = 0usize;
        for c in &base_outline.contours {
            let mut pts = Vec::with_capacity(c.points.len());
            for pt in &c.points {
                pts.push(OutlinePoint {
                    x: pt.x + acc_dx[cursor],
                    y: pt.y + acc_dy[cursor],
                    on_curve: pt.on_curve,
                });
                cursor += 1;
            }
            new_contours.push(OutlineContour::new(pts));
        }

        let mut new_outline = GlyphOutline::new(
            new_contours,
            base_outline.units_per_em,
            phantom.horizontal_advance(),
            base_outline.left_side_bearing,
        );
        let new_bounds = new_outline.bounds();
        if new_bounds.is_valid() {
            new_outline.left_side_bearing = new_bounds.x_min - phantom.left_side_bearing.x;
        }

        Ok(InterpolatedGlyphOutline {
            outline: new_outline,
            phantom,
            applied_tuple_count,
            active_scalars,
        })
    }

    /// Normalize user-space axis settings via [`VariableFontFace`] (`fvar` + `avar`) and
    /// interpolate the glyph outline through `gvar`.
    pub fn interpolate_with_var_face(
        &self,
        var_face: &VariableFontFace<'_>,
        gid: u16,
        base_outline: &GlyphOutline,
        phantom: PhantomPoints,
        axis_settings: &[([u8; 4], f64)],
    ) -> Result<InterpolatedGlyphOutline, GvarError> {
        let normalized = var_face.normalize_user_coords(axis_settings);
        self.interpolate_outline(gid, base_outline, phantom, &normalized)
    }
}

// ============================================================================
// 5. Spec-Compliant Binary `GvarBuilder`
// ============================================================================

/// Single glyph tuple specification used when encoding a binary `gvar` table via [`GvarBuilder`].
#[derive(Debug, Clone, PartialEq)]
pub struct GvarTupleSpec {
    /// Peak coordinate vector (length = `axis_count`).
    pub peak: Vec<f32>,
    /// Optional shared tuple index; if `Some(idx)`, references `shared_tuples[idx]` instead of embedding.
    pub shared_tuple_index: Option<u16>,
    /// Optional intermediate region `(start, end)`.
    pub intermediate: Option<(Vec<f32>, Vec<f32>)>,
    /// Optional private point numbers; if `None`, uses the glyph's shared point numbers (or `All`).
    pub private_points: Option<PointNumberSet>,
    /// X-axis deltas matching the effective point count.
    pub deltas_x: Vec<i32>,
    /// Y-axis deltas matching the effective point count.
    pub deltas_y: Vec<i32>,
}

/// Per-glyph variation specification for [`GvarBuilder`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GvarGlyphSpec {
    pub shared_points: Option<PointNumberSet>,
    pub tuples: Vec<GvarTupleSpec>,
}

/// Spec-compliant binary OpenType `gvar` table builder supporting 16-bit and 32-bit offsets,
/// shared & embedded peak tuples, intermediate regions, and packed point/delta runs.
#[derive(Debug, Clone)]
pub struct GvarBuilder {
    axis_count: u16,
    use_32bit_offsets: bool,
    shared_tuples: Vec<Vec<f32>>,
    glyphs: Vec<Option<GvarGlyphSpec>>,
}

impl GvarBuilder {
    /// Create a new `gvar` table builder for `axis_count` variation axes.
    pub fn new(axis_count: u16, use_32bit_offsets: bool) -> Self {
        Self {
            axis_count,
            use_32bit_offsets,
            shared_tuples: Vec::new(),
            glyphs: Vec::new(),
        }
    }

    /// Add a shared peak tuple and return its index.
    pub fn add_shared_tuple(&mut self, peak: Vec<f32>) -> u16 {
        let idx = self.shared_tuples.len() as u16;
        self.shared_tuples.push(peak);
        idx
    }

    /// Append an empty glyph (no variation data) and return its glyph ID.
    pub fn push_empty_glyph(&mut self) -> u16 {
        let gid = self.glyphs.len() as u16;
        self.glyphs.push(None);
        gid
    }

    /// Append a glyph variation specification and return its glyph ID.
    pub fn push_glyph(&mut self, spec: GvarGlyphSpec) -> u16 {
        let gid = self.glyphs.len() as u16;
        self.glyphs.push(Some(spec));
        gid
    }

    /// Serialize the complete binary OpenType `gvar` table.
    pub fn build(&self) -> Vec<u8> {
        let glyph_count = self.glyphs.len() as u16;
        let axes = usize::from(self.axis_count);

        // Encode each glyph's GlyphVariationData block and record relative offsets.
        let mut gvd_blob = Vec::new();
        let mut rel_offsets: Vec<u32> = Vec::with_capacity(self.glyphs.len() + 1);
        rel_offsets.push(0);

        for spec_opt in &self.glyphs {
            if let Some(spec) = spec_opt
                && !spec.tuples.is_empty()
            {
                let encoded = encode_glyph_variation_data(spec, axes);
                gvd_blob.extend_from_slice(&encoded);
                // Short (16-bit) gvar offsets store `offset / 2`, so pad each block to 2 bytes.
                if !self.use_32bit_offsets && !gvd_blob.len().is_multiple_of(2) {
                    gvd_blob.push(0);
                }
            }
            rel_offsets.push(gvd_blob.len() as u32);
        }

        // Encode shared tuples blob.
        let mut shared_blob = Vec::with_capacity(self.shared_tuples.len() * axes * 2);
        for tuple in &self.shared_tuples {
            for a in 0..axes {
                let f = tuple.get(a).copied().unwrap_or(0.0);
                shared_blob.extend_from_slice(&encode_f2dot14(f).to_be_bytes());
            }
        }

        let offset_entry_size = if self.use_32bit_offsets {
            4usize
        } else {
            2usize
        };
        let offsets_size = rel_offsets.len() * offset_entry_size;
        let shared_tuples_offset = (20 + offsets_size) as u32;
        let gvd_array_offset = shared_tuples_offset + (shared_blob.len() as u32);

        let mut out = Vec::with_capacity((gvd_array_offset as usize) + gvd_blob.len());
        // Header (20 bytes)
        out.extend_from_slice(&1u16.to_be_bytes()); // majorVersion
        out.extend_from_slice(&0u16.to_be_bytes()); // minorVersion
        out.extend_from_slice(&self.axis_count.to_be_bytes());
        out.extend_from_slice(&(self.shared_tuples.len() as u16).to_be_bytes());
        out.extend_from_slice(&shared_tuples_offset.to_be_bytes());
        out.extend_from_slice(&glyph_count.to_be_bytes());
        out.extend_from_slice(&(u16::from(self.use_32bit_offsets)).to_be_bytes());
        out.extend_from_slice(&gvd_array_offset.to_be_bytes());

        // glyphVariationDataOffsets
        for &off in &rel_offsets {
            if self.use_32bit_offsets {
                out.extend_from_slice(&off.to_be_bytes());
            } else {
                out.extend_from_slice(&((off / 2) as u16).to_be_bytes());
            }
        }

        out.extend_from_slice(&shared_blob);
        out.extend_from_slice(&gvd_blob);
        out
    }
}

fn encode_glyph_variation_data(spec: &GvarGlyphSpec, axes: usize) -> Vec<u8> {
    let mut serialized = Vec::new();
    let has_shared = spec.shared_points.is_some();
    if let Some(ref shared_pts) = spec.shared_points {
        encode_packed_point_numbers(shared_pts, &mut serialized);
    }

    let mut hdr_bytes = Vec::new();
    for tuple in &spec.tuples {
        let mut tuple_ser = Vec::new();
        let has_private = tuple.private_points.is_some();
        if let Some(ref priv_pts) = tuple.private_points {
            encode_packed_point_numbers(priv_pts, &mut tuple_ser);
        }
        encode_packed_deltas(&tuple.deltas_x, &mut tuple_ser);
        encode_packed_deltas(&tuple.deltas_y, &mut tuple_ser);

        let mut tuple_index = if let Some(sidx) = tuple.shared_tuple_index {
            sidx & TUPLE_INDEX_MASK
        } else {
            TUPLE_EMBEDDED_PEAK
        };
        if tuple.intermediate.is_some() {
            tuple_index |= TUPLE_INTERMEDIATE_REGION;
        }
        if has_private {
            tuple_index |= TUPLE_PRIVATE_POINT_NUMBERS;
        }

        hdr_bytes.extend_from_slice(&(tuple_ser.len() as u16).to_be_bytes());
        hdr_bytes.extend_from_slice(&tuple_index.to_be_bytes());

        if tuple.shared_tuple_index.is_none() {
            for a in 0..axes {
                let f = tuple.peak.get(a).copied().unwrap_or(0.0);
                hdr_bytes.extend_from_slice(&encode_f2dot14(f).to_be_bytes());
            }
        }
        if let Some((ref start, ref end)) = tuple.intermediate {
            for a in 0..axes {
                let f = start.get(a).copied().unwrap_or(0.0);
                hdr_bytes.extend_from_slice(&encode_f2dot14(f).to_be_bytes());
            }
            for a in 0..axes {
                let f = end.get(a).copied().unwrap_or(0.0);
                hdr_bytes.extend_from_slice(&encode_f2dot14(f).to_be_bytes());
            }
        }

        serialized.extend_from_slice(&tuple_ser);
    }

    let mut out = Vec::with_capacity(4 + hdr_bytes.len() + serialized.len());
    let mut raw_count = (spec.tuples.len() as u16) & TUPLE_COUNT_MASK;
    if has_shared {
        raw_count |= SHARED_POINT_NUMBERS_FLAG;
    }
    let data_offset = (4 + hdr_bytes.len()) as u16;
    out.extend_from_slice(&raw_count.to_be_bytes());
    out.extend_from_slice(&data_offset.to_be_bytes());
    out.extend_from_slice(&hdr_bytes);
    out.extend_from_slice(&serialized);
    out
}

// ============================================================================
// 6. Big-Endian Binary Helpers
// ============================================================================

#[inline]
fn read_u16_be(data: &[u8], offset: usize) -> Result<u16, GvarError> {
    let s = data
        .get(offset..offset + 2)
        .ok_or(GvarError::Truncated(offset + 2))?;
    Ok(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
fn read_u32_be(data: &[u8], offset: usize) -> Result<u32, GvarError> {
    let s = data
        .get(offset..offset + 4)
        .ok_or(GvarError::Truncated(offset + 4))?;
    Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn read_f2dot14_be(data: &[u8], offset: usize) -> Result<f32, GvarError> {
    let raw = read_u16_be(data, offset)? as i16;
    Ok(f32::from(raw) / 16384.0)
}

#[inline]
fn encode_f2dot14(v: f32) -> i16 {
    (v * 16384.0).round().clamp(-32768.0, 32767.0) as i16
}
