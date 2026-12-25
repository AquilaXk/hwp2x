//! Bit-packed quantized horizontal strip mask cache (`[u64; 16]` = 1,024 buckets),
//! concave polygon winding & hole scanline intersection, adaptive cubic Bezier contour
//! flattening, and outward offset-polygon Minkowski inflation (Wave 15).

use crate::model::shapes::TextFlowSide;
use crate::renderer::float_placement::anchor::{ContourPolygon, FloatMargins, GEOM_EPS};
use crate::renderer::float_placement::contour::polygon_signed_area;
use crate::renderer::float_placement::exclusion::apply_text_flow_side;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Number of `u64` words per quantized horizontal strip row.
pub const STRIP_WORDS: usize = 16;

/// Total horizontal bit buckets per strip row (`16 * 64 = 1,024` buckets).
pub const STRIP_BUCKETS: usize = STRIP_WORDS * 64;

/// Default Bezier flattening tolerance in pixels.
pub const DEFAULT_BEZIER_FLATNESS_PX: f64 = 0.5;

/// Default maximum Bezier recursive subdivision depth.
pub const DEFAULT_BEZIER_MAX_DEPTH: usize = 16;

/// Default miter-length multiplier limit before falling back to a bevel join.
pub const DEFAULT_MITER_LIMIT: f64 = 4.0;

/// Polygon interior fill / scanline winding rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum WindingRule {
    /// Parity rule: an odd number of edge crossings is inside (handles arbitrary holes regardless of winding).
    #[default]
    EvenOdd,
    /// Non-zero winding rule: signed crossing sum `!= 0` is inside (CW outer + CCW holes cancel cleanly).
    NonZero,
}

/// Corner join geometry for outward offset-polygon Minkowski inflation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum JoinStyle {
    /// Sharp miter intersection clamped to `limit * offset` (falls back to bevel beyond limit).
    Miter { limit: f64 },
    /// Straight chord chamfer connecting consecutive offset edge endpoints.
    Bevel,
    /// Smooth elliptical/circular arc with `arc_segments` subdivisions per right-angle turn.
    Round { arc_segments: usize },
}

impl Default for JoinStyle {
    fn default() -> Self {
        Self::Miter {
            limit: DEFAULT_MITER_LIMIT,
        }
    }
}

/// 1,024-bucket bit-packed horizontal occupancy mask (`[u64; 16]`) for O(1) scanline queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct StripRowMask {
    pub words: [u64; STRIP_WORDS],
}

impl StripRowMask {
    pub const EMPTY: Self = Self {
        words: [0u64; STRIP_WORDS],
    };

    pub const FULL: Self = Self {
        words: [u64::MAX; STRIP_WORDS],
    };

    #[inline]
    pub const fn new(words: [u64; STRIP_WORDS]) -> Self {
        Self { words }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.words.iter().all(|&w| w == u64::MAX)
    }

    /// Count total set (occupied) buckets in `[0..1024]`.
    #[inline]
    pub fn count_occupied(&self) -> u32 {
        self.words.iter().map(|w| w.count_ones()).sum()
    }

    /// Test whether bucket `idx` (`0..1024`) is occupied.
    #[inline]
    pub const fn get(&self, idx: usize) -> bool {
        if idx >= STRIP_BUCKETS {
            return false;
        }
        (self.words[idx >> 6] & (1u64 << (idx & 63))) != 0
    }

    /// Set bucket `idx` (`0..1024`) as occupied.
    #[inline]
    pub fn set(&mut self, idx: usize) {
        if idx < STRIP_BUCKETS {
            self.words[idx >> 6] |= 1u64 << (idx & 63);
        }
    }

    /// Set all buckets in half-open range `[start, end)` in O(1) word operations.
    pub fn set_range(&mut self, start: usize, end: usize) {
        let s = start.min(STRIP_BUCKETS);
        let e = end.min(STRIP_BUCKETS);
        if s >= e {
            return;
        }
        let w0 = s >> 6;
        let b0 = s & 63;
        let last = e - 1;
        let w1 = last >> 6;
        let b1 = last & 63;

        if w0 == w1 {
            let width = b1 - b0 + 1;
            let mask = if width >= 64 {
                u64::MAX
            } else {
                ((1u64 << width) - 1) << b0
            };
            self.words[w0] |= mask;
        } else {
            self.words[w0] |= u64::MAX << b0;
            for w in &mut self.words[(w0 + 1)..w1] {
                *w = u64::MAX;
            }
            let hi_mask = if b1 == 63 {
                u64::MAX
            } else {
                (1u64 << (b1 + 1)) - 1
            };
            self.words[w1] |= hi_mask;
        }
    }

    /// Construct a mask with `[start, end)` set.
    pub fn from_range(start: usize, end: usize) -> Self {
        let mut m = Self::EMPTY;
        m.set_range(start, end);
        m
    }

    /// Bitwise OR in place.
    #[inline]
    pub fn union_with(&mut self, other: &Self) {
        for (dst, &src) in self.words.iter_mut().zip(&other.words) {
            *dst |= src;
        }
    }

    /// Bitwise AND in place.
    #[inline]
    pub fn intersect_with(&mut self, other: &Self) {
        for (dst, &src) in self.words.iter_mut().zip(&other.words) {
            *dst &= src;
        }
    }

    /// Return `true` iff any occupied bit overlaps between `self` and `other` (O(1)).
    #[inline]
    pub fn intersects(&self, other: &Self) -> bool {
        self.words
            .iter()
            .zip(&other.words)
            .any(|(&a, &b)| (a & b) != 0)
    }

    /// Bitwise complement across all 1,024 buckets.
    #[inline]
    pub fn inverted(&self) -> Self {
        let mut out = [0u64; STRIP_WORDS];
        for (dst, &src) in out.iter_mut().zip(&self.words) {
            *dst = !src;
        }
        Self { words: out }
    }

    /// Extract sorted disjoint half-open bucket runs `[start, end)` of set (`1`) bits.
    pub fn occupied_runs(&self) -> Vec<(usize, usize)> {
        let mut runs = Vec::new();
        let mut in_run = false;
        let mut run_start = 0usize;

        for (w_idx, &word) in self.words.iter().enumerate() {
            let base = w_idx << 6;
            if word == 0 {
                if in_run {
                    runs.push((run_start, base));
                    in_run = false;
                }
                continue;
            }
            if word == u64::MAX {
                if !in_run {
                    run_start = base;
                    in_run = true;
                }
                continue;
            }

            let mut cur = 0u32;
            while cur < 64 {
                let shifted = word >> cur;
                if in_run {
                    if shifted == 0 {
                        runs.push((run_start, base + cur as usize));
                        in_run = false;
                        break;
                    }
                    let ones = shifted.trailing_ones();
                    cur += ones;
                    if cur < 64 {
                        runs.push((run_start, base + cur as usize));
                        in_run = false;
                    }
                } else {
                    if shifted == 0 {
                        break;
                    }
                    let zeros = shifted.trailing_zeros();
                    cur += zeros;
                    if cur < 64 {
                        run_start = base + cur as usize;
                        in_run = true;
                    }
                }
            }
        }

        if in_run {
            runs.push((run_start, STRIP_BUCKETS));
        }
        runs
    }

    /// Extract sorted disjoint half-open bucket runs `[start, end)` of clear (`0`) bits
    /// clipped to `[clip_start, clip_end)`.
    pub fn free_runs(&self, clip_start: usize, clip_end: usize) -> Vec<(usize, usize)> {
        let s = clip_start.min(STRIP_BUCKETS);
        let e = clip_end.min(STRIP_BUCKETS);
        if s >= e {
            return Vec::new();
        }
        let mut free_mask = self.inverted();
        let clip_mask = Self::from_range(s, e);
        free_mask.intersect_with(&clip_mask);
        free_mask.occupied_runs()
    }
}

/// Spatial domain & vertical strip resolution for a [`StripMaskCache`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StripMaskDomain {
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
    pub strip_height: f64,
}

impl StripMaskDomain {
    pub const fn new(x_min: f64, x_max: f64, y_min: f64, y_max: f64, strip_height: f64) -> Self {
        Self {
            x_min,
            x_max,
            y_min,
            y_max,
            strip_height,
        }
    }
}

/// Pre-rasterized vertical strip cache storing a `[u64; 16]` (1,024-bucket) horizontal occupancy
/// bitmask per vertical strip for O(1) scanline text-wrap queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StripMaskCache {
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
    pub strip_height: f64,
    rows: Vec<StripRowMask>,
}

impl StripMaskCache {
    /// Create an empty cache spanning `domain`.
    pub fn empty(domain: StripMaskDomain) -> Self {
        let sh = domain.strip_height.max(0.25);
        let span_y = (domain.y_max - domain.y_min).max(0.0);
        let num_rows = if span_y <= GEOM_EPS {
            0
        } else {
            (span_y / sh).ceil().clamp(1.0, 65_536.0) as usize
        };
        Self {
            x_min: domain.x_min,
            x_max: domain.x_max.max(domain.x_min + GEOM_EPS),
            y_min: domain.y_min,
            y_max: domain.y_min + (num_rows as f64) * sh,
            strip_height: sh,
            rows: vec![StripRowMask::EMPTY; num_rows],
        }
    }

    /// Build a [`StripMaskCache`] from a single [`ContourPolygon`] with conservative coverage.
    pub fn from_contour(
        contour: &ContourPolygon,
        domain: StripMaskDomain,
        margin: FloatMargins,
        rule: WindingRule,
        through_holes: bool,
    ) -> Self {
        let mut cache = Self::empty(domain);
        cache.rasterize_contour(contour, margin, rule, through_holes);
        cache
    }

    /// Build a [`StripMaskCache`] rasterizing multiple contours into one unified bitmask table.
    pub fn from_contours(
        contours: &[ContourPolygon],
        domain: StripMaskDomain,
        margin: FloatMargins,
        rule: WindingRule,
        through_holes: bool,
    ) -> Self {
        let mut cache = Self::empty(domain);
        for c in contours {
            cache.rasterize_contour(c, margin, rule, through_holes);
        }
        cache
    }

    #[inline]
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    #[inline]
    pub fn bucket_width(&self) -> f64 {
        (self.x_max - self.x_min) / (STRIP_BUCKETS as f64)
    }

    /// Direct O(1) access to strip row `row_idx`.
    #[inline]
    pub fn row(&self, row_idx: usize) -> Option<&StripRowMask> {
        self.rows.get(row_idx)
    }

    /// Map an X coordinate to a conservative lower bucket index `0..=1024`.
    #[inline]
    pub fn x_to_bucket_floor(&self, x: f64) -> usize {
        let span = self.x_max - self.x_min;
        if span <= GEOM_EPS || !x.is_finite() {
            return 0;
        }
        let norm = ((x - self.x_min) / span) * (STRIP_BUCKETS as f64);
        norm.floor().clamp(0.0, STRIP_BUCKETS as f64) as usize
    }

    /// Map an X coordinate to a conservative upper bucket index `0..=1024`.
    #[inline]
    pub fn x_to_bucket_ceil(&self, x: f64) -> usize {
        let span = self.x_max - self.x_min;
        if span <= GEOM_EPS || !x.is_finite() {
            return 0;
        }
        let norm = ((x - self.x_min) / span) * (STRIP_BUCKETS as f64);
        norm.ceil().clamp(0.0, STRIP_BUCKETS as f64) as usize
    }

    /// Map bucket index `0..=1024` back to X coordinate.
    #[inline]
    pub fn bucket_to_x(&self, bucket: usize) -> f64 {
        let b = bucket.min(STRIP_BUCKETS) as f64;
        self.x_min + b * self.bucket_width()
    }

    /// Rasterize `contour` conservatively into all vertical strips it intersects.
    pub fn rasterize_contour(
        &mut self,
        contour: &ContourPolygon,
        margin: FloatMargins,
        rule: WindingRule,
        through_holes: bool,
    ) {
        if !contour.is_valid() || self.rows.is_empty() {
            return;
        }
        let mut poly_y_min = f64::INFINITY;
        let mut poly_y_max = f64::NEG_INFINITY;
        for &(_, y) in &contour.outer {
            poly_y_min = poly_y_min.min(y);
            poly_y_max = poly_y_max.max(y);
        }
        if !poly_y_min.is_finite() || !poly_y_max.is_finite() {
            return;
        }
        let eff_y0 = poly_y_min - margin.top.max(0.0);
        let eff_y1 = poly_y_max + margin.bottom.max(0.0);
        let Some((r0, r1)) = self.row_range(eff_y0, eff_y1) else {
            return;
        };

        for r in r0..r1 {
            let sy0 = self.y_min + (r as f64) * self.strip_height;
            let sy1 = sy0 + self.strip_height;
            let spans = exact_band_occupied_spans(contour, sy0, sy1, margin, rule, through_holes);
            for (sl, sr) in spans {
                if sr <= self.x_min + GEOM_EPS || sl >= self.x_max - GEOM_EPS {
                    continue;
                }
                let b0 = self.x_to_bucket_floor(sl);
                let b1 = self.x_to_bucket_ceil(sr);
                self.rows[r].set_range(b0, b1);
            }
        }
    }

    /// Merge another identically parameterized [`StripMaskCache`] via bitwise OR.
    pub fn union_with(&mut self, other: &Self) -> bool {
        if self.rows.len() != other.rows.len()
            || (self.x_min - other.x_min).abs() > GEOM_EPS
            || (self.x_max - other.x_max).abs() > GEOM_EPS
            || (self.y_min - other.y_min).abs() > GEOM_EPS
            || (self.strip_height - other.strip_height).abs() > GEOM_EPS
        {
            return false;
        }
        for (dst, src) in self.rows.iter_mut().zip(&other.rows) {
            dst.union_with(src);
        }
        true
    }

    /// Compute the half-open strip row index range `[r0, r1)` overlapping `[y0, y1]`.
    #[inline]
    pub fn row_range(&self, y0: f64, y1: f64) -> Option<(usize, usize)> {
        if self.rows.is_empty() || !y0.is_finite() || !y1.is_finite() {
            return None;
        }
        let lo = y0.min(y1);
        let hi = y0.max(y1);
        if hi <= self.y_min + GEOM_EPS || lo >= self.y_max - GEOM_EPS {
            return None;
        }
        let r0 = ((lo - self.y_min) / self.strip_height)
            .floor()
            .clamp(0.0, (self.rows.len() - 1) as f64) as usize;
        let r1 = if hi <= lo + GEOM_EPS {
            (r0 + 1).min(self.rows.len())
        } else {
            (((hi - GEOM_EPS) - self.y_min) / self.strip_height)
                .floor()
                .clamp(0.0, (self.rows.len() - 1) as f64) as usize
                + 1
        };
        if r0 < r1 { Some((r0, r1)) } else { None }
    }

    /// O(1) scanline occupancy mask query for vertical band `[y0, y1]`.
    #[inline]
    pub fn query_occupied_mask(&self, y0: f64, y1: f64) -> StripRowMask {
        let Some((r0, r1)) = self.row_range(y0, y1) else {
            return StripRowMask::EMPTY;
        };
        let mut acc = self.rows[r0];
        for row in &self.rows[(r0 + 1)..r1] {
            acc.union_with(row);
        }
        acc
    }

    /// O(1) bitwise emptiness test: returns `true` iff `[x0, x1]` is completely clear on `[y0, y1]`.
    #[inline]
    pub fn is_span_clear(&self, y0: f64, y1: f64, x0: f64, x1: f64) -> bool {
        if x1 <= x0 + GEOM_EPS {
            return true;
        }
        let occ = self.query_occupied_mask(y0, y1);
        if occ.is_empty() {
            return true;
        }
        let b0 = self.x_to_bucket_floor(x0);
        let b1 = self.x_to_bucket_ceil(x1);
        let probe = StripRowMask::from_range(b0, b1);
        !occ.intersects(&probe)
    }

    /// Return quantized occupied X-spans `(left, right)` overlapping `[y0, y1]`.
    pub fn query_occupied_spans(&self, y0: f64, y1: f64) -> Vec<(f64, f64)> {
        let mask = self.query_occupied_mask(y0, y1);
        mask.occupied_runs()
            .into_iter()
            .map(|(b0, b1)| (self.bucket_to_x(b0), self.bucket_to_x(b1)))
            .collect()
    }

    /// Query surviving available text lanes inside `[band_left, band_right]` for `[y0, y1]`,
    /// applying [`TextFlowSide`] policy directly against the quantized `[u64; 16]` strip mask.
    pub fn query_available_lanes(
        &self,
        y0: f64,
        y1: f64,
        band_left: f64,
        band_right: f64,
        text_flow: TextFlowSide,
    ) -> Vec<(f64, f64)> {
        if band_right <= band_left + GEOM_EPS {
            return Vec::new();
        }
        let mut mask = self.query_occupied_mask(y0, y1);
        if mask.is_empty() {
            return vec![(band_left, band_right)];
        }

        let clip_b0 = self.x_to_bucket_floor(band_left);
        let clip_b1 = self.x_to_bucket_ceil(band_right);
        let runs = mask.occupied_runs();
        if !runs.is_empty() && text_flow != TextFlowSide::BothSides {
            let env_l = self.bucket_to_x(runs.first().unwrap().0);
            let env_r = self.bucket_to_x(runs.last().unwrap().1);
            let (cut_l, cut_r) =
                apply_text_flow_side(env_l, env_r, band_left, band_right, text_flow);
            if cut_l < env_l {
                mask.set_range(self.x_to_bucket_floor(cut_l), self.x_to_bucket_ceil(env_l));
            }
            if cut_r > env_r {
                mask.set_range(self.x_to_bucket_floor(env_r), self.x_to_bucket_ceil(cut_r));
            }
        }

        mask.free_runs(clip_b0, clip_b1)
            .into_iter()
            .filter_map(|(b0, b1)| {
                let l = self.bucket_to_x(b0).max(band_left);
                let r = self.bucket_to_x(b1).min(band_right);
                if r > l + GEOM_EPS { Some((l, r)) } else { None }
            })
            .collect()
    }
}

/// Directed scanline crossing of a polygon edge at `y = scan_y`.
#[derive(Debug, Clone, Copy)]
struct ScanlineCrossing {
    x: f64,
    /// `+1` for downward-in-Y edge (`y0 <= scan_y < y1`), `-1` for upward-in-Y edge (`y1 <= scan_y < y0`).
    dir: i32,
}

fn collect_ring_crossings(ring: &[(f64, f64)], scan_y: f64, out: &mut Vec<ScanlineCrossing>) {
    let n = ring.len();
    if n < 3 {
        return;
    }
    for i in 0..n {
        let (x0, y0) = ring[i];
        let (x1, y1) = ring[(i + 1) % n];
        if y0 <= scan_y && scan_y < y1 {
            let t = (scan_y - y0) / (y1 - y0);
            out.push(ScanlineCrossing {
                x: x0 + t * (x1 - x0),
                dir: 1,
            });
        } else if y1 <= scan_y && scan_y < y0 {
            let t = (scan_y - y0) / (y1 - y0);
            out.push(ScanlineCrossing {
                x: x0 + t * (x1 - x0),
                dir: -1,
            });
        }
    }
}

/// Compute exact occupied horizontal intervals along scanline `y = scan_y` for a concave polygon
/// with optional interior holes using either [`WindingRule::EvenOdd`] or [`WindingRule::NonZero`].
pub fn scanline_intersections_winding(
    outer: &[(f64, f64)],
    holes: &[Vec<(f64, f64)>],
    scan_y: f64,
    rule: WindingRule,
) -> Vec<(f64, f64)> {
    let mut crossings = Vec::new();
    collect_ring_crossings(outer, scan_y, &mut crossings);
    for hole in holes {
        collect_ring_crossings(hole, scan_y, &mut crossings);
    }
    if crossings.len() < 2 {
        return Vec::new();
    }
    crossings.sort_by(|a, b| a.x.total_cmp(&b.x));

    let mut spans = Vec::new();
    match rule {
        WindingRule::EvenOdd => {
            for pair in crossings.as_chunks::<2>().0 {
                if pair[1].x > pair[0].x + GEOM_EPS {
                    spans.push((pair[0].x, pair[1].x));
                }
            }
        }
        WindingRule::NonZero => {
            let mut winding = 0i32;
            let mut span_start: Option<f64> = None;
            for c in crossings {
                let prev = winding;
                winding += c.dir;
                if prev == 0 && winding != 0 {
                    span_start = Some(c.x);
                } else if prev != 0
                    && winding == 0
                    && let Some(start_x) = span_start.take()
                    && c.x > start_x + GEOM_EPS
                {
                    spans.push((start_x, c.x));
                }
            }
        }
    }
    coalesce_spans(&mut spans);
    spans
}

/// Exact point-in-polygon containment test supporting concave contours and interior holes
/// under [`WindingRule::EvenOdd`] or [`WindingRule::NonZero`].
pub fn point_in_polygon_winding(
    pt: (f64, f64),
    contour: &ContourPolygon,
    rule: WindingRule,
) -> bool {
    if !contour.is_valid() || !pt.0.is_finite() || !pt.1.is_finite() {
        return false;
    }
    let (px, py) = pt;
    let spans = scanline_intersections_winding(&contour.outer, &contour.holes, py, rule);
    spans
        .iter()
        .any(|&(l, r)| px >= l - GEOM_EPS && px <= r + GEOM_EPS)
}

/// Compute exact conservative occupied horizontal spans for `contour` across vertical band
/// `[band_y0, band_y1]` (expanded vertically by `margin.top/bottom`, horizontally by `margin.left/right`).
///
/// - When `through_holes == false` (`Tight`), returns at most one outer envelope span `[min_l, max_r]`.
/// - When `through_holes == true` (`Through`), preserves concave bays and interior holes.
pub fn exact_band_occupied_spans(
    contour: &ContourPolygon,
    band_y0: f64,
    band_y1: f64,
    margin: FloatMargins,
    rule: WindingRule,
    through_holes: bool,
) -> Vec<(f64, f64)> {
    if !contour.is_valid() {
        return Vec::new();
    }
    let q_y0 = band_y0 - margin.bottom.max(0.0);
    let q_y1 = band_y1 + margin.top.max(0.0);
    let m_l = margin.left.max(0.0);
    let m_r = margin.right.max(0.0);
    let holes_slice: &[Vec<(f64, f64)>] = if through_holes { &contour.holes } else { &[] };

    let mut spans = Vec::new();
    if q_y1 <= q_y0 + GEOM_EPS {
        for (l, r) in scanline_intersections_winding(&contour.outer, holes_slice, q_y0, rule) {
            spans.push((l - m_l, r + m_r));
        }
    } else {
        let mut crit_ys = vec![q_y0, q_y1];
        for &(_, vy) in &contour.outer {
            if vy > q_y0 + GEOM_EPS && vy < q_y1 - GEOM_EPS {
                crit_ys.push(vy);
            }
        }
        for hole in holes_slice {
            for &(_, vy) in hole {
                if vy > q_y0 + GEOM_EPS && vy < q_y1 - GEOM_EPS {
                    crit_ys.push(vy);
                }
            }
        }
        crit_ys.sort_by(f64::total_cmp);
        crit_ys.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);

        for win in crit_ys.windows(2) {
            let a = win[0];
            let b = win[1];
            let span = b - a;
            if span <= 1e-7 {
                continue;
            }
            let eps = (span * 0.01).min(1e-3);
            for sy in [a + eps, 0.5 * (a + b), b - eps] {
                for (l, r) in scanline_intersections_winding(&contour.outer, holes_slice, sy, rule)
                {
                    spans.push((l - m_l, r + m_r));
                }
            }
        }
    }

    coalesce_spans(&mut spans);
    if !through_holes && spans.len() > 1 {
        let min_l = spans.first().unwrap().0;
        let max_r = spans.last().unwrap().1;
        return vec![(min_l, max_r)];
    }
    spans
}

fn coalesce_spans(spans: &mut Vec<(f64, f64)>) {
    if spans.len() <= 1 {
        return;
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(spans.len());
    for (l, r) in spans.drain(..) {
        if r <= l + GEOM_EPS {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && l <= last.1 + GEOM_EPS
        {
            last.1 = last.1.max(r);
            continue;
        }
        merged.push((l, r));
    }
    *spans = merged;
}

/// Vector path command for Bezier contour flattening.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum BezierCommand {
    MoveTo((f64, f64)),
    LineTo((f64, f64)),
    QuadTo((f64, f64), (f64, f64)),
    CubicTo((f64, f64), (f64, f64), (f64, f64)),
    Close,
}

/// Adaptive de Casteljau cubic Bezier flattening (`p0` is assumed already emitted; appends through `p3`).
pub fn flatten_cubic_bezier_adaptive(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    flatness_eps: f64,
    max_depth: usize,
    out: &mut Vec<(f64, f64)>,
) {
    let eps = flatness_eps.max(1e-4);
    let d1 = point_to_chord_distance(p1, p0, p3);
    let d2 = point_to_chord_distance(p2, p0, p3);
    if max_depth == 0 || d1.max(d2) <= eps {
        out.push(p3);
        return;
    }

    let m01 = mid(p0, p1);
    let m12 = mid(p1, p2);
    let m23 = mid(p2, p3);
    let m012 = mid(m01, m12);
    let m123 = mid(m12, m23);
    let center = mid(m012, m123);

    flatten_cubic_bezier_adaptive(p0, m01, m012, center, eps, max_depth - 1, out);
    flatten_cubic_bezier_adaptive(center, m123, m23, p3, eps, max_depth - 1, out);
}

/// Adaptive quadratic Bezier flattening via exact degree elevation to cubic.
pub fn flatten_quad_bezier_adaptive(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    flatness_eps: f64,
    max_depth: usize,
    out: &mut Vec<(f64, f64)>,
) {
    let c1 = (
        p0.0 + (2.0 / 3.0) * (p1.0 - p0.0),
        p0.1 + (2.0 / 3.0) * (p1.1 - p0.1),
    );
    let c2 = (
        p2.0 + (2.0 / 3.0) * (p1.0 - p2.0),
        p2.1 + (2.0 / 3.0) * (p1.1 - p2.1),
    );
    flatten_cubic_bezier_adaptive(p0, c1, c2, p2, flatness_eps, max_depth, out);
}

/// Flatten a multi-subpath Bezier command stream into cleaned closed polygon rings (`len >= 3`).
pub fn flatten_bezier_path(
    commands: &[BezierCommand],
    flatness_eps: f64,
    max_depth: usize,
) -> Vec<Vec<(f64, f64)>> {
    let mut rings = Vec::new();
    let mut cur_ring: Vec<(f64, f64)> = Vec::new();
    let mut cur_pt: Option<(f64, f64)> = None;
    let mut start_pt: Option<(f64, f64)> = None;

    let flush_ring = |ring: &mut Vec<(f64, f64)>, out: &mut Vec<Vec<(f64, f64)>>| {
        clean_ring(ring);
        if ring.len() >= 3 {
            out.push(std::mem::take(ring));
        } else {
            ring.clear();
        }
    };

    for &cmd in commands {
        match cmd {
            BezierCommand::MoveTo(p) => {
                flush_ring(&mut cur_ring, &mut rings);
                cur_ring.push(p);
                cur_pt = Some(p);
                start_pt = Some(p);
            }
            BezierCommand::LineTo(p) => {
                if cur_pt.is_none() {
                    cur_ring.push(p);
                    start_pt = Some(p);
                } else {
                    cur_ring.push(p);
                }
                cur_pt = Some(p);
            }
            BezierCommand::QuadTo(c, p) => {
                if let Some(p0) = cur_pt {
                    flatten_quad_bezier_adaptive(p0, c, p, flatness_eps, max_depth, &mut cur_ring);
                } else {
                    cur_ring.push(p);
                    start_pt = Some(p);
                }
                cur_pt = Some(p);
            }
            BezierCommand::CubicTo(c1, c2, p) => {
                if let Some(p0) = cur_pt {
                    flatten_cubic_bezier_adaptive(
                        p0,
                        c1,
                        c2,
                        p,
                        flatness_eps,
                        max_depth,
                        &mut cur_ring,
                    );
                } else {
                    cur_ring.push(p);
                    start_pt = Some(p);
                }
                cur_pt = Some(p);
            }
            BezierCommand::Close => {
                flush_ring(&mut cur_ring, &mut rings);
                cur_pt = start_pt;
            }
        }
    }
    flush_ring(&mut cur_ring, &mut rings);
    rings
}

/// Flatten a Bezier path and classify the largest-area ring as CW `outer` and any contained
/// secondary rings as CCW `holes`.
pub fn contour_from_bezier_path(
    commands: &[BezierCommand],
    flatness_eps: f64,
) -> Option<ContourPolygon> {
    let rings = flatten_bezier_path(commands, flatness_eps, DEFAULT_BEZIER_MAX_DEPTH);
    if rings.is_empty() {
        return None;
    }
    let mut ranked: Vec<(f64, Vec<(f64, f64)>)> = rings
        .into_iter()
        .map(|r| (polygon_signed_area(&r).abs(), r))
        .filter(|(a, _)| *a > GEOM_EPS)
        .collect();
    if ranked.is_empty() {
        return None;
    }
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut outer = ranked.remove(0).1;
    if polygon_signed_area(&outer) < 0.0 {
        outer.reverse();
    }
    let outer_only = ContourPolygon::new(outer.clone());

    let mut holes = Vec::new();
    for (_, mut ring) in ranked {
        // Check if this ring lies inside `outer`.
        if let Some(&first_pt) = ring.first()
            && point_in_polygon_winding(first_pt, &outer_only, WindingRule::EvenOdd)
        {
            if polygon_signed_area(&ring) > 0.0 {
                ring.reverse(); // Holes use CCW winding in screen coordinates.
            }
            holes.push(ring);
        }
    }

    Some(ContourPolygon::with_holes(outer, holes))
}

/// Outward offset-polygon Minkowski inflation for a closed polygon ring.
///
/// Shifts every edge outward by the directional elliptical support function derived from
/// `margin` (`left`, `right`, `top`, `bottom`), and joins consecutive offset edges via
/// [`JoinStyle::Miter`], [`JoinStyle::Bevel`], or [`JoinStyle::Round`].
///
/// - For a clockwise (`area > 0` in Y-down screen space) outer ring with `outward = true`,
///   the ring expands outward.
/// - For a counter-clockwise (`area < 0`) interior hole ring with `outward = false`,
///   the hole contracts inward (expanding the solid region into the hole by `margin`).
pub fn minkowski_inflate_ring(
    ring: &[(f64, f64)],
    margin: FloatMargins,
    join: JoinStyle,
    expand_outer: bool,
) -> Vec<(f64, f64)> {
    let mut cleaned = ring.to_vec();
    clean_ring(&mut cleaned);
    let n = cleaned.len();
    if n < 3 {
        return cleaned;
    }
    let ml = margin.left.max(0.0);
    let mr = margin.right.max(0.0);
    let mt = margin.top.max(0.0);
    let mb = margin.bottom.max(0.0);
    if ml <= GEOM_EPS && mr <= GEOM_EPS && mt <= GEOM_EPS && mb <= GEOM_EPS {
        return cleaned;
    }

    let area = polygon_signed_area(&cleaned);
    if area.abs() <= GEOM_EPS {
        return cleaned;
    }

    // In Y-down screen coordinates:
    // - CW ring (area > 0): outward normal of edge (dx, dy) is (dy, -dx) / len.
    // - CCW ring (area < 0): outward normal of edge (dx, dy) is (-dy, dx) / len.
    // Expanding an outer ring moves along its outward normal (+1); contracting a hole moves along
    // its inward normal (-1), which moves the solid boundary outward into the hole!
    let base_sign = if area > 0.0 { 1.0 } else { -1.0 };
    let normal_sign = if expand_outer { base_sign } else { -base_sign };

    // Precompute shifted edge lines (a_off -> b_off) and unit shift normals.
    struct OffsetEdge {
        a: (f64, f64),
        b: (f64, f64),
        nx: f64,
        ny: f64,
        dist: f64,
    }

    let mut edges = Vec::with_capacity(n);
    for i in 0..n {
        let p0 = cleaned[i];
        let p1 = cleaned[(i + 1) % n];
        let dx = p1.0 - p0.0;
        let dy = p1.1 - p0.1;
        let len = dx.hypot(dy);
        if len <= GEOM_EPS {
            continue;
        }
        let nx = normal_sign * (dy / len);
        let ny = normal_sign * (-dx / len);
        let (ox, oy, dist) = directional_support_offset(nx, ny, ml, mr, mt, mb);
        edges.push(OffsetEdge {
            a: (p0.0 + ox, p0.1 + oy),
            b: (p1.0 + ox, p1.1 + oy),
            nx,
            ny,
            dist,
        });
    }

    let m = edges.len();
    if m < 3 {
        return cleaned;
    }

    let mut out = Vec::with_capacity(m * 2);
    for i in 0..m {
        let prev = &edges[(i + m - 1) % m];
        let curr = &edges[i];
        let vertex = cleaned[i % n];

        // Cross product of previous normal to current normal detects convex vs reflex turn.
        // For CW outer expansion (normal_sign > 0), a convex vertex turns clockwise, so
        // prev_n × curr_n > 0 in Y-down screen coordinates.
        let n_cross = prev.nx * curr.ny - prev.ny * curr.nx;
        let is_convex_corner = (n_cross * normal_sign) > GEOM_EPS;
        let dot = (prev.nx * curr.nx + prev.ny * curr.ny).clamp(-1.0, 1.0);

        if (1.0 - dot).abs() <= 1e-6 {
            // Nearly collinear edges: emit midpoint of adjacent offset endpoints.
            out.push(mid(prev.b, curr.a));
            continue;
        }

        if !is_convex_corner {
            // Reflex (concave) corner: intersect the two shifted lines cleanly if well-conditioned,
            // otherwise connect via bevel to avoid runaway spikes.
            if let Some(inter) = intersect_infinite_lines(prev.a, prev.b, curr.a, curr.b) {
                let d = (inter.0 - vertex.0).hypot(inter.1 - vertex.1);
                let max_r = prev.dist.max(curr.dist) * DEFAULT_MITER_LIMIT.max(2.0);
                if d <= max_r + GEOM_EPS {
                    out.push(inter);
                } else {
                    out.push(prev.b);
                    out.push(curr.a);
                }
            } else {
                out.push(prev.b);
                out.push(curr.a);
            }
            continue;
        }

        match join {
            JoinStyle::Bevel => {
                out.push(prev.b);
                out.push(curr.a);
            }
            JoinStyle::Miter { limit } => {
                let miter_lim = limit.max(1.0);
                if let Some(inter) = intersect_infinite_lines(prev.a, prev.b, curr.a, curr.b) {
                    let dist = (inter.0 - vertex.0).hypot(inter.1 - vertex.1);
                    let ref_r = prev.dist.max(curr.dist).max(GEOM_EPS);
                    if dist <= miter_lim * ref_r + GEOM_EPS {
                        out.push(inter);
                    } else {
                        out.push(prev.b);
                        out.push(curr.a);
                    }
                } else {
                    out.push(prev.b);
                    out.push(curr.a);
                }
            }
            JoinStyle::Round { arc_segments } => {
                let a0 = prev.ny.atan2(prev.nx);
                let a1 = curr.ny.atan2(curr.nx);
                let mut sweep = a1 - a0;
                if normal_sign > 0.0 {
                    while sweep <= 0.0 {
                        sweep += 2.0 * PI;
                    }
                } else {
                    while sweep >= 0.0 {
                        sweep -= 2.0 * PI;
                    }
                }
                let steps = ((sweep.abs() / (0.5 * PI)) * (arc_segments.max(1) as f64))
                    .ceil()
                    .clamp(1.0, 32.0) as usize;
                out.push(prev.b);
                for s in 1..steps {
                    let t = (s as f64) / (steps as f64);
                    let ang = a0 + sweep * t;
                    let (sy, sx) = ang.sin_cos();
                    let (ox, oy, _) = directional_support_offset(sx, sy, ml, mr, mt, mb);
                    out.push((vertex.0 + ox, vertex.1 + oy));
                }
                out.push(curr.a);
            }
        }
    }

    clean_ring(&mut out);
    out
}

/// Outward Minkowski inflation of a full [`ContourPolygon`] (outer ring expanded outward,
/// interior holes contracted inward and dropped if they collapse).
pub fn minkowski_inflate_contour(
    contour: &ContourPolygon,
    margin: FloatMargins,
    join: JoinStyle,
) -> ContourPolygon {
    if !contour.is_valid() {
        return contour.clone();
    }
    let outer = minkowski_inflate_ring(&contour.outer, margin, join, true);
    let mut holes = Vec::new();
    for hole in &contour.holes {
        let orig_area = polygon_signed_area(hole);
        if orig_area.abs() <= GEOM_EPS {
            continue;
        }
        let shrunk = minkowski_inflate_ring(hole, margin, join, false);
        let new_area = polygon_signed_area(&shrunk);
        // Retain only if hole preserved its orientation (did not invert/collapse) and remains non-trivial.
        if shrunk.len() >= 3 && (new_area * orig_area) > 0.0 && new_area.abs() > 1.0 {
            holes.push(shrunk);
        }
    }
    ContourPolygon::with_holes(outer, holes)
}

/// Smooth C¹ directional quarter-ellipse support offset for asymmetric `(left, right, top, bottom)` margins.
///
/// - For uniform `r = left = right = top = bottom`, returns `(r * nx, r * ny, r)` (exact disk Minkowski sum).
/// - On cardinal axes `(±1, 0), (0, ±1)`, returns exact `(left, right, top, bottom)` displacements.
#[inline]
fn directional_support_offset(
    nx: f64,
    ny: f64,
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
) -> (f64, f64, f64) {
    let rx = if nx >= 0.0 { right } else { left };
    let ry = if ny >= 0.0 { bottom } else { top };
    let h = (rx * nx).hypot(ry * ny);
    if h <= GEOM_EPS {
        return (0.0, 0.0, 0.0);
    }
    ((rx * rx * nx) / h, (ry * ry * ny) / h, h)
}

fn intersect_infinite_lines(
    a0: (f64, f64),
    a1: (f64, f64),
    b0: (f64, f64),
    b1: (f64, f64),
) -> Option<(f64, f64)> {
    let r = (a1.0 - a0.0, a1.1 - a0.1);
    let s = (b1.0 - b0.0, b1.1 - b0.1);
    let denom = r.0 * s.1 - r.1 * s.0;
    if denom.abs() <= 1e-9 {
        return None;
    }
    let qp = (b0.0 - a0.0, b0.1 - a0.1);
    let t = (qp.0 * s.1 - qp.1 * s.0) / denom;
    Some((a0.0 + t * r.0, a0.1 + t * r.1))
}

#[inline]
fn mid(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5)
}

#[inline]
fn point_to_chord_distance(pt: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-12 {
        return (pt.0 - a.0).hypot(pt.1 - a.1);
    }
    let t = (((pt.0 - a.0) * dx + (pt.1 - a.1) * dy) / len_sq).clamp(0.0, 1.0);
    let px = a.0 + t * dx;
    let py = a.1 + t * dy;
    (pt.0 - px).hypot(pt.1 - py)
}

fn clean_ring(ring: &mut Vec<(f64, f64)>) {
    ring.retain(|(x, y)| x.is_finite() && y.is_finite());
    ring.dedup_by(|a, b| (a.0 - b.0).abs() <= GEOM_EPS && (a.1 - b.1).abs() <= GEOM_EPS);
    while ring.len() >= 2 {
        let first = ring[0];
        let last = *ring.last().unwrap();
        if (first.0 - last.0).abs() <= GEOM_EPS && (first.1 - last.1).abs() <= GEOM_EPS {
            ring.pop();
        } else {
            break;
        }
    }
}
