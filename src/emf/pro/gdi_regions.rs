//! Scanline-Band GDI Region Algebra (`GdiRegion`).
//!
//! Canonical Y-X banded integer rectangle-set representation matching Windows GDI region semantics:
//! - Horizontal bands `[top, bottom)` are strictly ordered, non-overlapping, and non-empty.
//! - Within each band, horizontal spans `[left, right)` are strictly ordered, non-overlapping,
//!   and non-adjacent (`spans[i].right < spans[i + 1].left`).
//! - Vertically adjacent bands with identical span lists are automatically coalesced.
//!
//! Because the representation is strictly canonical, structural equality (`PartialEq`/`Eq`) is
//! exact set equality in $\mathbb{Z}^2$.
//!
//! Clean-room implementation from public MS-GDI Region specifications. 100% safe Rust & WASM-safe.

use crate::paint::{ClipShape, FillRule, VectorPath};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Half-open integer rectangle `[left, right) x [top, bottom)` matching Windows GDI `RECT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RegionRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RegionRect {
    #[inline]
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    #[inline]
    pub const fn from_xywh(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            left: x,
            top: y,
            right: x.saturating_add(width),
            bottom: y.saturating_add(height),
        }
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    #[inline]
    pub const fn width(self) -> u64 {
        if self.right > self.left {
            (self.right as i64 - self.left as i64) as u64
        } else {
            0
        }
    }

    #[inline]
    pub const fn height(self) -> u64 {
        if self.bottom > self.top {
            (self.bottom as i64 - self.top as i64) as u64
        } else {
            0
        }
    }

    #[inline]
    pub const fn area(self) -> u64 {
        self.width().saturating_mul(self.height())
    }

    #[inline]
    pub const fn contains_point(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }

    #[inline]
    pub fn to_rect_px(self) -> RectPx {
        RectPx {
            x: self.left as f64,
            y: self.top as f64,
            width: self.width() as f64,
            height: self.height() as f64,
        }
    }
}

/// Half-open horizontal span `[left, right)` with `left < right`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct XSpan {
    pub left: i32,
    pub right: i32,
}

impl XSpan {
    #[inline]
    pub const fn new(left: i32, right: i32) -> Self {
        Self { left, right }
    }

    #[inline]
    pub const fn width(self) -> u64 {
        if self.right > self.left {
            (self.right as i64 - self.left as i64) as u64
        } else {
            0
        }
    }
}

/// Single horizontal scanline band `[top, bottom)` containing sorted disjoint non-adjacent spans.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RegionBand {
    pub top: i32,
    pub bottom: i32,
    pub spans: Vec<XSpan>,
}

impl RegionBand {
    #[inline]
    pub const fn height(&self) -> u64 {
        if self.bottom > self.top {
            (self.bottom as i64 - self.top as i64) as u64
        } else {
            0
        }
    }
}

/// Windows GDI `CombineRgn` mode constants (`RGN_AND` .. `RGN_COPY`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u32)]
pub enum RegionCombineMode {
    /// Intersection: `src1 ∩ src2` (`RGN_AND = 1`).
    And = 1,
    /// Union: `src1 ∪ src2` (`RGN_OR = 2`).
    Or = 2,
    /// Symmetric difference: `src1 ⊕ src2` (`RGN_XOR = 3`).
    Xor = 3,
    /// Set difference: `src1 \ src2` (`RGN_DIFF = 4`).
    Diff = 4,
    /// Copy of `src1` (`RGN_COPY = 5`).
    Copy = 5,
}

impl RegionCombineMode {
    /// Decode a Windows GDI `RGN_*` integer constant.
    pub const fn from_gdi(code: u32) -> Option<Self> {
        match code {
            1 => Some(Self::And),
            2 => Some(Self::Or),
            3 => Some(Self::Xor),
            4 => Some(Self::Diff),
            5 => Some(Self::Copy),
            _ => None,
        }
    }
}

/// Windows GDI region complexity classification (`NULLREGION`, `SIMPLEREGION`, `COMPLEXREGION`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u32)]
pub enum RegionComplexity {
    NullRegion = 1,
    SimpleRegion = 2,
    ComplexRegion = 3,
}

/// Canonical Y-X banded GDI Region supporting exact boolean set algebra, vertical band coalescing,
/// translation, and logarithmic hit-testing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
pub struct GdiRegion {
    bands: Vec<RegionBand>,
}

impl GdiRegion {
    /// Create an empty region (`NULLREGION`).
    #[inline]
    pub const fn empty() -> Self {
        Self { bands: Vec::new() }
    }

    /// Create a region from a single half-open rectangle. Degenerate rectangles produce an empty region.
    pub fn from_rect(rect: RegionRect) -> Self {
        if rect.is_empty() {
            return Self::empty();
        }
        Self {
            bands: vec![RegionBand {
                top: rect.top,
                bottom: rect.bottom,
                spans: vec![XSpan::new(rect.left, rect.right)],
            }],
        }
    }

    /// Build a canonical region representing the union of all provided rectangles.
    pub fn from_rects(rects: &[RegionRect]) -> Self {
        // Divide-and-conquer balanced union gives O(n log n) even on large unordered rectangle lists.
        let mut regions: Vec<Self> = rects
            .iter()
            .copied()
            .filter(|r| !r.is_empty())
            .map(Self::from_rect)
            .collect();
        if regions.is_empty() {
            return Self::empty();
        }
        while regions.len() > 1 {
            let mut next = Vec::with_capacity(regions.len().div_ceil(2));
            let mut iter = regions.into_iter();
            while let Some(a) = iter.next() {
                if let Some(b) = iter.next() {
                    next.push(a.or(&b));
                } else {
                    next.push(a);
                }
            }
            regions = next;
        }
        regions.pop().unwrap_or_else(Self::empty)
    }

    /// Scanline-rasterize an axis-aligned integer ellipse inside `rect` into a canonical region
    /// (matching GDI `CreateEllipticRgn`).
    pub fn from_ellipse(rect: RegionRect) -> Self {
        if rect.is_empty() {
            return Self::empty();
        }
        // Guard against absurd heights on malformed inputs.
        const MAX_ELLIPSE_SCANLINES: u64 = 1_000_000;
        if rect.height() > MAX_ELLIPSE_SCANLINES {
            return Self::from_rect(rect);
        }

        let rx = (rect.right as f64 - rect.left as f64) * 0.5;
        let ry = (rect.bottom as f64 - rect.top as f64) * 0.5;
        let cx = rect.left as f64 + rx;
        let cy = rect.top as f64 + ry;

        let mut bands = Vec::new();
        for y in rect.top..rect.bottom {
            let dy = (y as f64 + 0.5) - cy;
            let norm_y = dy / ry;
            let inside = 1.0 - norm_y * norm_y;
            if inside <= 0.0 {
                continue;
            }
            let dx = rx * inside.sqrt();
            let left = (cx - dx).ceil().max(rect.left as f64) as i32;
            let right = (cx + dx).floor().min(rect.right as f64) as i32;
            if left < right {
                push_band_coalesced(&mut bands, y, y + 1, vec![XSpan::new(left, right)]);
            }
        }
        Self { bands }
    }

    /// Scanline-rasterize a polygon into a canonical region using the given winding rule
    /// (matching GDI `CreatePolygonRgn`).
    pub fn from_polygon(points: &[(i32, i32)], fill_rule: FillRule) -> Self {
        if points.len() < 3 {
            return Self::empty();
        }
        let mut min_y = i32::MAX;
        let mut max_y = i32::MIN;
        for &(_, y) in points {
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        if min_y >= max_y {
            return Self::empty();
        }
        const MAX_POLY_SCANLINES: i64 = 1_000_000;
        if (max_y as i64 - min_y as i64) > MAX_POLY_SCANLINES {
            return Self::empty();
        }

        let n = points.len();
        let mut bands = Vec::new();
        let mut crossings: Vec<(f64, i32)> = Vec::new();

        for y in min_y..max_y {
            let scan_y = y as f64 + 0.5;
            crossings.clear();
            for i in 0..n {
                let (x0, y0) = points[i];
                let (x1, y1) = points[(i + 1) % n];
                let y0f = y0 as f64;
                let y1f = y1 as f64;
                let (dir, crosses) = if y0f <= scan_y && y1f > scan_y {
                    (1, true)
                } else if y1f <= scan_y && y0f > scan_y {
                    (-1, true)
                } else {
                    (0, false)
                };
                if crosses {
                    let t = (scan_y - y0f) / (y1f - y0f);
                    let x = x0 as f64 + t * (x1 as f64 - x0 as f64);
                    crossings.push((x, dir));
                }
            }
            if crossings.len() < 2 {
                continue;
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));

            let mut spans: Vec<XSpan> = Vec::new();
            match fill_rule {
                FillRule::EvenOdd => {
                    for pair in crossings.as_chunks::<2>().0 {
                        let left = pair[0].0.ceil() as i32;
                        let right = pair[1].0.ceil() as i32;
                        if left < right {
                            push_span_merged(&mut spans, XSpan::new(left, right));
                        }
                    }
                }
                FillRule::NonZero => {
                    let mut winding = 0i32;
                    let mut start_x = 0.0f64;
                    for &(x, dir) in &crossings {
                        let was_inside = winding != 0;
                        winding += dir;
                        let now_inside = winding != 0;
                        if !was_inside && now_inside {
                            start_x = x;
                        } else if was_inside && !now_inside {
                            let left = start_x.ceil() as i32;
                            let right = x.ceil() as i32;
                            if left < right {
                                push_span_merged(&mut spans, XSpan::new(left, right));
                            }
                        }
                    }
                }
            }
            if !spans.is_empty() {
                push_band_coalesced(&mut bands, y, y + 1, spans);
            }
        }
        Self { bands }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bands.is_empty()
    }

    #[inline]
    pub fn bands(&self) -> &[RegionBand] {
        &self.bands
    }

    /// Return the GDI complexity classification (`NullRegion`, `SimpleRegion`, or `ComplexRegion`).
    pub fn complexity(&self) -> RegionComplexity {
        if self.bands.is_empty() {
            RegionComplexity::NullRegion
        } else if self.bands.len() == 1 && self.bands[0].spans.len() == 1 {
            RegionComplexity::SimpleRegion
        } else {
            RegionComplexity::ComplexRegion
        }
    }

    /// Return the exact tight bounding box of the region, or `None` if empty.
    pub fn bounds(&self) -> Option<RegionRect> {
        let first = self.bands.first()?;
        let last = self.bands.last()?;
        let mut min_x = i32::MAX;
        let mut max_x = i32::MIN;
        for band in &self.bands {
            if let Some(s) = band.spans.first() {
                min_x = min_x.min(s.left);
            }
            if let Some(s) = band.spans.last() {
                max_x = max_x.max(s.right);
            }
        }
        Some(RegionRect::new(min_x, first.top, max_x, last.bottom))
    }

    /// Total integer pixel area covered by the region.
    pub fn area(&self) -> u64 {
        let mut total = 0u64;
        for band in &self.bands {
            let h = band.height();
            let row_w: u64 = band.spans.iter().map(|s| s.width()).sum();
            total = total.saturating_add(h.saturating_mul(row_w));
        }
        total
    }

    /// Enumerate all canonical Y-X rectangles composing this region.
    pub fn rects(&self) -> Vec<RegionRect> {
        let count: usize = self.bands.iter().map(|b| b.spans.len()).sum();
        let mut out = Vec::with_capacity(count);
        for band in &self.bands {
            for &span in &band.spans {
                out.push(RegionRect::new(
                    span.left,
                    band.top,
                    span.right,
                    band.bottom,
                ));
            }
        }
        out
    }

    /// Combine two regions using any Windows GDI [`RegionCombineMode`].
    pub fn combine(&self, other: &Self, mode: RegionCombineMode) -> Self {
        match mode {
            RegionCombineMode::Copy => return self.clone(),
            RegionCombineMode::And => {
                if self.is_empty() || other.is_empty() {
                    return Self::empty();
                }
            }
            RegionCombineMode::Or => {
                if self.is_empty() {
                    return other.clone();
                }
                if other.is_empty() {
                    return self.clone();
                }
            }
            RegionCombineMode::Xor => {
                if self.is_empty() {
                    return other.clone();
                }
                if other.is_empty() {
                    return self.clone();
                }
            }
            RegionCombineMode::Diff => {
                if self.is_empty() {
                    return Self::empty();
                }
                if other.is_empty() {
                    return self.clone();
                }
            }
        }

        let mut out: Vec<RegionBand> = Vec::new();
        let mut ia = 0usize;
        let mut ib = 0usize;
        let mut y_cur = i32::MIN;

        while ia < self.bands.len() || ib < other.bands.len() {
            let ba = self.bands.get(ia);
            let bb = other.bands.get(ib);

            let a_active = ba.is_some_and(|b| b.top <= y_cur && y_cur < b.bottom);
            let b_active = bb.is_some_and(|b| b.top <= y_cur && y_cur < b.bottom);

            if !a_active && !b_active {
                y_cur = match (ba, bb) {
                    (Some(a), Some(b)) => a.top.min(b.top),
                    (Some(a), None) => a.top,
                    (None, Some(b)) => b.top,
                    (None, None) => break,
                };
                continue;
            }

            let y0 = y_cur;
            let next_a = ba.map(|a| if a_active { a.bottom } else { a.top });
            let next_b = bb.map(|b| if b_active { b.bottom } else { b.top });
            let y1 = match (next_a, next_b) {
                (Some(ya), Some(yb)) => ya.min(yb),
                (Some(ya), None) => ya,
                (None, Some(yb)) => yb,
                (None, None) => break,
            };

            let spans_a: &[XSpan] = if a_active { &ba.unwrap().spans } else { &[] };
            let spans_b: &[XSpan] = if b_active { &bb.unwrap().spans } else { &[] };

            let combined = combine_spans_1d(spans_a, spans_b, mode);
            if !combined.is_empty() {
                push_band_coalesced(&mut out, y0, y1, combined);
            }

            y_cur = y1;
            if let Some(a) = ba
                && a.bottom <= y_cur
            {
                ia += 1;
            }
            if let Some(b) = bb
                && b.bottom <= y_cur
            {
                ib += 1;
            }
        }

        Self { bands: out }
    }

    #[inline]
    pub fn and(&self, other: &Self) -> Self {
        self.combine(other, RegionCombineMode::And)
    }

    #[inline]
    pub fn or(&self, other: &Self) -> Self {
        self.combine(other, RegionCombineMode::Or)
    }

    #[inline]
    pub fn xor(&self, other: &Self) -> Self {
        self.combine(other, RegionCombineMode::Xor)
    }

    #[inline]
    pub fn diff(&self, other: &Self) -> Self {
        self.combine(other, RegionCombineMode::Diff)
    }

    /// Translate the region in place by `(dx, dy)` using saturating arithmetic while preserving
    /// canonical invariants.
    pub fn offset(&mut self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        let mut rebuilt = Vec::with_capacity(self.bands.len());
        for band in &self.bands {
            let top = band.top.saturating_add(dy);
            let bottom = band.bottom.saturating_add(dy);
            if top >= bottom {
                continue;
            }
            let mut spans = Vec::with_capacity(band.spans.len());
            for &s in &band.spans {
                let left = s.left.saturating_add(dx);
                let right = s.right.saturating_add(dx);
                if left < right {
                    push_span_merged(&mut spans, XSpan::new(left, right));
                }
            }
            if !spans.is_empty() {
                push_band_coalesced(&mut rebuilt, top, bottom, spans);
            }
        }
        self.bands = rebuilt;
    }

    /// Return a translated copy of this region.
    pub fn translated(&self, dx: i32, dy: i32) -> Self {
        let mut copy = self.clone();
        copy.offset(dx, dy);
        copy
    }

    /// Test whether integer point `(x, y)` lies inside the region ($O(\log B + \log S)$).
    pub fn point_in_region(&self, x: i32, y: i32) -> bool {
        let band_idx = self.bands.binary_search_by(|b| {
            if y < b.top {
                Ordering::Greater
            } else if y >= b.bottom {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        });
        let Ok(bi) = band_idx else {
            return false;
        };
        let spans = &self.bands[bi].spans;
        spans
            .binary_search_by(|s| {
                if x < s.left {
                    Ordering::Greater
                } else if x >= s.right {
                    Ordering::Less
                } else {
                    Ordering::Equal
                }
            })
            .is_ok()
    }

    /// Test whether any part of `rect` overlaps this region (matching Windows GDI `RectInRegion`).
    pub fn rect_in_region(&self, rect: RegionRect) -> bool {
        if rect.is_empty() || self.bands.is_empty() {
            return false;
        }
        // Binary search to first band with `bottom > rect.top`.
        let start = self.bands.partition_point(|b| b.bottom <= rect.top);
        for band in &self.bands[start..] {
            if band.top >= rect.bottom {
                break;
            }
            let s_idx = band.spans.partition_point(|s| s.right <= rect.left);
            if let Some(span) = band.spans.get(s_idx)
                && span.left < rect.right
            {
                return true;
            }
        }
        false
    }

    /// Test whether `rect` is completely contained inside this region.
    pub fn rect_contained_in_region(&self, rect: RegionRect) -> bool {
        if rect.is_empty() {
            return true;
        }
        Self::from_rect(rect).diff(self).is_empty()
    }

    /// Convert this region into a Paint IR v2 [`ClipShape`] (`None` when empty).
    pub fn to_clip_shape(&self) -> Option<ClipShape> {
        match self.complexity() {
            RegionComplexity::NullRegion => None,
            RegionComplexity::SimpleRegion => {
                let b = &self.bands[0];
                let s = b.spans[0];
                Some(ClipShape::Rect(
                    RegionRect::new(s.left, b.top, s.right, b.bottom).to_rect_px(),
                ))
            }
            RegionComplexity::ComplexRegion => {
                let mut path = VectorPath::new();
                for band in &self.bands {
                    let y0 = band.top as f64;
                    let y1 = band.bottom as f64;
                    for &span in &band.spans {
                        let x0 = span.left as f64;
                        let x1 = span.right as f64;
                        path.move_to(x0, y0)
                            .line_to(x1, y0)
                            .line_to(x1, y1)
                            .line_to(x0, y1)
                            .close();
                    }
                }
                Some(ClipShape::VectorPath {
                    path,
                    fill_rule: FillRule::NonZero,
                })
            }
        }
    }

    /// Verify all canonical Y-X band invariants (vertical ordering, non-emptiness, span ordering,
    /// non-adjacency, and full vertical band coalescing).
    pub fn is_canonical(&self) -> bool {
        for (i, band) in self.bands.iter().enumerate() {
            if band.top >= band.bottom || band.spans.is_empty() {
                return false;
            }
            for (j, span) in band.spans.iter().enumerate() {
                if span.left >= span.right {
                    return false;
                }
                if j > 0 && band.spans[j - 1].right >= span.left {
                    return false;
                }
            }
            if i > 0 {
                let prev = &self.bands[i - 1];
                if prev.bottom > band.top {
                    return false;
                }
                if prev.bottom == band.top && prev.spans == band.spans {
                    return false;
                }
            }
        }
        true
    }
}

/// Push a band onto `out`, coalescing vertically when `top == prev.bottom` and spans match.
#[inline]
fn push_band_coalesced(out: &mut Vec<RegionBand>, top: i32, bottom: i32, spans: Vec<XSpan>) {
    if top >= bottom || spans.is_empty() {
        return;
    }
    if let Some(prev) = out.last_mut()
        && prev.bottom == top
        && prev.spans == spans
    {
        prev.bottom = bottom;
        return;
    }
    out.push(RegionBand { top, bottom, spans });
}

/// Push an `XSpan` onto a sorted span list, merging if overlapping or adjacent.
#[inline]
fn push_span_merged(spans: &mut Vec<XSpan>, span: XSpan) {
    if span.left >= span.right {
        return;
    }
    if let Some(prev) = spans.last_mut()
        && span.left <= prev.right
    {
        prev.right = prev.right.max(span.right);
        return;
    }
    spans.push(span);
}

/// Exact $O(|a| + |b|)$ 1D sweep-line boolean algebra over two sorted disjoint non-adjacent
/// `XSpan` slices.
fn combine_spans_1d(a: &[XSpan], b: &[XSpan], mode: RegionCombineMode) -> Vec<XSpan> {
    match mode {
        RegionCombineMode::Copy => return a.to_vec(),
        RegionCombineMode::And if a.is_empty() || b.is_empty() => return Vec::new(),
        RegionCombineMode::Or if a.is_empty() => return b.to_vec(),
        RegionCombineMode::Or if b.is_empty() => return a.to_vec(),
        RegionCombineMode::Xor if a.is_empty() => return b.to_vec(),
        RegionCombineMode::Xor if b.is_empty() => return a.to_vec(),
        RegionCombineMode::Diff if a.is_empty() => return Vec::new(),
        RegionCombineMode::Diff if b.is_empty() => return a.to_vec(),
        _ => {}
    }

    let mut out = Vec::with_capacity(a.len() + b.len());
    let mut ia = 0usize;
    let mut ib = 0usize;
    let mut in_a = false;
    let mut in_b = false;
    let mut active = false;
    let mut open_x = 0i32;

    loop {
        let next_a = a.get(ia).map(|s| if in_a { s.right } else { s.left });
        let next_b = b.get(ib).map(|s| if in_b { s.right } else { s.left });
        let x = match (next_a, next_b) {
            (Some(xa), Some(xb)) => xa.min(xb),
            (Some(xa), None) => xa,
            (None, Some(xb)) => xb,
            (None, None) => break,
        };

        if next_a == Some(x) {
            if in_a {
                in_a = false;
                ia += 1;
            } else {
                in_a = true;
            }
        }
        if next_b == Some(x) {
            if in_b {
                in_b = false;
                ib += 1;
            } else {
                in_b = true;
            }
        }

        let new_active = match mode {
            RegionCombineMode::And => in_a && in_b,
            RegionCombineMode::Or => in_a || in_b,
            RegionCombineMode::Xor => in_a ^ in_b,
            RegionCombineMode::Diff => in_a && !in_b,
            RegionCombineMode::Copy => in_a,
        };

        if !active && new_active {
            open_x = x;
            active = true;
        } else if active && !new_active {
            if open_x < x {
                push_span_merged(&mut out, XSpan::new(open_x, x));
            }
            active = false;
        }
    }

    out
}
