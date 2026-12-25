//! Hancom Drop-Cap (`문단 첫 글자 장식`) Multi-Line Wrap & Contour Exclusion Engine.
//!
//! Computes exact bounding boxes, optical cap-height / baseline vertical alignment,
//! custom polygon contour insets, rectangular & glyph-silhouette stepped wrapping
//! exclusions across 2-, 3-, 4-, or N-line spans, margin-hanging drop-caps, and
//! spillover exclusions when a short paragraph carries a taller drop-cap.
//!
//! 100% pure Rust, zero `unsafe`, 100% `wasm32`-safe.

use crate::model::DropCapStyle;
use crate::units::{ColorRef, RectPx};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

const GEOM_EPS: f64 = 1e-6;
const DEFAULT_MITER_LIMIT: f64 = 3.0;
const MIN_EFFECTIVE_LINE_WIDTH_PX: f64 = 16.0;

/// Number of body text lines spanned vertically by a Hancom drop-cap (`문단 첫 글자 장식`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DropCapLineSpan {
    /// 2-line drop-cap (`2줄`).
    Lines2,
    /// 3-line drop-cap (`3줄`, standard editorial default).
    #[default]
    Lines3,
    /// 4-line drop-cap (`4줄`, magazine display).
    Lines4,
    /// Custom positive line span (clamped to `1..=12` during layout).
    Custom(u8),
}

impl DropCapLineSpan {
    /// Return the effective number of body lines spanned (`>= 1`).
    #[inline]
    pub const fn line_count(self) -> usize {
        match self {
            Self::Lines2 => 2,
            Self::Lines3 => 3,
            Self::Lines4 => 4,
            Self::Custom(n) => {
                if n == 0 {
                    1
                } else if n > 12 {
                    12
                } else {
                    n as usize
                }
            }
        }
    }

    /// Map a canonical model [`DropCapStyle`] into a [`DropCapLineSpan`].
    #[inline]
    pub const fn from_model_style(style: DropCapStyle) -> Option<Self> {
        match style {
            DropCapStyle::None => None,
            DropCapStyle::DoubleLine => Some(Self::Lines2),
            DropCapStyle::TripleLine => Some(Self::Lines3),
            DropCapStyle::Margin => Some(Self::Lines3),
        }
    }

    /// Convert back to the closest canonical model [`DropCapStyle`].
    #[inline]
    pub const fn to_model_style(self, placement: DropCapPlacementMode) -> DropCapStyle {
        if matches!(placement, DropCapPlacementMode::InMargin) {
            return DropCapStyle::Margin;
        }
        match self.line_count() {
            0..=2 => DropCapStyle::DoubleLine,
            _ => DropCapStyle::TripleLine,
        }
    }
}

/// Horizontal placement mode of the drop-cap relative to the paragraph's left column edge.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum DropCapPlacementMode {
    /// Drop-cap sits flush inside the left edge of the text column; wrapped lines step right.
    #[default]
    InBody,
    /// Drop-cap hangs completely in the left margin (`여백`); body lines keep full width.
    InMargin,
    /// Drop-cap overhangs partially into the left margin by `overhang_ratio` (`0.0..=1.0`).
    HangingPartial { overhang_ratio: f64 },
}

/// Vertical alignment strategy for matching the drop-cap glyph against body line metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DropCapVerticalAlign {
    /// Align top of the glyph's cap-height to line 0's ascender and bottom of glyph baseline
    /// to the Nth spanned line's baseline (classic Hancom/editorial optical alignment).
    #[default]
    CapHeightToFirstAscender,
    /// Align top of the glyph bounding box to line 0's top edge and bottom to line N-1's bottom.
    TopOfLineBox,
    /// Align drop-cap baseline strictly to line N-1's baseline while sizing from cap-height.
    BaselineToNthLine,
    /// Vertically center the glyph box across the combined height of the N spanned lines.
    CenteredAcrossSpan,
}

/// Exclusion contour geometry mode for wrapping body text lines beside the drop-cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DropCapWrapShape {
    /// Axis-aligned bounding rectangle exclusion (uniform indentation across spanned lines).
    #[default]
    Rectangular,
    /// Stepped contour wrapping following the glyph's polygonal silhouette (e.g., `A`, `L`, `T`, `V`).
    GlyphSilhouette,
    /// Caller-supplied custom polygon contour (with optional positive/negative inset).
    CustomPolygon,
}

/// Normalized typographic font metrics used to compute optical drop-cap scaling and baseline placement.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DropCapFontMetrics {
    /// Units per EM (informational / normalization reference, e.g. `1000.0` or `2048.0`).
    pub units_per_em: f64,
    /// Ascender height as a fraction of EM (e.g. `0.85`).
    pub ascender_ratio: f64,
    /// Descender depth below baseline as a positive fraction of EM (e.g. `0.20`).
    pub descender_ratio: f64,
    /// Cap-height above baseline as a fraction of EM (e.g. `0.72` Latin, `0.86` Hangul).
    pub cap_height_ratio: f64,
    /// x-height above baseline as a fraction of EM (e.g. `0.52`).
    pub x_height_ratio: f64,
    /// Nominal glyph advance width as a fraction of EM (e.g. `0.78` Latin, `1.0` Hangul).
    pub advance_width_ratio: f64,
    /// Left side-bearing as a fraction of EM.
    pub left_side_bearing_ratio: f64,
    /// Right side-bearing as a fraction of EM.
    pub right_side_bearing_ratio: f64,
}

impl Default for DropCapFontMetrics {
    fn default() -> Self {
        Self::hangul_batang()
    }
}

impl DropCapFontMetrics {
    /// Canonical Hancom Hangul serif (`함초롬바탕` / `바탕`) metrics.
    pub const fn hangul_batang() -> Self {
        Self {
            units_per_em: 1000.0,
            ascender_ratio: 0.88,
            descender_ratio: 0.12,
            cap_height_ratio: 0.84,
            x_height_ratio: 0.72,
            advance_width_ratio: 1.00,
            left_side_bearing_ratio: 0.04,
            right_side_bearing_ratio: 0.04,
        }
    }

    /// Canonical Latin editorial serif metrics.
    pub const fn latin_serif() -> Self {
        Self {
            units_per_em: 1000.0,
            ascender_ratio: 0.82,
            descender_ratio: 0.22,
            cap_height_ratio: 0.72,
            x_height_ratio: 0.48,
            advance_width_ratio: 0.78,
            left_side_bearing_ratio: 0.03,
            right_side_bearing_ratio: 0.03,
        }
    }

    /// Canonical Latin grotesque / sans-serif metrics.
    pub const fn latin_sans() -> Self {
        Self {
            units_per_em: 1000.0,
            ascender_ratio: 0.85,
            descender_ratio: 0.21,
            cap_height_ratio: 0.74,
            x_height_ratio: 0.54,
            advance_width_ratio: 0.74,
            left_side_bearing_ratio: 0.03,
            right_side_bearing_ratio: 0.03,
        }
    }

    /// Effective inked glyph width ratio (`advance - lsb - rsb`), clamped positive.
    #[inline]
    pub fn ink_width_ratio(self) -> f64 {
        let raw = self.advance_width_ratio
            - self.left_side_bearing_ratio.max(0.0)
            - self.right_side_bearing_ratio.max(0.0);
        raw.max(0.25)
    }

    /// Effective cap-height ratio clamped into safe typographic bounds.
    #[inline]
    pub fn safe_cap_height_ratio(self) -> f64 {
        self.cap_height_ratio.clamp(0.35, 1.15)
    }

    /// Effective ascender + descender total EM box height ratio.
    #[inline]
    pub fn line_box_ratio(self) -> f64 {
        (self.ascender_ratio.max(0.4) + self.descender_ratio.max(0.0)).max(0.5)
    }
}

/// 2D point in CSS pixels (`+X` rightward, `+Y` downward).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Point2D {
    pub x: f64,
    pub y: f64,
}

impl Point2D {
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, other: Self) -> Self {
        Self {
            x: self.x + other.x,
            y: self.y + other.y,
        }
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }

    #[inline]
    pub fn scale(self, factor: f64) -> Self {
        Self {
            x: self.x * factor,
            y: self.y * factor,
        }
    }

    #[inline]
    pub fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y
    }

    #[inline]
    pub fn cross(self, other: Self) -> f64 {
        self.x * other.y - self.y * other.x
    }

    #[inline]
    pub fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    #[inline]
    pub fn distance_to(self, other: Self) -> f64 {
        self.sub(other).length()
    }

    #[inline]
    pub fn normalized(self) -> Option<Self> {
        let len = self.length();
        if len <= GEOM_EPS || !len.is_finite() {
            None
        } else {
            Some(Self {
                x: self.x / len,
                y: self.y / len,
            })
        }
    }
}

/// Closed 2D polygon used for drop-cap glyph silhouettes and custom exclusion contours.
///
/// Coordinates use screen/page space (`+X` right, `+Y` down). Positive signed area from
/// the shoelace formula corresponds to clockwise winding in screen coordinates.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ContourPolygon {
    pub vertices: Vec<Point2D>,
}

impl ContourPolygon {
    /// Construct a polygon from raw vertices.
    pub fn new(vertices: Vec<Point2D>) -> Self {
        Self { vertices }
    }

    /// Construct a closed rectangular contour polygon from a [`RectPx`].
    pub fn from_rect(rect: RectPx) -> Self {
        let x0 = rect.x;
        let y0 = rect.y;
        let x1 = rect.x + rect.width.max(0.0);
        let y1 = rect.y + rect.height.max(0.0);
        Self {
            vertices: vec![
                Point2D::new(x0, y0),
                Point2D::new(x1, y0),
                Point2D::new(x1, y1),
                Point2D::new(x0, y1),
            ],
        }
    }

    /// Returns `true` when the polygon has at least 3 finite vertices and non-zero area.
    pub fn is_valid(&self) -> bool {
        self.vertices.len() >= 3
            && self.vertices.iter().all(|v| v.is_finite())
            && self.area() > GEOM_EPS
    }

    /// Signed area via the shoelace formula (`> 0` is clockwise in `+Y`-down page space).
    pub fn signed_area(&self) -> f64 {
        let n = self.vertices.len();
        if n < 3 {
            return 0.0;
        }
        let mut sum = 0.0;
        for i in 0..n {
            let a = self.vertices[i];
            let b = self.vertices[(i + 1) % n];
            sum += a.x * b.y - b.x * a.y;
        }
        0.5 * sum
    }

    /// Unsigned polygon area in square pixels.
    #[inline]
    pub fn area(&self) -> f64 {
        self.signed_area().abs()
    }

    /// Ensure clockwise winding in `+Y`-down screen coordinates (so inward normal of edge `a->b`
    /// is right-hand `(-dy, dx)` normalized).
    pub fn ensure_screen_cw(&mut self) {
        if self.signed_area() < 0.0 {
            self.vertices.reverse();
        }
    }

    /// Return an axis-aligned bounding rectangle covering all vertices.
    pub fn bounding_rect(&self) -> Option<RectPx> {
        let first = *self.vertices.first()?;
        let mut min_x = first.x;
        let mut max_x = first.x;
        let mut min_y = first.y;
        let mut max_y = first.y;
        for &v in &self.vertices[1..] {
            if !v.is_finite() {
                continue;
            }
            min_x = min_x.min(v.x);
            max_x = max_x.max(v.x);
            min_y = min_y.min(v.y);
            max_y = max_y.max(v.y);
        }
        Some(RectPx {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).max(0.0),
            height: (max_y - min_y).max(0.0),
        })
    }

    /// Map a normalized `[0..1] × [0..1]` polygon into a target world-space [`RectPx`].
    pub fn transform_from_unit_box(&self, target: RectPx) -> Self {
        let w = target.width.max(0.0);
        let h = target.height.max(0.0);
        let vertices = self
            .vertices
            .iter()
            .map(|p| Point2D::new(target.x + p.x * w, target.y + p.y * h))
            .collect();
        let mut poly = Self { vertices };
        poly.ensure_screen_cw();
        poly
    }

    /// Remove duplicate and nearly-collinear vertices.
    pub fn simplify_collinear(&self, eps: f64) -> Self {
        let n = self.vertices.len();
        if n < 3 {
            return self.clone();
        }
        // Step 1: drop consecutive near-duplicates.
        let mut dedup: Vec<Point2D> = Vec::with_capacity(n);
        for &p in &self.vertices {
            if dedup.last().is_none_or(|prev| prev.distance_to(p) > eps) {
                dedup.push(p);
            }
        }
        if dedup.len() >= 2 && dedup[0].distance_to(*dedup.last().unwrap_or(&dedup[0])) <= eps {
            dedup.pop();
        }
        if dedup.len() < 3 {
            return Self { vertices: dedup };
        }
        // Step 2: drop collinear middle vertices.
        let m = dedup.len();
        let mut out = Vec::with_capacity(m);
        for i in 0..m {
            let prev = dedup[(i + m - 1) % m];
            let curr = dedup[i];
            let next = dedup[(i + 1) % m];
            let v1 = curr.sub(prev);
            let v2 = next.sub(curr);
            let area2 = v1.cross(v2).abs();
            let scale = (v1.length() * v2.length()).max(GEOM_EPS);
            if area2 / scale > eps {
                out.push(curr);
            }
        }
        if out.len() < 3 {
            Self { vertices: dedup }
        } else {
            Self { vertices: out }
        }
    }

    /// Ray-casting point-in-polygon test.
    pub fn contains_point(&self, point: Point2D) -> bool {
        let n = self.vertices.len();
        if n < 3 {
            return false;
        }
        let mut inside = false;
        let mut j = n - 1;
        for i in 0..n {
            let pi = self.vertices[i];
            let pj = self.vertices[j];
            let crosses_y = (pi.y > point.y) != (pj.y > point.y);
            if crosses_y {
                let x_intersect = pj.x + (point.y - pj.y) * (pi.x - pj.x) / (pi.y - pj.y);
                if point.x < x_intersect {
                    inside = !inside;
                }
            }
            j = i;
        }
        inside
    }

    /// Offset every polygon edge inward (`inset_px > 0.0`) or outward (`inset_px < 0.0`)
    /// with miter-clamped corner joins.
    ///
    /// If a large positive inset collapses the polygon to zero/inverted area, falls back to
    /// a shrunken safe polygon around the centroid or the original polygon clamped gently.
    pub fn offset_inset(&self, inset_px: f64, miter_limit: f64) -> Self {
        if inset_px.abs() <= GEOM_EPS || self.vertices.len() < 3 {
            return self.clone();
        }
        let mut base = self.simplify_collinear(1e-4);
        base.ensure_screen_cw();
        let n = base.vertices.len();
        if n < 3 {
            return self.clone();
        }
        let miter = miter_limit.max(1.0);

        // Compute offset edge lines: for screen-CW edge a -> b with dir (dx, dy),
        // inward normal in +Y-down coordinates is (-dy, dx) / len.
        let mut edge_normals: Vec<Point2D> = Vec::with_capacity(n);
        let mut edge_origins: Vec<Point2D> = Vec::with_capacity(n);
        let mut edge_dirs: Vec<Point2D> = Vec::with_capacity(n);
        let mut edge_start_verts: Vec<Point2D> = Vec::with_capacity(n);

        for i in 0..n {
            let a = base.vertices[i];
            let b = base.vertices[(i + 1) % n];
            let d = match b.sub(a).normalized() {
                Some(dir) => dir,
                None => continue,
            };
            // Verify inward normal orientation: for CW in +Y-down (e.g., (0,0)->(1,0) top edge),
            // dir=(1,0), inward is downward (0,+1) = (-dy, dx).
            let inward = Point2D::new(-d.y, d.x);
            let shifted_a = a.add(inward.scale(inset_px));
            edge_normals.push(inward);
            edge_origins.push(shifted_a);
            edge_dirs.push(d);
            edge_start_verts.push(a);
        }

        let m = edge_dirs.len();
        if m < 3 {
            return base;
        }

        let mut offset_verts: Vec<Point2D> = Vec::with_capacity(m);
        for i in 0..m {
            let prev = (i + m - 1) % m;
            let p1 = edge_origins[prev];
            let d1 = edge_dirs[prev];
            let p2 = edge_origins[i];
            let d2 = edge_dirs[i];
            let orig_v = edge_start_verts[i];

            let denom = d1.cross(d2);
            let candidate = if denom.abs() > 1e-5 {
                let t = p2.sub(p1).cross(d2) / denom;
                p1.add(d1.scale(t))
            } else {
                // Nearly parallel consecutive edges: average their shifted normals.
                let avg_n = edge_normals[prev]
                    .add(edge_normals[i])
                    .normalized()
                    .unwrap_or(edge_normals[i]);
                orig_v.add(avg_n.scale(inset_px))
            };

            // Clamp excessive sharp-corner miter spikes.
            let delta = candidate.sub(orig_v);
            let max_shift = inset_px.abs() * miter;
            let clamped = if delta.length() > max_shift
                && max_shift > GEOM_EPS
                && let Some(dir) = delta.normalized()
            {
                orig_v.add(dir.scale(max_shift))
            } else {
                candidate
            };
            offset_verts.push(clamped);
        }

        let mut result = Self {
            vertices: offset_verts,
        };
        // Guard against topological inversion on extreme positive insets.
        if inset_px > 0.0 {
            let orig_area = base.area();
            let new_signed = result.signed_area();
            if new_signed <= GEOM_EPS || new_signed > orig_area * 1.01 {
                // Shrink safely toward centroid preserving shape.
                if let Some(bbox) = base.bounding_rect() {
                    let cx = bbox.x + bbox.width * 0.5;
                    let cy = bbox.y + bbox.height * 0.5;
                    let shrink_x =
                        ((bbox.width - 2.0 * inset_px) / bbox.width.max(GEOM_EPS)).clamp(0.15, 1.0);
                    let shrink_y = ((bbox.height - 2.0 * inset_px) / bbox.height.max(GEOM_EPS))
                        .clamp(0.15, 1.0);
                    let scale = shrink_x.min(shrink_y);
                    let scaled = base
                        .vertices
                        .iter()
                        .map(|v| Point2D::new(cx + (v.x - cx) * scale, cy + (v.y - cy) * scale))
                        .collect();
                    return Self { vertices: scaled };
                }
                return base;
            }
        }
        result.ensure_screen_cw();
        result
    }

    /// Compute exact horizontal extent `(min_x, max_x)` of the polygon at scanline `Y = y`.
    pub fn horizontal_extent_at_y(&self, y: f64) -> Option<(f64, f64)> {
        let n = self.vertices.len();
        if n < 3 {
            return None;
        }
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut hit = false;

        for i in 0..n {
            let a = self.vertices[i];
            let b = self.vertices[(i + 1) % n];

            // Horizontal edge coinciding with scanline.
            if (a.y - y).abs() <= GEOM_EPS && (b.y - y).abs() <= GEOM_EPS {
                min_x = min_x.min(a.x.min(b.x));
                max_x = max_x.max(a.x.max(b.x));
                hit = true;
                continue;
            }

            let y_lo = a.y.min(b.y);
            let y_hi = a.y.max(b.y);
            if y >= y_lo - GEOM_EPS && y <= y_hi + GEOM_EPS && (b.y - a.y).abs() > GEOM_EPS {
                let t = ((y - a.y) / (b.y - a.y)).clamp(0.0, 1.0);
                let x = a.x + t * (b.x - a.x);
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                hit = true;
            }
        }

        if hit && min_x.is_finite() && max_x.is_finite() {
            Some((min_x, max_x))
        } else {
            None
        }
    }

    /// Compute the exact worst-case horizontal exclusion span `(min_x, max_x)` across the
    /// entire vertical band `[y_top, y_bottom]`.
    ///
    /// Inspects both band boundary scanlines, every polygon vertex falling inside `[y_top, y_bottom]`,
    /// and `samples` intermediate scanlines for robust numerical stability.
    pub fn horizontal_extent_in_band(
        &self,
        y_top: f64,
        y_bottom: f64,
        samples: usize,
    ) -> Option<(f64, f64)> {
        let lo = y_top.min(y_bottom);
        let hi = y_top.max(y_bottom);
        let bbox = self.bounding_rect()?;
        let poly_top = bbox.y;
        let poly_bottom = bbox.y + bbox.height;
        if hi < poly_top - GEOM_EPS || lo > poly_bottom + GEOM_EPS {
            return None;
        }

        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut found = false;

        let mut consider_span = |span: Option<(f64, f64)>| {
            if let Some((sx0, sx1)) = span {
                min_x = min_x.min(sx0);
                max_x = max_x.max(sx1);
                found = true;
            }
        };

        // 1. Clamp query band to polygon vertical domain.
        let eff_lo = lo.max(poly_top);
        let eff_hi = hi.min(poly_bottom);
        consider_span(self.horizontal_extent_at_y(eff_lo));
        consider_span(self.horizontal_extent_at_y(eff_hi));

        // 2. Include all polygon vertices lying inside [lo, hi] (exact extrema for linear edges).
        for &v in &self.vertices {
            if v.y >= lo - GEOM_EPS && v.y <= hi + GEOM_EPS {
                consider_span(Some((v.x, v.x)));
            }
        }

        // 3. Intermediate scanline samples for complete coverage of non-convex notches.
        let steps = samples.clamp(2, 32);
        let span_h = (eff_hi - eff_lo).max(0.0);
        if span_h > GEOM_EPS {
            for s in 1..steps {
                let frac = (s as f64) / (steps as f64);
                let y = eff_lo + span_h * frac;
                consider_span(self.horizontal_extent_at_y(y));
            }
        }

        if found && min_x.is_finite() && max_x.is_finite() {
            Some((min_x, max_x))
        } else {
            None
        }
    }

    /// Compute the convex hull of this polygon via Andrew's monotone chain algorithm.
    pub fn convex_hull(&self) -> Self {
        let mut pts: Vec<Point2D> = self
            .vertices
            .iter()
            .copied()
            .filter(|p| p.is_finite())
            .collect();
        if pts.len() <= 3 {
            let mut out = Self { vertices: pts };
            out.ensure_screen_cw();
            return out;
        }
        pts.sort_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y)));

        let mut lower: Vec<Point2D> = Vec::with_capacity(pts.len());
        for &p in &pts {
            while lower.len() >= 2 {
                let o = lower[lower.len() - 2];
                let a = lower[lower.len() - 1];
                if a.sub(o).cross(p.sub(o)) <= 0.0 {
                    lower.pop();
                } else {
                    break;
                }
            }
            lower.push(p);
        }

        let mut upper: Vec<Point2D> = Vec::with_capacity(pts.len());
        for &p in pts.iter().rev() {
            while upper.len() >= 2 {
                let o = upper[upper.len() - 2];
                let a = upper[upper.len() - 1];
                if a.sub(o).cross(p.sub(o)) <= 0.0 {
                    upper.pop();
                } else {
                    break;
                }
            }
            upper.push(p);
        }

        lower.pop();
        upper.pop();
        lower.extend(upper);
        let mut hull = Self { vertices: lower };
        hull.ensure_screen_cw();
        hull
    }
}

/// Canonical glyph silhouette profiles normalized to `[0..1] × [0..1]`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub enum GlyphContourTemplate {
    /// Full rectangular bounding box (`H`, `M`, `N`, `E`, `B`, square blocks).
    #[default]
    RectangularBox,
    /// Slightly chamfered square matching Hangul / CJK fullwidth syllables (`가`, `한`, `文`).
    HangulSquare,
    /// Upward-pointing triangle (`A`, `Δ`) — narrow at top, wide at baseline.
    TriangularA,
    /// Downward-pointing triangle (`V`) — wide at top, narrow at baseline.
    TriangularV,
    /// L-shaped profile (`L`) — narrow stem on top two-thirds, wide foot at bottom.
    SlantedL,
    /// T-shaped profile (`T`) — wide crossbar at top, narrow centered stem below.
    SlantedT,
    /// P-shaped profile (`P`) — upper bowl, narrow lower stem.
    SlantedP,
    /// F-shaped profile (`F`) — top and mid arms, narrow lower stem.
    SlantedF,
    /// Y-shaped profile (`Y`) — upper V-fork tapering into centered lower stem.
    DiagonalY,
    /// W-shaped profile (`W`) — wide top tapering moderately downward.
    DiagonalW,
    /// Elliptical profile (`O`, `Q`, `C`, `G`, `0`) — curved corners inset slightly on top/bottom lines.
    RoundO,
    /// Explicit normalized `[0..1] × [0..1]` polygon silhouette.
    Custom(ContourPolygon),
}

impl GlyphContourTemplate {
    /// Automatically choose the best typographic silhouette profile for a leading character.
    pub fn for_char(ch: char) -> Self {
        match ch {
            'A' | 'À'..='Å' | 'Λ' | 'Δ' => Self::TriangularA,
            'V' | 'v' => Self::TriangularV,
            'L' => Self::SlantedL,
            'T' | '7' => Self::SlantedT,
            'P' => Self::SlantedP,
            'F' => Self::SlantedF,
            'Y' | 'y' => Self::DiagonalY,
            'W' | 'w' => Self::DiagonalW,
            'O' | 'Q' | 'C' | 'G' | 'D' | '0' | 'o' => Self::RoundO,
            c if is_hangul_or_cjk(c) => Self::HangulSquare,
            _ => Self::RectangularBox,
        }
    }

    /// Generate the normalized `[0..1] × [0..1]` polygon for this silhouette profile.
    pub fn normalized_polygon(&self) -> ContourPolygon {
        let pts = match self {
            Self::RectangularBox => vec![
                Point2D::new(0.0, 0.0),
                Point2D::new(1.0, 0.0),
                Point2D::new(1.0, 1.0),
                Point2D::new(0.0, 1.0),
            ],
            Self::HangulSquare => vec![
                Point2D::new(0.04, 0.0),
                Point2D::new(0.96, 0.0),
                Point2D::new(1.0, 0.05),
                Point2D::new(1.0, 0.95),
                Point2D::new(0.96, 1.0),
                Point2D::new(0.04, 1.0),
                Point2D::new(0.0, 0.95),
                Point2D::new(0.0, 0.05),
            ],
            Self::TriangularA => vec![
                Point2D::new(0.42, 0.0),
                Point2D::new(0.58, 0.0),
                Point2D::new(1.0, 1.0),
                Point2D::new(0.0, 1.0),
            ],
            Self::TriangularV => vec![
                Point2D::new(0.0, 0.0),
                Point2D::new(1.0, 0.0),
                Point2D::new(0.58, 1.0),
                Point2D::new(0.42, 1.0),
            ],
            Self::SlantedL => vec![
                Point2D::new(0.0, 0.0),
                Point2D::new(0.36, 0.0),
                Point2D::new(0.36, 0.72),
                Point2D::new(1.0, 0.72),
                Point2D::new(1.0, 1.0),
                Point2D::new(0.0, 1.0),
            ],
            Self::SlantedT => vec![
                Point2D::new(0.0, 0.0),
                Point2D::new(1.0, 0.0),
                Point2D::new(1.0, 0.24),
                Point2D::new(0.64, 0.24),
                Point2D::new(0.64, 1.0),
                Point2D::new(0.36, 1.0),
                Point2D::new(0.36, 0.24),
                Point2D::new(0.0, 0.24),
            ],
            Self::SlantedP => vec![
                Point2D::new(0.0, 0.0),
                Point2D::new(0.86, 0.0),
                Point2D::new(1.0, 0.14),
                Point2D::new(1.0, 0.44),
                Point2D::new(0.84, 0.58),
                Point2D::new(0.38, 0.58),
                Point2D::new(0.38, 1.0),
                Point2D::new(0.0, 1.0),
            ],
            Self::SlantedF => vec![
                Point2D::new(0.0, 0.0),
                Point2D::new(1.0, 0.0),
                Point2D::new(1.0, 0.22),
                Point2D::new(0.82, 0.42),
                Point2D::new(0.82, 0.58),
                Point2D::new(0.36, 0.58),
                Point2D::new(0.36, 1.0),
                Point2D::new(0.0, 1.0),
            ],
            Self::DiagonalY => vec![
                Point2D::new(0.0, 0.0),
                Point2D::new(1.0, 0.0),
                Point2D::new(0.64, 0.52),
                Point2D::new(0.64, 1.0),
                Point2D::new(0.36, 1.0),
                Point2D::new(0.36, 0.52),
            ],
            Self::DiagonalW => vec![
                Point2D::new(0.0, 0.0),
                Point2D::new(1.0, 0.0),
                Point2D::new(0.82, 1.0),
                Point2D::new(0.18, 1.0),
            ],
            Self::RoundO => {
                let segments = 16usize;
                let mut ring = Vec::with_capacity(segments);
                for i in 0..segments {
                    let theta = 2.0 * PI * (i as f64) / (segments as f64);
                    // Clockwise in +Y-down space starts from right (cos, sin).
                    let x = 0.5 + 0.5 * theta.cos();
                    let y = 0.5 + 0.5 * theta.sin();
                    ring.push(Point2D::new(x, y));
                }
                ring
            }
            Self::Custom(poly) => return poly.clone(),
        };
        let mut poly = ContourPolygon::new(pts);
        poly.ensure_screen_cw();
        poly
    }
}

/// Optional decorative box border/background applied to a Hancom `문단 첫 글자 장식`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DropCapBorderSpec {
    pub stroke_width_px: f64,
    pub padding_left_px: f64,
    pub padding_right_px: f64,
    pub padding_top_px: f64,
    pub padding_bottom_px: f64,
    pub corner_radius_px: f64,
    pub border_color: ColorRef,
    pub fill_color: Option<ColorRef>,
}

impl Default for DropCapBorderSpec {
    fn default() -> Self {
        Self {
            stroke_width_px: 1.0,
            padding_left_px: 3.0,
            padding_right_px: 3.0,
            padding_top_px: 2.0,
            padding_bottom_px: 2.0,
            corner_radius_px: 0.0,
            border_color: ColorRef::BLACK,
            fill_color: None,
        }
    }
}

/// Complete specification for a paragraph's Hancom Drop-Cap (`문단 첫 글자 장식`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropCapSpec {
    /// Leading character(s) rendered as the drop-cap (typically 1 grapheme, e.g. `"한"` or `"A"`).
    pub glyph_text: String,
    /// Number of body lines spanned vertically (`Lines2`, `Lines3`, `Lines4`, or `Custom`).
    pub line_span: DropCapLineSpan,
    /// Horizontal placement (`InBody`, `InMargin`, `HangingPartial`).
    pub placement: DropCapPlacementMode,
    /// Vertical optical alignment rule.
    pub vertical_align: DropCapVerticalAlign,
    /// Exclusion shape (`Rectangular`, `GlyphSilhouette`, or `CustomPolygon`).
    pub wrap_shape: DropCapWrapShape,
    /// Horizontal clearance gap between the drop-cap right contour and wrapped body text (px).
    pub right_gap_px: f64,
    /// Vertical clearance gap below the drop-cap bottom edge before full-width lines resume (px).
    pub bottom_gap_px: f64,
    /// Polygon inset in pixels (`> 0` tightens contour inward; `< 0` expands contour outward).
    pub polygon_inset_px: f64,
    /// Optional explicit silhouette template overriding automatic `GlyphContourTemplate::for_char`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silhouette_override: Option<GlyphContourTemplate>,
    /// Optional custom world-or-normalized polygon used when `wrap_shape == CustomPolygon`.
    /// When `custom_polygon_is_normalized == true`, vertices are mapped onto the glyph box `[0..1]²`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_polygon: Option<ContourPolygon>,
    /// Whether `custom_polygon` uses normalized `[0..1] × [0..1]` coordinates (`true`) or absolute px.
    pub custom_polygon_is_normalized: bool,
    /// Font metrics for optical cap-height / baseline / advance calculations.
    pub font_metrics: DropCapFontMetrics,
    /// Optional Hancom decorative frame border around the drop-cap character.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<DropCapBorderSpec>,
    /// Additional optical scaling factor (default `1.0`).
    pub optical_scale: f64,
    /// Minimum remaining line width reserved for wrapped body text (px).
    pub min_remaining_line_width_px: f64,
    /// Number of horizontal scanline samples per line band during contour intersection.
    pub contour_samples_per_line: usize,
}

impl Default for DropCapSpec {
    fn default() -> Self {
        Self {
            glyph_text: "가".to_string(),
            line_span: DropCapLineSpan::Lines3,
            placement: DropCapPlacementMode::InBody,
            vertical_align: DropCapVerticalAlign::CapHeightToFirstAscender,
            wrap_shape: DropCapWrapShape::Rectangular,
            right_gap_px: 6.0,
            bottom_gap_px: 2.0,
            polygon_inset_px: 0.0,
            silhouette_override: None,
            custom_polygon: None,
            custom_polygon_is_normalized: true,
            font_metrics: DropCapFontMetrics::hangul_batang(),
            border: None,
            optical_scale: 1.0,
            min_remaining_line_width_px: 48.0,
            contour_samples_per_line: 8,
        }
    }
}

impl DropCapSpec {
    /// Create a clean rectangular drop-cap specification for `glyph` spanning `line_span` lines.
    pub fn rectangular(glyph: impl Into<String>, line_span: DropCapLineSpan) -> Self {
        let text = glyph.into();
        let metrics = infer_metrics_for_text(&text);
        Self {
            glyph_text: text,
            line_span,
            wrap_shape: DropCapWrapShape::Rectangular,
            font_metrics: metrics,
            ..Self::default()
        }
    }

    /// Create a glyph-silhouette stepped-contour drop-cap specification.
    pub fn silhouette(
        glyph: impl Into<String>,
        line_span: DropCapLineSpan,
        right_gap_px: f64,
        polygon_inset_px: f64,
    ) -> Self {
        let text = glyph.into();
        let metrics = infer_metrics_for_text(&text);
        Self {
            glyph_text: text,
            line_span,
            wrap_shape: DropCapWrapShape::GlyphSilhouette,
            right_gap_px,
            polygon_inset_px,
            font_metrics: metrics,
            ..Self::default()
        }
    }

    /// Create a drop-cap spec from a canonical model [`DropCapStyle`].
    pub fn from_model_style(glyph: impl Into<String>, style: DropCapStyle) -> Option<Self> {
        let span = DropCapLineSpan::from_model_style(style)?;
        let mut spec = Self::rectangular(glyph, span);
        if matches!(style, DropCapStyle::Margin) {
            spec.placement = DropCapPlacementMode::InMargin;
        }
        Some(spec)
    }

    /// Resolve the active [`GlyphContourTemplate`] for this drop-cap.
    pub fn resolved_template(&self) -> GlyphContourTemplate {
        if let Some(ref custom) = self.silhouette_override {
            return custom.clone();
        }
        if let Some(ch) = self.glyph_text.chars().next() {
            GlyphContourTemplate::for_char(ch)
        } else {
            GlyphContourTemplate::RectangularBox
        }
    }
}

/// Geometry of a single body text line band participating in drop-cap wrapping.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LineBandSpec {
    pub line_index: usize,
    pub y_top_px: f64,
    pub height_px: f64,
    /// Distance from `y_top_px` down to the line's baseline (px).
    pub baseline_offset_px: f64,
    /// Ascender height above the baseline (px).
    pub ascender_px: f64,
    /// Descender depth below the baseline (px).
    pub descender_px: f64,
    /// Unindented left x coordinate of this line in page space (px).
    pub base_left_x_px: f64,
    /// Full unindented width of this line in page space (px).
    pub base_width_px: f64,
}

impl LineBandSpec {
    /// Bottom Y coordinate of this line band.
    #[inline]
    pub fn y_bottom_px(self) -> f64 {
        self.y_top_px + self.height_px.max(0.0)
    }

    /// Absolute baseline Y coordinate of this line.
    #[inline]
    pub fn baseline_y_px(self) -> f64 {
        self.y_top_px + self.baseline_offset_px.clamp(0.0, self.height_px.max(0.0))
    }

    /// Top of the typographic ascender/cap box for this line.
    #[inline]
    pub fn ascender_top_y_px(self) -> f64 {
        (self.baseline_y_px() - self.ascender_px.max(0.0)).max(self.y_top_px)
    }

    /// Build a sequence of uniform body line bands.
    pub fn uniform_series(
        column_x_px: f64,
        column_width_px: f64,
        start_y_px: f64,
        line_height_px: f64,
        baseline_ratio: f64,
        count: usize,
    ) -> Vec<Self> {
        let lh = line_height_px.max(1.0);
        let br = baseline_ratio.clamp(0.45, 0.95);
        let baseline_offset = lh * br;
        let ascender = lh * (br * 0.78);
        let descender = (lh - baseline_offset).max(0.0);
        (0..count)
            .map(|idx| Self {
                line_index: idx,
                y_top_px: start_y_px + (idx as f64) * lh,
                height_px: lh,
                baseline_offset_px: baseline_offset,
                ascender_px: ascender,
                descender_px: descender,
                base_left_x_px: column_x_px,
                base_width_px: column_width_px.max(1.0),
            })
            .collect()
    }
}

/// Non-fatal diagnostic emitted during drop-cap contour solving.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DropCapWarning {
    /// Drop-cap width was clamped to preserve `min_remaining_line_width_px`.
    GlyphClippedByMinWidth,
    /// Host paragraph has fewer lines than the drop-cap span (causes vertical spillover).
    ParagraphShorterThanSpan,
    /// Custom polygon was degenerate (< 3 finite vertices or zero area); fell back to rectangle.
    DegeneratePolygonFallback,
    /// Negative gap parameter was clamped to zero.
    NegativeGapClamped,
}

/// Per-line horizontal exclusion computed against a drop-cap contour.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DropCapLineExclusion {
    pub line_index: usize,
    pub y_top_px: f64,
    pub y_bottom_px: f64,
    /// Left X of excluded interval on this line.
    pub excluded_left_x_px: f64,
    /// Right X of the raw glyph/border contour on this line (before adding `right_gap_px`).
    pub contour_right_edge_px: f64,
    /// Right X of the excluded interval including `right_gap_px` clearance.
    pub clearance_x_px: f64,
    /// Final usable start X for wrapped body text on this line.
    pub available_start_x_px: f64,
    /// Final usable width for wrapped body text on this line.
    pub available_width_px: f64,
    /// `true` if this line is narrowed relative to `base_width_px`.
    pub is_narrowed: bool,
    /// Difference `available_width[i] - available_width[i - 1]` (`0.0` for line 0).
    pub step_delta_from_prev_px: f64,
}

/// Resolved drop-cap glyph placement geometry in page coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropCapGlyphPlacement {
    pub glyph_text: String,
    /// Computed optical font size in pixels.
    pub font_size_px: f64,
    /// Exact glyph baseline Y coordinate in page space.
    pub baseline_y_px: f64,
    /// Exact cap-height top Y coordinate in page space.
    pub cap_top_y_px: f64,
    /// Tight inked glyph bounding rectangle (cap-height top to baseline/descender bottom).
    pub glyph_rect: RectPx,
    /// Outer exclusion bounding rectangle including optional border padding/stroke.
    pub outer_box_rect: RectPx,
    /// Decorative border rectangle when [`DropCapBorderSpec`] is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_rect: Option<RectPx>,
    /// Final world-space exclusion polygon after silhouette transform & inset.
    pub world_contour: ContourPolygon,
    /// Configured number of lines spanned.
    pub effective_span_lines: usize,
    /// `true` when the paragraph had fewer lines than the drop-cap height.
    pub overflows_paragraph_lines: bool,
    /// Minimum vertical height required by the drop-cap plus `bottom_gap_px`.
    pub min_paragraph_height_px: f64,
}

/// Complete drop-cap wrap and contour exclusion solution for a paragraph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropCapWrapSolution {
    pub placement: DropCapGlyphPlacement,
    pub line_exclusions: Vec<DropCapLineExclusion>,
    /// Number of body lines actively narrowed by the drop-cap.
    pub affected_line_count: usize,
    /// Maximum horizontal width excluded on any narrowed line (px).
    pub max_exclusion_width_px: f64,
    /// Minimum remaining usable line width across all evaluated lines (px).
    pub min_available_width_px: f64,
    /// `true` when wrapped lines exhibit non-uniform stepped exclusion widths.
    pub has_stepped_contour: bool,
    /// Total excluded area summed across affected lines (`px²`).
    pub total_excluded_area_px2: f64,
    /// Vertical height extending below the last line of a short paragraph (`0.0` if none).
    pub spillover_height_px: f64,
    pub warnings: Vec<DropCapWarning>,
}

impl DropCapWrapSolution {
    /// Extract `(available_start_x_px, available_width_px)` pairs per line index, padding with
    /// `(default_left_x, default_width)` beyond the precomputed lines.
    pub fn line_width_profile(
        &self,
        default_left_x_px: f64,
        default_width_px: f64,
        total_lines: usize,
    ) -> Vec<(f64, f64)> {
        let mut out = Vec::with_capacity(total_lines);
        for idx in 0..total_lines {
            if let Some(ex) = self.line_exclusions.get(idx) {
                out.push((ex.available_start_x_px, ex.available_width_px));
            } else {
                out.push((default_left_x_px, default_width_px));
            }
        }
        out
    }

    /// Look up the available width for a specific 0-based line index.
    #[inline]
    pub fn available_width_for_line(&self, line_index: usize, fallback_width_px: f64) -> f64 {
        self.line_exclusions
            .get(line_index)
            .map_or(fallback_width_px, |ex| ex.available_width_px)
    }
}

/// Configuration knobs for [`DropCapWrapEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DropCapEngineConfig {
    /// Miter limit applied when offsetting custom/silhouette polygons.
    pub miter_limit: f64,
    /// Threshold (px) for considering two adjacent line exclusion widths to be "stepped".
    pub step_detection_threshold_px: f64,
    /// Default fallback line height (px) if `line_bands` is empty.
    pub fallback_line_height_px: f64,
    /// Default fallback baseline ratio if `line_bands` is empty.
    pub fallback_baseline_ratio: f64,
}

impl Default for DropCapEngineConfig {
    fn default() -> Self {
        Self {
            miter_limit: DEFAULT_MITER_LIMIT,
            step_detection_threshold_px: 0.75,
            fallback_line_height_px: 19.2,
            fallback_baseline_ratio: 0.80,
        }
    }
}

/// Stateless Hancom drop-cap (`문단 첫 글자 장식`) wrap & contour exclusion solver.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct DropCapWrapEngine {
    pub config: DropCapEngineConfig,
}

impl DropCapWrapEngine {
    /// Construct a new drop-cap wrap engine with default typographic settings.
    pub const fn new() -> Self {
        Self {
            config: DropCapEngineConfig {
                miter_limit: DEFAULT_MITER_LIMIT,
                step_detection_threshold_px: 0.75,
                fallback_line_height_px: 19.2,
                fallback_baseline_ratio: 0.80,
            },
        }
    }

    /// Construct an engine with custom configuration.
    pub const fn with_config(config: DropCapEngineConfig) -> Self {
        Self { config }
    }

    /// Solve drop-cap placement and per-line exclusion widths for explicit [`LineBandSpec`]s.
    pub fn solve_dropcap(
        &self,
        spec: &DropCapSpec,
        line_bands: &[LineBandSpec],
    ) -> DropCapWrapSolution {
        let mut warnings = Vec::new();
        let right_gap = if spec.right_gap_px < 0.0 {
            warnings.push(DropCapWarning::NegativeGapClamped);
            0.0
        } else {
            spec.right_gap_px
        };
        let bottom_gap = if spec.bottom_gap_px < 0.0 {
            warnings.push(DropCapWarning::NegativeGapClamped);
            0.0
        } else {
            spec.bottom_gap_px
        };

        let span_lines = spec.line_span.line_count();
        let synthesized: Vec<LineBandSpec>;
        let bands: &[LineBandSpec] = if line_bands.is_empty() {
            synthesized = LineBandSpec::uniform_series(
                0.0,
                400.0,
                0.0,
                self.config.fallback_line_height_px,
                self.config.fallback_baseline_ratio,
                span_lines,
            );
            &synthesized
        } else {
            line_bands
        };

        let overflows_paragraph = bands.len() < span_lines;
        if overflows_paragraph {
            warnings.push(DropCapWarning::ParagraphShorterThanSpan);
        }

        // Synthesize virtual trailing lines when paragraph is shorter than span so the drop-cap
        // still attains its true N-line optical height.
        let first_band = bands[0];
        let avg_line_h = if bands.is_empty() {
            self.config.fallback_line_height_px
        } else {
            bands.iter().map(|b| b.height_px.max(1.0)).sum::<f64>() / (bands.len() as f64)
        };
        let last_band = *bands.last().unwrap_or(&first_band);
        let nth_band = if bands.len() >= span_lines {
            bands[span_lines - 1]
        } else {
            let extra = (span_lines - bands.len()) as f64;
            LineBandSpec {
                line_index: span_lines - 1,
                y_top_px: last_band.y_bottom_px() + (extra - 1.0) * avg_line_h,
                height_px: avg_line_h,
                baseline_offset_px: last_band.baseline_offset_px,
                ascender_px: last_band.ascender_px,
                descender_px: last_band.descender_px,
                base_left_x_px: first_band.base_left_x_px,
                base_width_px: first_band.base_width_px,
            }
        };

        // 1. Compute optical cap-height target, font size, and vertical alignment.
        let metrics = spec.font_metrics;
        let cap_ratio = metrics.safe_cap_height_ratio();
        let opt_scale = spec.optical_scale.clamp(0.5, 2.0);

        let (cap_top_y, baseline_y, glyph_box_top_y, glyph_box_height, font_size_px) =
            match spec.vertical_align {
                DropCapVerticalAlign::CapHeightToFirstAscender => {
                    let target_top = first_band.ascender_top_y_px();
                    let target_baseline = nth_band.baseline_y_px();
                    let target_cap_h = (target_baseline - target_top).max(avg_line_h * 0.8);
                    let font_sz = (target_cap_h / cap_ratio) * opt_scale;
                    let actual_cap_h = font_sz * cap_ratio;
                    let desc_pad = if has_descender_glyph(&spec.glyph_text) {
                        font_sz * metrics.descender_ratio.max(0.0) * 0.6
                    } else {
                        0.0
                    };
                    (
                        target_top,
                        target_top + actual_cap_h,
                        target_top,
                        actual_cap_h + desc_pad,
                        font_sz,
                    )
                }
                DropCapVerticalAlign::TopOfLineBox => {
                    let target_top = first_band.y_top_px;
                    let target_bottom = nth_band.y_bottom_px();
                    let target_h = (target_bottom - target_top).max(avg_line_h);
                    let font_sz = (target_h / metrics.line_box_ratio()) * opt_scale;
                    let baseline = target_top + font_sz * metrics.ascender_ratio.max(0.5);
                    let cap_top = (baseline - font_sz * cap_ratio).max(target_top);
                    (cap_top, baseline, target_top, target_h, font_sz)
                }
                DropCapVerticalAlign::BaselineToNthLine => {
                    let target_baseline = nth_band.baseline_y_px();
                    let target_top = first_band.y_top_px;
                    let span_h = (target_baseline - target_top).max(avg_line_h * 0.85);
                    let font_sz = (span_h / cap_ratio) * opt_scale;
                    let cap_top = target_baseline - font_sz * cap_ratio;
                    (
                        cap_top,
                        target_baseline,
                        cap_top.min(target_top),
                        (target_baseline - cap_top.min(target_top)).max(1.0),
                        font_sz,
                    )
                }
                DropCapVerticalAlign::CenteredAcrossSpan => {
                    let span_top = first_band.y_top_px;
                    let span_bottom = nth_band.y_bottom_px();
                    let span_h = (span_bottom - span_top).max(avg_line_h);
                    let target_cap_h = span_h * 0.86;
                    let font_sz = (target_cap_h / cap_ratio) * opt_scale;
                    let actual_cap_h = font_sz * cap_ratio;
                    let cap_top = span_top + (span_h - actual_cap_h) * 0.5;
                    let baseline = cap_top + actual_cap_h;
                    (cap_top, baseline, cap_top, actual_cap_h, font_sz)
                }
            };

        // 2. Compute horizontal glyph width and border padding.
        let glyph_count = spec.glyph_text.chars().count().max(1) as f64;
        let raw_glyph_w = font_size_px * metrics.ink_width_ratio() * glyph_count;

        let (pad_l, pad_r, pad_t, pad_b, stroke) = match spec.border {
            Some(b) => (
                b.padding_left_px.max(0.0),
                b.padding_right_px.max(0.0),
                b.padding_top_px.max(0.0),
                b.padding_bottom_px.max(0.0),
                b.stroke_width_px.max(0.0),
            ),
            None => (0.0, 0.0, 0.0, 0.0, 0.0),
        };

        let mut outer_w = raw_glyph_w + pad_l + pad_r + 2.0 * stroke;
        let outer_h = glyph_box_height + pad_t + pad_b + 2.0 * stroke;

        // Clamp drop-cap horizontal width when InBody so body lines retain minimum readable width.
        let min_rem = spec
            .min_remaining_line_width_px
            .max(MIN_EFFECTIVE_LINE_WIDTH_PX);
        let max_allowed_in_body = (first_band.base_width_px - min_rem - right_gap).max(8.0);
        if matches!(spec.placement, DropCapPlacementMode::InBody) && outer_w > max_allowed_in_body {
            outer_w = max_allowed_in_body;
            warnings.push(DropCapWarning::GlyphClippedByMinWidth);
        }

        let effective_glyph_w = (outer_w - pad_l - pad_r - 2.0 * stroke).max(4.0);

        // 3. Position drop-cap horizontally according to DropCapPlacementMode.
        let outer_x = match spec.placement {
            DropCapPlacementMode::InBody => first_band.base_left_x_px,
            DropCapPlacementMode::InMargin => first_band.base_left_x_px - outer_w - right_gap,
            DropCapPlacementMode::HangingPartial { overhang_ratio } => {
                let ratio = overhang_ratio.clamp(0.0, 1.0);
                first_band.base_left_x_px - outer_w * ratio
            }
        };
        let outer_y = glyph_box_top_y - pad_t - stroke;

        let outer_box_rect = RectPx {
            x: outer_x,
            y: outer_y,
            width: outer_w,
            height: outer_h,
        };
        let glyph_rect = RectPx {
            x: outer_x + stroke + pad_l,
            y: glyph_box_top_y,
            width: effective_glyph_w,
            height: glyph_box_height,
        };
        let border_rect = spec.border.map(|_| outer_box_rect);

        // 4. Construct world-space contour polygon and apply optional polygon inset.
        let raw_world_contour = match spec.wrap_shape {
            DropCapWrapShape::Rectangular => ContourPolygon::from_rect(outer_box_rect),
            DropCapWrapShape::GlyphSilhouette => {
                let template = spec.resolved_template();
                let norm = template.normalized_polygon();
                let target = if spec.border.is_some() {
                    outer_box_rect
                } else {
                    glyph_rect
                };
                norm.transform_from_unit_box(target)
            }
            DropCapWrapShape::CustomPolygon => match &spec.custom_polygon {
                Some(poly) if poly.is_valid() => {
                    if spec.custom_polygon_is_normalized {
                        poly.transform_from_unit_box(glyph_rect)
                    } else {
                        let mut p = poly.clone();
                        p.ensure_screen_cw();
                        p
                    }
                }
                _ => {
                    warnings.push(DropCapWarning::DegeneratePolygonFallback);
                    ContourPolygon::from_rect(outer_box_rect)
                }
            },
        };

        let world_contour = if spec.polygon_inset_px.abs() > GEOM_EPS {
            raw_world_contour.offset_inset(spec.polygon_inset_px, self.config.miter_limit)
        } else {
            raw_world_contour
        };

        // 5. Evaluate per-line exclusion bands across all input line bands.
        let exclusion_bottom_limit = (outer_box_rect.y + outer_box_rect.height) + bottom_gap;
        let line_exclusions = self.compute_band_exclusions(
            bands,
            &world_contour,
            outer_box_rect,
            exclusion_bottom_limit,
            right_gap,
            min_rem,
            spec.contour_samples_per_line,
            matches!(spec.placement, DropCapPlacementMode::InMargin),
        );

        let mut affected_line_count = 0usize;
        let mut max_exclusion_width_px = 0.0f64;
        let mut min_available_width_px = f64::INFINITY;
        let mut total_excluded_area_px2 = 0.0f64;
        let mut prev_narrowed_width: Option<f64> = None;
        let mut has_stepped_contour = false;

        for (idx, ex) in line_exclusions.iter().enumerate() {
            min_available_width_px = min_available_width_px.min(ex.available_width_px);
            if ex.is_narrowed {
                affected_line_count += 1;
                let base_left = bands
                    .get(idx)
                    .map_or(first_band.base_left_x_px, |b| b.base_left_x_px);
                let excl_w = (ex.available_start_x_px - base_left).max(0.0);
                max_exclusion_width_px = max_exclusion_width_px.max(excl_w);
                total_excluded_area_px2 += excl_w * (ex.y_bottom_px - ex.y_top_px).max(0.0);
                if let Some(pw) = prev_narrowed_width
                    && (ex.available_width_px - pw).abs() >= self.config.step_detection_threshold_px
                {
                    has_stepped_contour = true;
                }
                prev_narrowed_width = Some(ex.available_width_px);
            }
        }
        if !min_available_width_px.is_finite() {
            min_available_width_px = first_band.base_width_px;
        }

        let para_bottom = last_band.y_bottom_px();
        let spillover_height_px = (exclusion_bottom_limit - para_bottom).max(0.0);
        let min_paragraph_height_px = (exclusion_bottom_limit - first_band.y_top_px).max(0.0);

        let placement = DropCapGlyphPlacement {
            glyph_text: spec.glyph_text.clone(),
            font_size_px,
            baseline_y_px: baseline_y,
            cap_top_y_px: cap_top_y,
            glyph_rect,
            outer_box_rect,
            border_rect,
            world_contour,
            effective_span_lines: span_lines,
            overflows_paragraph_lines: overflows_paragraph,
            min_paragraph_height_px,
        };

        DropCapWrapSolution {
            placement,
            line_exclusions,
            affected_line_count,
            max_exclusion_width_px,
            min_available_width_px,
            has_stepped_contour,
            total_excluded_area_px2,
            spillover_height_px,
            warnings,
        }
    }

    /// Convenience solver for uniform body lines starting at `y = 0.0`.
    pub fn solve_uniform_lines(
        &self,
        spec: &DropCapSpec,
        column_x_px: f64,
        column_width_px: f64,
        line_height_px: f64,
        baseline_ratio: f64,
        total_lines: usize,
    ) -> DropCapWrapSolution {
        let bands = LineBandSpec::uniform_series(
            column_x_px,
            column_width_px,
            0.0,
            line_height_px,
            baseline_ratio,
            total_lines,
        );
        self.solve_dropcap(spec, &bands)
    }

    /// Compute spillover exclusions carried over onto a subsequent paragraph when the host
    /// paragraph was shorter than the drop-cap's vertical height.
    pub fn compute_spillover_exclusions(
        &self,
        solution: &DropCapWrapSolution,
        next_para_bands: &[LineBandSpec],
        right_gap_px: f64,
        bottom_gap_px: f64,
        min_remaining_line_width_px: f64,
        samples_per_line: usize,
    ) -> Vec<DropCapLineExclusion> {
        if solution.spillover_height_px <= GEOM_EPS || next_para_bands.is_empty() {
            return Vec::new();
        }
        let outer = solution.placement.outer_box_rect;
        let exclusion_bottom_limit = outer.y + outer.height + bottom_gap_px.max(0.0);
        let in_margin = outer.x + outer.width + right_gap_px.max(0.0)
            <= next_para_bands[0].base_left_x_px + GEOM_EPS;

        self.compute_band_exclusions(
            next_para_bands,
            &solution.placement.world_contour,
            outer,
            exclusion_bottom_limit,
            right_gap_px.max(0.0),
            min_remaining_line_width_px.max(MIN_EFFECTIVE_LINE_WIDTH_PX),
            samples_per_line,
            in_margin,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_band_exclusions(
        &self,
        bands: &[LineBandSpec],
        world_contour: &ContourPolygon,
        outer_box_rect: RectPx,
        exclusion_bottom_limit: f64,
        right_gap_px: f64,
        min_remaining_width_px: f64,
        samples_per_line: usize,
        in_margin: bool,
    ) -> Vec<DropCapLineExclusion> {
        let mut results = Vec::with_capacity(bands.len());
        let mut prev_avail_w: Option<f64> = None;

        for band in bands {
            let y0 = band.y_top_px;
            let y1 = band.y_bottom_px();
            let base_left = band.base_left_x_px;
            let base_width = band.base_width_px.max(1.0);
            let base_right = base_left + base_width;

            // Check vertical overlap against drop-cap + bottom gap.
            let overlaps_vertically =
                y1 > outer_box_rect.y + GEOM_EPS && y0 < exclusion_bottom_limit - GEOM_EPS;

            let (excl_left, contour_right, clearance_x, avail_start, avail_w, is_narrowed) =
                if in_margin || !overlaps_vertically {
                    (
                        base_left, base_left, base_left, base_left, base_width, false,
                    )
                } else {
                    // Intersect the contour within [y0, y1] (extending down into bottom_gap band
                    // if line intersects the bottom clearance strip).
                    let query_y1 = y1.min(outer_box_rect.y + outer_box_rect.height);
                    let query_y0 = y0.min(query_y1);
                    let span = world_contour
                        .horizontal_extent_in_band(query_y0, query_y1, samples_per_line)
                        .or_else(|| {
                            // Line overlaps only the bottom_gap strip: use bottom edge extent.
                            if y0 < exclusion_bottom_limit - GEOM_EPS {
                                world_contour.horizontal_extent_at_y(
                                    outer_box_rect.y + outer_box_rect.height,
                                )
                            } else {
                                None
                            }
                        });

                    if let Some((sx0, sx1)) = span {
                        let raw_clearance = sx1 + right_gap_px;
                        if raw_clearance <= base_left + GEOM_EPS {
                            (sx0, sx1, raw_clearance, base_left, base_width, false)
                        } else {
                            let max_start = (base_right - min_remaining_width_px).max(base_left);
                            let start_x = raw_clearance.clamp(base_left, max_start);
                            let width = (base_right - start_x).max(0.0);
                            (
                                sx0,
                                sx1,
                                raw_clearance,
                                start_x,
                                width,
                                start_x > base_left + GEOM_EPS,
                            )
                        }
                    } else {
                        (
                            base_left, base_left, base_left, base_left, base_width, false,
                        )
                    }
                };

            let step_delta = prev_avail_w.map_or(0.0, |pw| avail_w - pw);
            prev_avail_w = Some(avail_w);

            results.push(DropCapLineExclusion {
                line_index: band.line_index,
                y_top_px: y0,
                y_bottom_px: y1,
                excluded_left_x_px: excl_left,
                contour_right_edge_px: contour_right,
                clearance_x_px: clearance_x,
                available_start_x_px: avail_start,
                available_width_px: avail_w,
                is_narrowed,
                step_delta_from_prev_px: step_delta,
            });
        }

        results
    }
}

/// Detect whether a Unicode scalar belongs to Hangul or CJK fullwidth ideographic blocks.
#[inline]
pub fn is_hangul_or_cjk(ch: char) -> bool {
    let cp = ch as u32;
    (0xAC00..=0xD7A3).contains(&cp) // Hangul Syllables
        || (0x1100..=0x11FF).contains(&cp) // Hangul Jamo
        || (0x3130..=0x318F).contains(&cp) // Hangul Compatibility Jamo
        || (0x4E00..=0x9FFF).contains(&cp) // CJK Unified Ideographs
        || (0x3400..=0x4DBF).contains(&cp) // CJK Extension A
        || (0x3040..=0x30FF).contains(&cp) // Hiragana / Katakana
}

/// Infer default font metrics from the first character of a drop-cap glyph string.
fn infer_metrics_for_text(text: &str) -> DropCapFontMetrics {
    if text.chars().next().is_some_and(is_hangul_or_cjk) {
        DropCapFontMetrics::hangul_batang()
    } else {
        DropCapFontMetrics::latin_serif()
    }
}

/// Heuristic check for characters whose inked outline dips meaningfully below the baseline.
fn has_descender_glyph(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, 'Q' | 'J' | 'g' | 'j' | 'p' | 'q' | 'y'))
}

/// Build an arbitrary stepped exclusion profile from explicit `(line_index, inset_px)` overrides,
/// useful for testing or round-tripping custom polygon contours from HWPX shape frames.
pub fn polygon_from_right_step_profile(bounds: RectPx, right_fractions: &[f64]) -> ContourPolygon {
    if right_fractions.is_empty() {
        return ContourPolygon::from_rect(bounds);
    }
    let n = right_fractions.len();
    let step_h = bounds.height.max(1.0) / (n as f64);
    let mut verts = Vec::with_capacity(n * 2 + 2);
    verts.push(Point2D::new(bounds.x, bounds.y));
    for (i, &frac) in right_fractions.iter().enumerate() {
        let clamped = frac.clamp(0.05, 1.0);
        let rx = bounds.x + bounds.width.max(1.0) * clamped;
        let y0 = bounds.y + (i as f64) * step_h;
        let y1 = bounds.y + ((i + 1) as f64) * step_h;
        verts.push(Point2D::new(rx, y0));
        verts.push(Point2D::new(rx, y1));
    }
    verts.push(Point2D::new(bounds.x, bounds.y + bounds.height.max(1.0)));
    let mut poly = ContourPolygon::new(verts);
    poly.ensure_screen_cw();
    poly
}
