//! Pure-Rust 2D Spatial R-Tree & STR (Sort-Tile-Recursive) Index with Bit-Packed Node Bounds.
//!
//! Designed for high-density floating page layouts containing hundreds to thousands of shapes,
//! images, callouts, and exclusion polygons:
//! - **Bit-packed 16-bit quantized bounds ([`PackedBounds16`])**: encodes `(min_x, min_y, max_x, max_y)`
//!   as four `u16` lanes packed into a single `u64` relative to a page/document [`PackedQuantizer`],
//!   enabling branch-minimal integer AABB rejection before exact `f64` verification with **zero false
//!   negatives** (conservative floor on min, ceil on max).
//! - **STR (Sort-Tile-Recursive) bulk loader**: packs static or rebuilt page float sets into
//!   near-optimal minimum-overlap leaves in `O(N log N)` time.
//! - **Dynamic insert & delete**: Guttman quadratic split (`pick_seeds` + `pick_next`) with
//!   configurable node fanout `[min_entries, max_entries]` and `condense_tree` orphan reinsertion.
//! - **Rich spatial queries**:
//!   - `O(log N + k)` rectangle intersection & containment queries (`query_rect`, `query_contained`)
//!   - Point hit-testing (`query_point`) and Euclidean radius search (`query_radius`)
//!   - Best-first Hjaltason-Samet `k`-NN search (`nearest_k`, `nearest_k_to_rect`)
//!   - Slab-method 2D raycast hit-testing (`raycast`, `raycast_first`)
//!   - Batch overlapping-pair spatial join (`find_overlapping_pairs`)
//!
//! 100% safe Rust (zero `unsafe`) and `wasm32`-compatible (no `std::time`).

use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Geometric epsilon used across `solver_pro` spatial predicates.
pub const SPATIAL_EPS: f64 = 1e-9;

/// Default maximum number of entries per R-Tree node.
pub const DEFAULT_RTREE_MAX_ENTRIES: usize = 12;

/// Default minimum number of entries per non-root R-Tree node.
pub const DEFAULT_RTREE_MIN_ENTRIES: usize = 4;

/// Maximum safe quantized coordinate value for [`PackedBounds16`].
pub const PACKED_COORD_MAX: u16 = u16::MAX;

/// 2D point in floating-point pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Point2D {
    pub x: f64,
    pub y: f64,
}

impl Point2D {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn from_tuple(p: (f64, f64)) -> Self {
        Self { x: p.0, y: p.1 }
    }

    #[inline]
    pub const fn to_tuple(self) -> (f64, f64) {
        (self.x, self.y)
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
    pub fn scale(self, s: f64) -> Self {
        Self {
            x: self.x * s,
            y: self.y * s,
        }
    }

    #[inline]
    pub fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y
    }

    /// 2D scalar cross product (`self.x * other.y - self.y * other.x`).
    #[inline]
    pub fn cross(self, other: Self) -> f64 {
        self.x * other.y - self.y * other.x
    }

    #[inline]
    pub fn length_sq(self) -> f64 {
        self.x * self.x + self.y * self.y
    }

    #[inline]
    pub fn length(self) -> f64 {
        self.length_sq().sqrt()
    }

    #[inline]
    pub fn distance_sq(self, other: Self) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        dx * dx + dy * dy
    }

    #[inline]
    pub fn distance(self, other: Self) -> f64 {
        self.distance_sq(other).sqrt()
    }

    #[inline]
    pub fn normalized(self) -> Option<Self> {
        let len = self.length();
        if len > SPATIAL_EPS && len.is_finite() {
            Some(Self {
                x: self.x / len,
                y: self.y / len,
            })
        } else {
            None
        }
    }

    #[inline]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
        }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

impl From<(f64, f64)> for Point2D {
    #[inline]
    fn from(value: (f64, f64)) -> Self {
        Self {
            x: value.0,
            y: value.1,
        }
    }
}

impl From<Point2D> for (f64, f64) {
    #[inline]
    fn from(value: Point2D) -> Self {
        (value.x, value.y)
    }
}

/// Directed 2D line segment from `start` to `end`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Segment2D {
    pub start: Point2D,
    pub end: Point2D,
}

impl Segment2D {
    #[inline]
    pub const fn new(start: Point2D, end: Point2D) -> Self {
        Self { start, end }
    }

    #[inline]
    pub fn direction(self) -> Point2D {
        self.end.sub(self.start)
    }

    #[inline]
    pub fn length(self) -> f64 {
        self.start.distance(self.end)
    }

    #[inline]
    pub fn midpoint(self) -> Point2D {
        self.start.lerp(self.end, 0.5)
    }

    #[inline]
    pub fn point_at(self, t: f64) -> Point2D {
        self.start.lerp(self.end, t)
    }

    #[inline]
    pub fn bounds(self) -> Aabb2D {
        Aabb2D::from_points(self.start, self.end)
    }
}

/// Axis-aligned 2D bounding box stored in `(min_x, min_y, max_x, max_y)` form for fast spatial math.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Aabb2D {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl Aabb2D {
    pub const ZERO: Self = Self {
        min_x: 0.0,
        min_y: 0.0,
        max_x: 0.0,
        max_y: 0.0,
    };

    /// Construct an axis-aligned box, normalizing inverted coordinates.
    #[inline]
    pub fn new(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Self {
        Self {
            min_x: min_x.min(max_x),
            min_y: min_y.min(max_y),
            max_x: min_x.max(max_x),
            max_y: min_y.max(max_y),
        }
    }

    /// Construct from `(x, y, width, height)` dimensions.
    #[inline]
    pub fn from_xywh(x: f64, y: f64, width: f64, height: f64) -> Self {
        let w = width.max(0.0);
        let h = height.max(0.0);
        Self {
            min_x: x,
            min_y: y,
            max_x: x + w,
            max_y: y + h,
        }
    }

    /// Construct from a crate [`RectPx`].
    #[inline]
    pub fn from_rect_px(rect: RectPx) -> Self {
        Self::from_xywh(rect.x, rect.y, rect.width, rect.height)
    }

    /// Convert to a crate [`RectPx`].
    #[inline]
    pub fn to_rect_px(self) -> RectPx {
        RectPx {
            x: self.min_x,
            y: self.min_y,
            width: (self.max_x - self.min_x).max(0.0),
            height: (self.max_y - self.min_y).max(0.0),
        }
    }

    /// Construct the tightest box enclosing two points.
    #[inline]
    pub fn from_points(a: Point2D, b: Point2D) -> Self {
        Self {
            min_x: a.x.min(b.x),
            min_y: a.y.min(b.y),
            max_x: a.x.max(b.x),
            max_y: a.y.max(b.y),
        }
    }

    /// Construct the tightest box enclosing an iterator of points.
    pub fn from_point_iter<I: IntoIterator<Item = Point2D>>(iter: I) -> Option<Self> {
        let mut it = iter.into_iter();
        let first = it.next()?;
        let mut min_x = first.x;
        let mut min_y = first.y;
        let mut max_x = first.x;
        let mut max_y = first.y;
        for p in it {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        Some(Self {
            min_x,
            min_y,
            max_x,
            max_y,
        })
    }

    #[inline]
    pub fn width(self) -> f64 {
        (self.max_x - self.min_x).max(0.0)
    }

    #[inline]
    pub fn height(self) -> f64 {
        (self.max_y - self.min_y).max(0.0)
    }

    #[inline]
    pub fn center_x(self) -> f64 {
        0.5 * (self.min_x + self.max_x)
    }

    #[inline]
    pub fn center_y(self) -> f64 {
        0.5 * (self.min_y + self.max_y)
    }

    #[inline]
    pub fn center(self) -> Point2D {
        Point2D::new(self.center_x(), self.center_y())
    }

    #[inline]
    pub fn area(self) -> f64 {
        self.width() * self.height()
    }

    #[inline]
    pub fn perimeter(self) -> f64 {
        2.0 * (self.width() + self.height())
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x.is_finite()
            && self.max_y.is_finite()
    }

    #[inline]
    pub fn union(self, other: Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    #[inline]
    pub fn intersection(self, other: Self) -> Option<Self> {
        let min_x = self.min_x.max(other.min_x);
        let min_y = self.min_y.max(other.min_y);
        let max_x = self.max_x.min(other.max_x);
        let max_y = self.max_y.min(other.max_y);
        if min_x <= max_x && min_y <= max_y {
            Some(Self {
                min_x,
                min_y,
                max_x,
                max_y,
            })
        } else {
            None
        }
    }

    /// Inclusive overlap test (`self` and `other` touch or share positive area).
    #[inline]
    pub fn intersects(self, other: Self) -> bool {
        self.min_x <= other.max_x
            && self.max_x >= other.min_x
            && self.min_y <= other.max_y
            && self.max_y >= other.min_y
    }

    /// Strict interior overlap test (positive overlap area exceeding `eps` along both axes).
    #[inline]
    pub fn overlaps_strict(self, other: Self, eps: f64) -> bool {
        self.min_x < other.max_x - eps
            && self.max_x > other.min_x + eps
            && self.min_y < other.max_y - eps
            && self.max_y > other.min_y + eps
    }

    /// Inclusive point containment test.
    #[inline]
    pub fn contains_point(self, x: f64, y: f64) -> bool {
        x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y
    }

    /// Inclusive box containment test (`other` lies completely inside `self`).
    #[inline]
    pub fn contains_aabb(self, other: Self) -> bool {
        other.min_x >= self.min_x
            && other.max_x <= self.max_x
            && other.min_y >= self.min_y
            && other.max_y <= self.max_y
    }

    /// Expand outward uniformly on all four sides by `margin`.
    #[inline]
    pub fn inflate(self, margin: f64) -> Self {
        Self::new(
            self.min_x - margin,
            self.min_y - margin,
            self.max_x + margin,
            self.max_y + margin,
        )
    }

    /// Expand outward asymmetrically by `(left, right, top, bottom)`.
    #[inline]
    pub fn expand_ltrb(self, left: f64, right: f64, top: f64, bottom: f64) -> Self {
        Self::new(
            self.min_x - left,
            self.min_y - top,
            self.max_x + right,
            self.max_y + bottom,
        )
    }

    /// Translate box by `(dx, dy)`.
    #[inline]
    pub fn translated(self, dx: f64, dy: f64) -> Self {
        Self {
            min_x: self.min_x + dx,
            min_y: self.min_y + dy,
            max_x: self.max_x + dx,
            max_y: self.max_y + dy,
        }
    }

    /// Minimum squared Euclidean distance from point `(x, y)` to this AABB (`0.0` if inside).
    #[inline]
    pub fn min_distance_sq_to_point(self, x: f64, y: f64) -> f64 {
        let dx = if x < self.min_x {
            self.min_x - x
        } else if x > self.max_x {
            x - self.max_x
        } else {
            0.0
        };
        let dy = if y < self.min_y {
            self.min_y - y
        } else if y > self.max_y {
            y - self.max_y
        } else {
            0.0
        };
        dx * dx + dy * dy
    }

    /// Minimum Euclidean distance from point `(x, y)` to this AABB.
    #[inline]
    pub fn min_distance_to_point(self, x: f64, y: f64) -> f64 {
        self.min_distance_sq_to_point(x, y).sqrt()
    }

    /// Minimum squared Euclidean distance between two AABBs (`0.0` if they intersect).
    #[inline]
    pub fn min_distance_sq_to_aabb(self, other: Self) -> f64 {
        let dx = if self.max_x < other.min_x {
            other.min_x - self.max_x
        } else if other.max_x < self.min_x {
            self.min_x - other.max_x
        } else {
            0.0
        };
        let dy = if self.max_y < other.min_y {
            other.min_y - self.max_y
        } else if other.max_y < self.min_y {
            self.min_y - other.max_y
        } else {
            0.0
        };
        dx * dx + dy * dy
    }

    /// Area enlargement required to absorb `other`.
    #[inline]
    pub fn enlargement_for(self, other: Self) -> f64 {
        self.union(other).area() - self.area()
    }

    /// Area of overlap between `self` and `other`.
    #[inline]
    pub fn overlap_area(self, other: Self) -> f64 {
        match self.intersection(other) {
            Some(inter) => inter.area(),
            None => 0.0,
        }
    }
}

impl From<RectPx> for Aabb2D {
    #[inline]
    fn from(value: RectPx) -> Self {
        Self::from_rect_px(value)
    }
}

impl From<Aabb2D> for RectPx {
    #[inline]
    fn from(value: Aabb2D) -> Self {
        value.to_rect_px()
    }
}

/// 2D ray with origin `origin` and direction `dir` (not required to be unit-length, though
/// `Ray2D::new_normalized` normalizes for Euclidean `t` distances).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Ray2D {
    pub origin: Point2D,
    pub dir: Point2D,
}

impl Ray2D {
    /// Construct a raw ray `origin + t * dir` for `t >= 0`.
    #[inline]
    pub const fn new(origin: Point2D, dir: Point2D) -> Self {
        Self { origin, dir }
    }

    /// Construct a unit-direction ray (returns `None` if `dir` is degenerate).
    pub fn new_normalized(origin: Point2D, dir: Point2D) -> Option<Self> {
        let unit = dir.normalized()?;
        Some(Self { origin, dir: unit })
    }

    /// Evaluate point at ray parameter `t`.
    #[inline]
    pub fn point_at(self, t: f64) -> Point2D {
        Point2D::new(
            self.origin.x + self.dir.x * t,
            self.origin.y + self.dir.y * t,
        )
    }

    /// Exact Kay-Kajiya slab intersection test against `aabb` for `t in [0.0, max_t]`.
    ///
    /// Returns `Some((t_enter, t_exit))` where `t_enter >= 0.0` is the first intersection parameter
    /// (`0.0` when `origin` lies inside `aabb`) and `t_exit <= max_t`.
    pub fn intersect_aabb(self, aabb: Aabb2D, max_t: f64) -> Option<(f64, f64)> {
        if !max_t.is_finite() || max_t < 0.0 {
            return None;
        }
        let mut t_min = 0.0_f64;
        let mut t_max = max_t;

        // X slab
        if self.dir.x.abs() <= SPATIAL_EPS {
            if self.origin.x < aabb.min_x || self.origin.x > aabb.max_x {
                return None;
            }
        } else {
            let inv_dx = 1.0 / self.dir.x;
            let mut tx1 = (aabb.min_x - self.origin.x) * inv_dx;
            let mut tx2 = (aabb.max_x - self.origin.x) * inv_dx;
            if tx1 > tx2 {
                std::mem::swap(&mut tx1, &mut tx2);
            }
            t_min = t_min.max(tx1);
            t_max = t_max.min(tx2);
            if t_min > t_max {
                return None;
            }
        }

        // Y slab
        if self.dir.y.abs() <= SPATIAL_EPS {
            if self.origin.y < aabb.min_y || self.origin.y > aabb.max_y {
                return None;
            }
        } else {
            let inv_dy = 1.0 / self.dir.y;
            let mut ty1 = (aabb.min_y - self.origin.y) * inv_dy;
            let mut ty2 = (aabb.max_y - self.origin.y) * inv_dy;
            if ty1 > ty2 {
                std::mem::swap(&mut ty1, &mut ty2);
            }
            t_min = t_min.max(ty1);
            t_max = t_max.min(ty2);
            if t_min > t_max {
                return None;
            }
        }

        Some((t_min, t_max))
    }
}

/// Bit-packed 16-bit quantized 2D bounding box stored in a single `u64`:
/// - bits `0..16`:  `min_x: u16`
/// - bits `16..32`: `min_y: u16`
/// - bits `32..48`: `max_x: u16`
/// - bits `48..64`: `max_y: u16`
///
/// Conservative quantization guarantees that for any two exact boxes `A` and `B`,
/// `A.intersects(B) ==> pack(A).intersects(pack(B))` (zero false negatives).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct PackedBounds16(pub u64);

impl PackedBounds16 {
    /// Catch-all maximal packed bounds (`[0..65535] x [0..65535]`).
    pub const FULL: Self = Self::pack(0, 0, PACKED_COORD_MAX, PACKED_COORD_MAX);

    #[inline]
    pub const fn pack(min_x: u16, min_y: u16, max_x: u16, max_y: u16) -> Self {
        let bits = (min_x as u64)
            | ((min_y as u64) << 16)
            | ((max_x as u64) << 32)
            | ((max_y as u64) << 48);
        Self(bits)
    }

    #[inline]
    pub const fn min_x(self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }

    #[inline]
    pub const fn min_y(self) -> u16 {
        ((self.0 >> 16) & 0xFFFF) as u16
    }

    #[inline]
    pub const fn max_x(self) -> u16 {
        ((self.0 >> 32) & 0xFFFF) as u16
    }

    #[inline]
    pub const fn max_y(self) -> u16 {
        ((self.0 >> 48) & 0xFFFF) as u16
    }

    /// Fast integer AABB overlap check between two packed bounds.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        self.min_x() <= other.max_x()
            && self.max_x() >= other.min_x()
            && self.min_y() <= other.max_y()
            && self.max_y() >= other.min_y()
    }

    /// Fast integer containment check (`other` within `self`).
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        other.min_x() >= self.min_x()
            && other.max_x() <= self.max_x()
            && other.min_y() >= self.min_y()
            && other.max_y() <= self.max_y()
    }

    /// Component-wise union of two packed bounds.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        let min_x = if self.min_x() < other.min_x() {
            self.min_x()
        } else {
            other.min_x()
        };
        let min_y = if self.min_y() < other.min_y() {
            self.min_y()
        } else {
            other.min_y()
        };
        let max_x = if self.max_x() > other.max_x() {
            self.max_x()
        } else {
            other.max_x()
        };
        let max_y = if self.max_y() > other.max_y() {
            self.max_y()
        } else {
            other.max_y()
        };
        Self::pack(min_x, min_y, max_x, max_y)
    }
}

/// Linear coordinate quantizer mapping a 2D floating-point domain into `[0..65535]^2`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PackedQuantizer {
    pub domain: Aabb2D,
    inv_span_x: f64,
    inv_span_y: f64,
}

impl Default for PackedQuantizer {
    fn default() -> Self {
        Self::from_domain(Aabb2D::new(0.0, 0.0, 1024.0, 1536.0))
    }
}

impl PackedQuantizer {
    /// Construct a quantizer covering `domain` with slight safety padding so boundary coordinates
    /// never overflow `u16`.
    pub fn from_domain(domain: Aabb2D) -> Self {
        let padded = Aabb2D {
            min_x: domain.min_x - 1.0,
            min_y: domain.min_y - 1.0,
            max_x: domain.max_x + 1.0,
            max_y: domain.max_y + 1.0,
        };
        let span_x = (padded.max_x - padded.min_x).max(1.0);
        let span_y = (padded.max_y - padded.min_y).max(1.0);
        let scale = f64::from(PACKED_COORD_MAX);
        Self {
            domain: padded,
            inv_span_x: scale / span_x,
            inv_span_y: scale / span_y,
        }
    }

    #[inline]
    fn quantize_lo(val: f64, origin: f64, inv_span: f64) -> u16 {
        if !val.is_finite() {
            return 0;
        }
        let q = ((val - origin) * inv_span).floor();
        q.clamp(0.0, f64::from(PACKED_COORD_MAX)) as u16
    }

    #[inline]
    fn quantize_hi(val: f64, origin: f64, inv_span: f64) -> u16 {
        if !val.is_finite() {
            return PACKED_COORD_MAX;
        }
        let q = ((val - origin) * inv_span).ceil();
        q.clamp(0.0, f64::from(PACKED_COORD_MAX)) as u16
    }

    /// Conservatively pack `aabb` into [`PackedBounds16`] (floor for min, ceil for max).
    #[inline]
    pub fn pack(&self, aabb: Aabb2D) -> PackedBounds16 {
        let min_x = Self::quantize_lo(aabb.min_x, self.domain.min_x, self.inv_span_x);
        let min_y = Self::quantize_lo(aabb.min_y, self.domain.min_y, self.inv_span_y);
        let max_x = Self::quantize_hi(aabb.max_x, self.domain.min_x, self.inv_span_x).max(min_x);
        let max_y = Self::quantize_hi(aabb.max_y, self.domain.min_y, self.inv_span_y).max(min_y);
        PackedBounds16::pack(min_x, min_y, max_x, max_y)
    }

    /// Pack a single point `(x, y)` conservatively as a degenerate 1-cell box.
    #[inline]
    pub fn pack_point(&self, x: f64, y: f64) -> PackedBounds16 {
        self.pack(Aabb2D::new(x, y, x, y))
    }
}

/// Configuration for [`RTreeIndex`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RTreeConfig {
    /// Maximum children/entries per node (`>= 4`).
    pub max_entries: usize,
    /// Minimum children/entries per non-root node (`2 <= min_entries <= max_entries / 2`).
    pub min_entries: usize,
    /// Enable `PackedBounds16` integer pre-filtering before exact `f64` AABB checks.
    pub enable_packed_filter: bool,
}

impl Default for RTreeConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_RTREE_MAX_ENTRIES,
            min_entries: DEFAULT_RTREE_MIN_ENTRIES,
            enable_packed_filter: true,
        }
    }
}

impl RTreeConfig {
    /// Construct a sanitized configuration guaranteeing `max_entries >= 4` and
    /// `2 <= min_entries <= max_entries / 2`.
    pub fn new(max_entries: usize, min_entries: usize) -> Self {
        let max_e = max_entries.max(4);
        let min_e = min_entries.clamp(2, max_e / 2);
        Self {
            max_entries: max_e,
            min_entries: min_e,
            enable_packed_filter: true,
        }
    }
}

/// A leaf payload entry stored in [`RTreeIndex`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RTreeEntry<T> {
    pub bounds: Aabb2D,
    pub packed: PackedBounds16,
    pub value: T,
}

impl<T> RTreeEntry<T> {
    #[inline]
    pub fn new(bounds: Aabb2D, value: T) -> Self {
        Self {
            bounds,
            packed: PackedBounds16::FULL,
            value,
        }
    }
}

/// Child reference inside an internal R-Tree node, carrying cached exact + bit-packed bounds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct ChildSlot {
    node_idx: usize,
    bounds: Aabb2D,
    packed: PackedBounds16,
}

/// Internal or leaf node payload stored in the R-Tree arena.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum NodeKind<T> {
    Leaf(Vec<RTreeEntry<T>>),
    Internal(Vec<ChildSlot>),
}

/// Contiguous arena node inside [`RTreeIndex`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct RTreeNode<T> {
    bounds: Aabb2D,
    packed: PackedBounds16,
    height: u32,
    alive: bool,
    kind: NodeKind<T>,
}

impl<T> RTreeNode<T> {
    fn new_leaf(capacity: usize) -> Self {
        Self {
            bounds: Aabb2D::ZERO,
            packed: PackedBounds16::FULL,
            height: 0,
            alive: true,
            kind: NodeKind::Leaf(Vec::with_capacity(capacity)),
        }
    }

    fn new_internal(height: u32, capacity: usize) -> Self {
        Self {
            bounds: Aabb2D::ZERO,
            packed: PackedBounds16::FULL,
            height,
            alive: true,
            kind: NodeKind::Internal(Vec::with_capacity(capacity)),
        }
    }

    fn entry_count(&self) -> usize {
        match &self.kind {
            NodeKind::Leaf(entries) => entries.len(),
            NodeKind::Internal(children) => children.len(),
        }
    }

    fn recompute_bounds(&mut self, quantizer: &PackedQuantizer) {
        match &self.kind {
            NodeKind::Leaf(entries) => {
                if let Some((first, rest)) = entries.split_first() {
                    let mut b = first.bounds;
                    let mut p = first.packed;
                    for e in rest {
                        b = b.union(e.bounds);
                        p = p.union(e.packed);
                    }
                    self.bounds = b;
                    self.packed = p.union(quantizer.pack(b));
                } else {
                    self.bounds = Aabb2D::ZERO;
                    self.packed = PackedBounds16::FULL;
                }
            }
            NodeKind::Internal(children) => {
                if let Some((first, rest)) = children.split_first() {
                    let mut b = first.bounds;
                    let mut p = first.packed;
                    for c in rest {
                        b = b.union(c.bounds);
                        p = p.union(c.packed);
                    }
                    self.bounds = b;
                    self.packed = p.union(quantizer.pack(b));
                } else {
                    self.bounds = Aabb2D::ZERO;
                    self.packed = PackedBounds16::FULL;
                }
            }
        }
    }
}

/// Result of a `k`-nearest-neighbor spatial query.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NearestHit<T> {
    pub item: T,
    pub distance_sq: f64,
    pub distance: f64,
}

/// Result of a 2D raycast spatial query.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RaycastHit<T> {
    pub item: T,
    pub t_enter: f64,
    pub t_exit: f64,
    pub hit_point: Point2D,
}

/// Structural health and memory statistics for [`RTreeIndex`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RTreeStats {
    pub item_count: usize,
    pub live_nodes: usize,
    pub leaf_nodes: usize,
    pub internal_nodes: usize,
    pub dead_slots: usize,
    pub tree_height: u32,
    pub avg_leaf_fill: f64,
    pub root_bounds: Option<Aabb2D>,
}

/// Internal priority queue item for best-first `k`-NN search.
#[derive(Debug, Clone, Copy)]
struct KnnQueueItem {
    dist_sq: f64,
    is_leaf_entry: bool,
    node_idx: usize,
    entry_idx: usize,
}

impl PartialEq for KnnQueueItem {
    fn eq(&self, other: &Self) -> bool {
        self.dist_sq.to_bits() == other.dist_sq.to_bits()
            && self.is_leaf_entry == other.is_leaf_entry
            && self.node_idx == other.node_idx
            && self.entry_idx == other.entry_idx
    }
}

impl Eq for KnnQueueItem {}

impl PartialOrd for KnnQueueItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for KnnQueueItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap ordering: smallest dist_sq pops first.
        other
            .dist_sq
            .total_cmp(&self.dist_sq)
            .then_with(|| self.is_leaf_entry.cmp(&other.is_leaf_entry))
            .then_with(|| other.node_idx.cmp(&self.node_idx))
            .then_with(|| other.entry_idx.cmp(&self.entry_idx))
    }
}

/// Internal priority queue item for closest-first raycast traversal.
#[derive(Debug, Clone, Copy)]
struct RayQueueItem {
    t_enter: f64,
    t_exit: f64,
    is_leaf_entry: bool,
    node_idx: usize,
    entry_idx: usize,
}

impl PartialEq for RayQueueItem {
    fn eq(&self, other: &Self) -> bool {
        self.t_enter.to_bits() == other.t_enter.to_bits()
            && self.is_leaf_entry == other.is_leaf_entry
            && self.node_idx == other.node_idx
            && self.entry_idx == other.entry_idx
    }
}

impl Eq for RayQueueItem {}

impl PartialOrd for RayQueueItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RayQueueItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .t_enter
            .total_cmp(&self.t_enter)
            .then_with(|| self.is_leaf_entry.cmp(&other.is_leaf_entry))
            .then_with(|| other.node_idx.cmp(&self.node_idx))
            .then_with(|| other.entry_idx.cmp(&self.entry_idx))
    }
}

/// Pure-Rust 2D Spatial R-Tree with STR bulk loading, quadratic-split dynamic insert/delete,
/// and bit-packed [`PackedBounds16`] acceleration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RTreeIndex<T> {
    config: RTreeConfig,
    quantizer: PackedQuantizer,
    nodes: Vec<RTreeNode<T>>,
    root: Option<usize>,
    len: usize,
}

impl<T> Default for RTreeIndex<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> RTreeIndex<T> {
    /// Create an empty R-Tree with default configuration.
    pub fn new() -> Self {
        Self::with_config(RTreeConfig::default())
    }

    /// Create an empty R-Tree with custom node fanout configuration.
    pub fn with_config(config: RTreeConfig) -> Self {
        let sanitized = RTreeConfig {
            max_entries: config.max_entries.max(4),
            min_entries: config.min_entries.clamp(2, config.max_entries.max(4) / 2),
            enable_packed_filter: config.enable_packed_filter,
        };
        Self {
            config: sanitized,
            quantizer: PackedQuantizer::default(),
            nodes: Vec::new(),
            root: None,
            len: 0,
        }
    }

    /// Build an STR (Sort-Tile-Recursive) bulk-packed R-Tree from `(bounds, value)` pairs.
    ///
    /// Achieves tight minimum-overlap leaves and optimal `PackedQuantizer` bit-packing in
    /// `O(N log N)` time.
    pub fn bulk_load_str(items: Vec<(Aabb2D, T)>, config: RTreeConfig) -> Self {
        let mut tree = Self::with_config(config);
        if items.is_empty() {
            return tree;
        }

        // Compute global bounding domain for tight 16-bit quantization.
        let mut global_bounds = items[0].0;
        for (b, _) in items.iter().skip(1) {
            global_bounds = global_bounds.union(*b);
        }
        tree.quantizer = PackedQuantizer::from_domain(global_bounds);
        tree.len = items.len();

        let max_e = tree.config.max_entries;
        let mut entries: Vec<RTreeEntry<T>> = items
            .into_iter()
            .map(|(bounds, value)| {
                let packed = tree.quantizer.pack(bounds);
                RTreeEntry {
                    bounds,
                    packed,
                    value,
                }
            })
            .collect();

        // STR Leaf level packing:
        // L = ceil(N / M), S = ceil(sqrt(L)), slab capacity = S * M.
        let leaf_count = entries.len().div_ceil(max_e);
        let slices = (leaf_count as f64).sqrt().ceil().max(1.0) as usize;
        let slab_capacity = slices.saturating_mul(max_e).max(max_e);

        entries.sort_by(|a, b| a.bounds.center_x().total_cmp(&b.bounds.center_x()));

        let mut level_slots: Vec<ChildSlot> = Vec::with_capacity(leaf_count);
        let mut offset = 0;
        while offset < entries.len() {
            let end = (offset + slab_capacity).min(entries.len());
            entries[offset..end]
                .sort_by(|a, b| a.bounds.center_y().total_cmp(&b.bounds.center_y()));
            offset = end;
        }

        // Partition sorted entries into leaves of at most `max_e` items.
        // Drain from the back or build leaves via chunks from an iterator.
        let mut iter = entries.into_iter();
        loop {
            let mut chunk: Vec<RTreeEntry<T>> = Vec::with_capacity(max_e);
            for _ in 0..max_e {
                match iter.next() {
                    Some(e) => chunk.push(e),
                    None => break,
                }
            }
            if chunk.is_empty() {
                break;
            }
            let mut leaf = RTreeNode::new_leaf(max_e);
            leaf.kind = NodeKind::Leaf(chunk);
            leaf.recompute_bounds(&tree.quantizer);
            let slot = ChildSlot {
                node_idx: tree.nodes.len(),
                bounds: leaf.bounds,
                packed: leaf.packed,
            };
            tree.nodes.push(leaf);
            level_slots.push(slot);
        }

        // Recursively pack parent levels bottom-up using STR on child slot centroids.
        let mut current_height = 1u32;
        while level_slots.len() > 1 {
            let parent_count = level_slots.len().div_ceil(max_e);
            let p_slices = (parent_count as f64).sqrt().ceil().max(1.0) as usize;
            let p_slab = p_slices.saturating_mul(max_e).max(max_e);

            level_slots.sort_by(|a, b| a.bounds.center_x().total_cmp(&b.bounds.center_x()));
            let mut pos = 0;
            while pos < level_slots.len() {
                let end = (pos + p_slab).min(level_slots.len());
                level_slots[pos..end]
                    .sort_by(|a, b| a.bounds.center_y().total_cmp(&b.bounds.center_y()));
                pos = end;
            }

            let mut next_level: Vec<ChildSlot> = Vec::with_capacity(parent_count);
            let mut slot_iter = level_slots.into_iter();
            loop {
                let mut children: Vec<ChildSlot> = Vec::with_capacity(max_e);
                for _ in 0..max_e {
                    match slot_iter.next() {
                        Some(c) => children.push(c),
                        None => break,
                    }
                }
                if children.is_empty() {
                    break;
                }
                let mut node = RTreeNode::new_internal(current_height, max_e);
                node.kind = NodeKind::Internal(children);
                node.recompute_bounds(&tree.quantizer);
                let slot = ChildSlot {
                    node_idx: tree.nodes.len(),
                    bounds: node.bounds,
                    packed: node.packed,
                };
                tree.nodes.push(node);
                next_level.push(slot);
            }

            level_slots = next_level;
            current_height += 1;
        }

        tree.root = level_slots.first().map(|s| s.node_idx);
        tree
    }

    /// Number of indexed entries.
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Return `true` if no entries are indexed.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Return the active configuration.
    #[inline]
    pub const fn config(&self) -> RTreeConfig {
        self.config
    }

    /// Return the active 16-bit coordinate quantizer.
    #[inline]
    pub const fn quantizer(&self) -> PackedQuantizer {
        self.quantizer
    }

    /// Return the exact global bounding box of all entries (`None` when empty).
    #[inline]
    pub fn root_bounds(&self) -> Option<Aabb2D> {
        let root_idx = self.root?;
        let root = &self.nodes[root_idx];
        if root.alive && root.entry_count() > 0 {
            Some(root.bounds)
        } else {
            None
        }
    }

    /// Return the height of the tree (`0` when empty, `1` for a single leaf root).
    pub fn depth(&self) -> u32 {
        match self.root {
            Some(idx) if self.nodes[idx].alive => self.nodes[idx].height + 1,
            _ => 0,
        }
    }

    /// Remove all entries and reset internal storage.
    pub fn clear(&mut self) {
        self.nodes.clear();
        self.root = None;
        self.len = 0;
    }

    /// Re-quantize all `PackedBounds16` values tightly against the current root bounds.
    /// Useful after many dynamic insertions expanded outside the initial domain.
    pub fn refresh_packed_bounds(&mut self) {
        let Some(root_idx) = self.root else {
            return;
        };
        if !self.nodes[root_idx].alive || self.nodes[root_idx].entry_count() == 0 {
            return;
        }
        self.quantizer = PackedQuantizer::from_domain(self.nodes[root_idx].bounds);
        self.refresh_subtree_packed(root_idx);
    }

    fn refresh_subtree_packed(&mut self, node_idx: usize) {
        let is_leaf = matches!(self.nodes[node_idx].kind, NodeKind::Leaf(_));
        if is_leaf {
            let q = self.quantizer;
            if let NodeKind::Leaf(entries) = &mut self.nodes[node_idx].kind {
                for e in entries.iter_mut() {
                    e.packed = q.pack(e.bounds);
                }
            }
            self.nodes[node_idx].recompute_bounds(&q);
        } else {
            let child_indices: Vec<usize> = match &self.nodes[node_idx].kind {
                NodeKind::Internal(children) => children.iter().map(|c| c.node_idx).collect(),
                NodeKind::Leaf(_) => Vec::new(),
            };
            for ci in &child_indices {
                self.refresh_subtree_packed(*ci);
            }
            let updated: Vec<(Aabb2D, PackedBounds16)> = child_indices
                .iter()
                .map(|&ci| (self.nodes[ci].bounds, self.nodes[ci].packed))
                .collect();
            let q = self.quantizer;
            if let NodeKind::Internal(children) = &mut self.nodes[node_idx].kind {
                for (slot, (b, p)) in children.iter_mut().zip(updated) {
                    slot.bounds = b;
                    slot.packed = p;
                }
            }
            self.nodes[node_idx].recompute_bounds(&q);
        }
    }

    /// Dynamically insert `(bounds, value)` into the R-Tree using Guttman quadratic splitting.
    pub fn insert(&mut self, bounds: Aabb2D, value: T) {
        if self.root.is_none() {
            self.quantizer = PackedQuantizer::from_domain(bounds.inflate(64.0));
            let packed = self.quantizer.pack(bounds);
            let mut leaf = RTreeNode::new_leaf(self.config.max_entries + 1);
            if let NodeKind::Leaf(entries) = &mut leaf.kind {
                entries.push(RTreeEntry {
                    bounds,
                    packed,
                    value,
                });
            }
            leaf.recompute_bounds(&self.quantizer);
            let root_idx = self.nodes.len();
            self.nodes.push(leaf);
            self.root = Some(root_idx);
            self.len += 1;
            return;
        }

        let packed = self.quantizer.pack(bounds);
        let entry = RTreeEntry {
            bounds,
            packed,
            value,
        };
        let root_idx = self.root.unwrap_or(0);
        let mut path: Vec<(usize, usize)> = Vec::new();
        let leaf_idx = self.choose_leaf(root_idx, bounds, &mut path);

        if let NodeKind::Leaf(entries) = &mut self.nodes[leaf_idx].kind {
            entries.push(entry);
        }
        self.nodes[leaf_idx].recompute_bounds(&self.quantizer);
        self.len += 1;

        let overflow = self.nodes[leaf_idx].entry_count() > self.config.max_entries;
        let split_sibling = if overflow {
            Some(self.split_leaf_quadratic(leaf_idx))
        } else {
            None
        };

        self.adjust_tree(leaf_idx, split_sibling, &path);

        // If the inserted box fell far outside the quantizer domain, refresh packed bounds
        // occasionally so bit-packed filtering stays sharp.
        if !self.quantizer.domain.contains_aabb(bounds) && self.len.is_power_of_two() {
            self.refresh_packed_bounds();
        }
    }

    /// Collect and drain all leaf entries inside a detached subtree (marking its nodes dead).
    fn drain_subtree_entries(&mut self, root_sub: usize, out: &mut Vec<RTreeEntry<T>>) {
        let mut stack = vec![root_sub];
        while let Some(idx) = stack.pop() {
            self.nodes[idx].alive = false;
            match &mut self.nodes[idx].kind {
                NodeKind::Leaf(entries) => {
                    out.append(entries);
                }
                NodeKind::Internal(children) => {
                    for child in children.drain(..) {
                        stack.push(child.node_idx);
                    }
                }
            }
        }
    }

    /// Insert a detached internal/leaf subtree at its matching `target_height` (used by `condense_tree`).
    fn reinsert_subtree(&mut self, subtree_idx: usize, target_height: u32) {
        let Some(root_idx) = self.root else {
            self.root = Some(subtree_idx);
            return;
        };

        let root_height = self.nodes[root_idx].height;
        if target_height > root_height {
            let mut drained = Vec::new();
            self.drain_subtree_entries(subtree_idx, &mut drained);
            for entry in drained {
                self.len = self.len.saturating_sub(1);
                self.insert(entry.bounds, entry.value);
            }
            return;
        }
        if target_height == root_height {
            // Create a new parent root combining current root and subtree_idx.
            let new_h = root_height + 1;
            let mut new_root = RTreeNode::new_internal(new_h, self.config.max_entries + 1);
            let s1 = ChildSlot {
                node_idx: root_idx,
                bounds: self.nodes[root_idx].bounds,
                packed: self.nodes[root_idx].packed,
            };
            let s2 = ChildSlot {
                node_idx: subtree_idx,
                bounds: self.nodes[subtree_idx].bounds,
                packed: self.nodes[subtree_idx].packed,
            };
            if let NodeKind::Internal(children) = &mut new_root.kind {
                children.push(s1);
                children.push(s2);
            }
            new_root.recompute_bounds(&self.quantizer);
            let new_root_idx = self.nodes.len();
            self.nodes.push(new_root);
            self.root = Some(new_root_idx);
            return;
        }

        let target_parent_height = target_height + 1;
        let bounds = self.nodes[subtree_idx].bounds;
        let packed = self.nodes[subtree_idx].packed;
        let mut path: Vec<(usize, usize)> = Vec::new();
        let parent_idx =
            self.choose_node_at_height(root_idx, target_parent_height, bounds, &mut path);

        if let NodeKind::Internal(children) = &mut self.nodes[parent_idx].kind {
            children.push(ChildSlot {
                node_idx: subtree_idx,
                bounds,
                packed,
            });
        }
        self.nodes[parent_idx].recompute_bounds(&self.quantizer);

        let split_sibling = if self.nodes[parent_idx].entry_count() > self.config.max_entries {
            Some(self.split_internal_quadratic(parent_idx))
        } else {
            None
        };
        self.adjust_tree(parent_idx, split_sibling, &path);
    }

    fn choose_leaf(
        &self,
        start_idx: usize,
        bounds: Aabb2D,
        path: &mut Vec<(usize, usize)>,
    ) -> usize {
        self.choose_node_at_height(start_idx, 0, bounds, path)
    }

    fn choose_node_at_height(
        &self,
        start_idx: usize,
        target_height: u32,
        bounds: Aabb2D,
        path: &mut Vec<(usize, usize)>,
    ) -> usize {
        let mut cur = start_idx;
        while self.nodes[cur].height > target_height {
            let NodeKind::Internal(children) = &self.nodes[cur].kind else {
                break;
            };
            let mut best_pos = 0usize;
            let mut best_enlarge = f64::INFINITY;
            let mut best_area = f64::INFINITY;

            for (pos, child) in children.iter().enumerate() {
                let area = child.bounds.area();
                let enlarge = child.bounds.union(bounds).area() - area;
                if enlarge < best_enlarge - SPATIAL_EPS
                    || ((enlarge - best_enlarge).abs() <= SPATIAL_EPS && area < best_area)
                {
                    best_enlarge = enlarge;
                    best_area = area;
                    best_pos = pos;
                }
            }

            let next_idx = children[best_pos].node_idx;
            path.push((cur, best_pos));
            cur = next_idx;
        }
        cur
    }

    /// Guttman quadratic split for an overflowing leaf node. Returns the newly allocated sibling index.
    fn split_leaf_quadratic(&mut self, leaf_idx: usize) -> usize {
        let mut all_entries: Vec<RTreeEntry<T>> = match &mut self.nodes[leaf_idx].kind {
            NodeKind::Leaf(entries) => std::mem::take(entries),
            NodeKind::Internal(_) => return leaf_idx,
        };

        let bounds_list: Vec<Aabb2D> = all_entries.iter().map(|e| e.bounds).collect();
        let (seed_a, seed_b) = pick_quadratic_seeds(&bounds_list);

        let max_e = self.config.max_entries;
        let min_e = self.config.min_entries;

        let mut group_a: Vec<RTreeEntry<T>> = Vec::with_capacity(max_e);
        let mut group_b: Vec<RTreeEntry<T>> = Vec::with_capacity(max_e);

        // Extract higher index first so lower index stays valid.
        let (hi, lo) = if seed_a > seed_b {
            (seed_a, seed_b)
        } else {
            (seed_b, seed_a)
        };
        let entry_hi = all_entries.swap_remove(hi);
        let entry_lo = all_entries.swap_remove(lo);
        if seed_a > seed_b {
            group_a.push(entry_hi);
            group_b.push(entry_lo);
        } else {
            group_a.push(entry_lo);
            group_b.push(entry_hi);
        }

        let mut box_a = group_a[0].bounds;
        let mut box_b = group_b[0].bounds;

        while !all_entries.is_empty() {
            let remaining = all_entries.len();
            if group_a.len() + remaining == min_e {
                for e in all_entries.drain(..) {
                    box_a = box_a.union(e.bounds);
                    group_a.push(e);
                }
                break;
            }
            if group_b.len() + remaining == min_e {
                for e in all_entries.drain(..) {
                    box_b = box_b.union(e.bounds);
                    group_b.push(e);
                }
                break;
            }

            let next_pos = pick_quadratic_next_leaf(&all_entries, box_a, box_b);
            let item = all_entries.swap_remove(next_pos);
            let enl_a = box_a.enlargement_for(item.bounds);
            let enl_b = box_b.enlargement_for(item.bounds);

            let choose_a = if (enl_a - enl_b).abs() > SPATIAL_EPS {
                enl_a < enl_b
            } else {
                let area_a = box_a.area();
                let area_b = box_b.area();
                if (area_a - area_b).abs() > SPATIAL_EPS {
                    area_a < area_b
                } else {
                    group_a.len() <= group_b.len()
                }
            };

            if choose_a {
                box_a = box_a.union(item.bounds);
                group_a.push(item);
            } else {
                box_b = box_b.union(item.bounds);
                group_b.push(item);
            }
        }

        let q = self.quantizer;
        self.nodes[leaf_idx].kind = NodeKind::Leaf(group_a);
        self.nodes[leaf_idx].recompute_bounds(&q);

        let mut sibling = RTreeNode::new_leaf(max_e + 1);
        sibling.kind = NodeKind::Leaf(group_b);
        sibling.recompute_bounds(&q);
        let sibling_idx = self.nodes.len();
        self.nodes.push(sibling);
        sibling_idx
    }

    /// Guttman quadratic split for an overflowing internal node.
    fn split_internal_quadratic(&mut self, node_idx: usize) -> usize {
        let node_height = self.nodes[node_idx].height;
        let mut all_children: Vec<ChildSlot> = match &mut self.nodes[node_idx].kind {
            NodeKind::Internal(children) => std::mem::take(children),
            NodeKind::Leaf(_) => return node_idx,
        };

        let bounds_list: Vec<Aabb2D> = all_children.iter().map(|c| c.bounds).collect();
        let (seed_a, seed_b) = pick_quadratic_seeds(&bounds_list);

        let max_e = self.config.max_entries;
        let min_e = self.config.min_entries;

        let mut group_a: Vec<ChildSlot> = Vec::with_capacity(max_e);
        let mut group_b: Vec<ChildSlot> = Vec::with_capacity(max_e);

        let (hi, lo) = if seed_a > seed_b {
            (seed_a, seed_b)
        } else {
            (seed_b, seed_a)
        };
        let slot_hi = all_children.swap_remove(hi);
        let slot_lo = all_children.swap_remove(lo);
        if seed_a > seed_b {
            group_a.push(slot_hi);
            group_b.push(slot_lo);
        } else {
            group_a.push(slot_lo);
            group_b.push(slot_hi);
        }

        let mut box_a = group_a[0].bounds;
        let mut box_b = group_b[0].bounds;

        while !all_children.is_empty() {
            let remaining = all_children.len();
            if group_a.len() + remaining == min_e {
                for c in all_children.drain(..) {
                    box_a = box_a.union(c.bounds);
                    group_a.push(c);
                }
                break;
            }
            if group_b.len() + remaining == min_e {
                for c in all_children.drain(..) {
                    box_b = box_b.union(c.bounds);
                    group_b.push(c);
                }
                break;
            }

            let next_pos = pick_quadratic_next_slots(&all_children, box_a, box_b);
            let item = all_children.swap_remove(next_pos);
            let enl_a = box_a.enlargement_for(item.bounds);
            let enl_b = box_b.enlargement_for(item.bounds);

            let choose_a = if (enl_a - enl_b).abs() > SPATIAL_EPS {
                enl_a < enl_b
            } else {
                let area_a = box_a.area();
                let area_b = box_b.area();
                if (area_a - area_b).abs() > SPATIAL_EPS {
                    area_a < area_b
                } else {
                    group_a.len() <= group_b.len()
                }
            };

            if choose_a {
                box_a = box_a.union(item.bounds);
                group_a.push(item);
            } else {
                box_b = box_b.union(item.bounds);
                group_b.push(item);
            }
        }

        let q = self.quantizer;
        self.nodes[node_idx].kind = NodeKind::Internal(group_a);
        self.nodes[node_idx].recompute_bounds(&q);

        let mut sibling = RTreeNode::new_internal(node_height, max_e + 1);
        sibling.kind = NodeKind::Internal(group_b);
        sibling.recompute_bounds(&q);
        let sibling_idx = self.nodes.len();
        self.nodes.push(sibling);
        sibling_idx
    }

    /// Propagate updated bounds and optional split siblings back up `path` to the root.
    fn adjust_tree(
        &mut self,
        mut cur_idx: usize,
        mut split_sibling: Option<usize>,
        path: &[(usize, usize)],
    ) {
        for &(parent_idx, child_pos) in path.iter().rev() {
            let cur_bounds = self.nodes[cur_idx].bounds;
            let cur_packed = self.nodes[cur_idx].packed;
            let sib_slot = split_sibling.map(|s_idx| ChildSlot {
                node_idx: s_idx,
                bounds: self.nodes[s_idx].bounds,
                packed: self.nodes[s_idx].packed,
            });

            if let NodeKind::Internal(children) = &mut self.nodes[parent_idx].kind {
                if let Some(slot) = children.get_mut(child_pos) {
                    slot.bounds = cur_bounds;
                    slot.packed = cur_packed;
                }
                if let Some(ss) = sib_slot {
                    children.push(ss);
                }
            }

            let q = self.quantizer;
            self.nodes[parent_idx].recompute_bounds(&q);

            if self.nodes[parent_idx].entry_count() > self.config.max_entries {
                split_sibling = Some(self.split_internal_quadratic(parent_idx));
            } else {
                split_sibling = None;
            }
            cur_idx = parent_idx;
        }

        // If the root itself split, allocate a new root one level higher.
        if let Some(sib_idx) = split_sibling {
            let new_height = self.nodes[cur_idx].height + 1;
            let mut new_root = RTreeNode::new_internal(new_height, self.config.max_entries + 1);
            let s1 = ChildSlot {
                node_idx: cur_idx,
                bounds: self.nodes[cur_idx].bounds,
                packed: self.nodes[cur_idx].packed,
            };
            let s2 = ChildSlot {
                node_idx: sib_idx,
                bounds: self.nodes[sib_idx].bounds,
                packed: self.nodes[sib_idx].packed,
            };
            if let NodeKind::Internal(children) = &mut new_root.kind {
                children.push(s1);
                children.push(s2);
            }
            new_root.recompute_bounds(&self.quantizer);
            let new_root_idx = self.nodes.len();
            self.nodes.push(new_root);
            self.root = Some(new_root_idx);
        }
    }

    /// Remove the first entry whose bounding box intersects `bounds` and satisfies `predicate`.
    ///
    /// Performs Guttman `condense_tree` to eliminate underfilled nodes and reinsert orphaned
    /// entries/subtrees so R-Tree balance invariants are preserved.
    pub fn remove_where<F>(&mut self, bounds: Aabb2D, mut predicate: F) -> Option<RTreeEntry<T>>
    where
        F: FnMut(&T) -> bool,
    {
        let root_idx = self.root?;
        let mut path: Vec<(usize, usize)> = Vec::new();
        let found = self.find_entry_path(root_idx, bounds, &mut predicate, &mut path)?;
        let (leaf_idx, entry_pos) = found;

        let removed = match &mut self.nodes[leaf_idx].kind {
            NodeKind::Leaf(entries) => entries.swap_remove(entry_pos),
            NodeKind::Internal(_) => return None,
        };
        self.len = self.len.saturating_sub(1);
        self.condense_tree(leaf_idx, &path);
        Some(removed)
    }

    /// Remove an entry matching exact value equality within `bounds`.
    pub fn remove(&mut self, bounds: Aabb2D, value: &T) -> Option<RTreeEntry<T>>
    where
        T: PartialEq,
    {
        self.remove_where(bounds, |v| v == value)
    }

    /// Update an entry's bounding box by removing it from `old_bounds` and reinserting at `new_bounds`.
    pub fn update_bounds(&mut self, old_bounds: Aabb2D, new_bounds: Aabb2D, value: &T) -> bool
    where
        T: PartialEq,
    {
        if let Some(entry) = self.remove(old_bounds, value) {
            self.insert(new_bounds, entry.value);
            true
        } else {
            false
        }
    }

    fn find_entry_path<F>(
        &self,
        node_idx: usize,
        query: Aabb2D,
        predicate: &mut F,
        path: &mut Vec<(usize, usize)>,
    ) -> Option<(usize, usize)>
    where
        F: FnMut(&T) -> bool,
    {
        let node = &self.nodes[node_idx];
        if !node.alive || !node.bounds.intersects(query) {
            return None;
        }
        match &node.kind {
            NodeKind::Leaf(entries) => {
                for (pos, entry) in entries.iter().enumerate() {
                    if entry.bounds.intersects(query) && predicate(&entry.value) {
                        return Some((node_idx, pos));
                    }
                }
                None
            }
            NodeKind::Internal(children) => {
                for (pos, child) in children.iter().enumerate() {
                    if !child.bounds.intersects(query) {
                        continue;
                    }
                    path.push((node_idx, pos));
                    if let Some(found) =
                        self.find_entry_path(child.node_idx, query, predicate, path)
                    {
                        return Some(found);
                    }
                    path.pop();
                }
                None
            }
        }
    }

    /// Guttman's `CondenseTree`: eliminate underfilled nodes up the ancestor chain, shrink root
    /// if it collapses to a single child, and reinsert orphaned leaves/subtrees.
    fn condense_tree(&mut self, leaf_idx: usize, path: &[(usize, usize)]) {
        let mut orphaned_entries: Vec<RTreeEntry<T>> = Vec::new();
        let mut orphaned_subtrees: Vec<(usize, u32)> = Vec::new();
        let mut cur_idx = leaf_idx;

        for &(parent_idx, child_pos) in path.iter().rev() {
            let underfilled = self.nodes[cur_idx].entry_count() < self.config.min_entries;
            if underfilled {
                // Detach `cur_idx` from `parent_idx`.
                if let NodeKind::Internal(children) = &mut self.nodes[parent_idx].kind {
                    if child_pos < children.len() && children[child_pos].node_idx == cur_idx {
                        children.swap_remove(child_pos);
                    } else if let Some(actual) = children.iter().position(|c| c.node_idx == cur_idx)
                    {
                        children.swap_remove(actual);
                    }
                }
                self.nodes[cur_idx].alive = false;
                let h = self.nodes[cur_idx].height;
                match &mut self.nodes[cur_idx].kind {
                    NodeKind::Leaf(entries) => {
                        orphaned_entries.append(entries);
                    }
                    NodeKind::Internal(children) => {
                        for child in children.drain(..) {
                            orphaned_subtrees.push((child.node_idx, h.saturating_sub(1)));
                        }
                    }
                }
            } else {
                let q = self.quantizer;
                self.nodes[cur_idx].recompute_bounds(&q);
                let b = self.nodes[cur_idx].bounds;
                let p = self.nodes[cur_idx].packed;
                if let NodeKind::Internal(children) = &mut self.nodes[parent_idx].kind {
                    if child_pos < children.len() && children[child_pos].node_idx == cur_idx {
                        children[child_pos].bounds = b;
                        children[child_pos].packed = p;
                    } else if let Some(slot) = children.iter_mut().find(|c| c.node_idx == cur_idx) {
                        slot.bounds = b;
                        slot.packed = p;
                    }
                }
            }
            cur_idx = parent_idx;
        }

        // Update or collapse root node.
        if let Some(root_idx) = self.root {
            let q = self.quantizer;
            self.nodes[root_idx].recompute_bounds(&q);
            match &mut self.nodes[root_idx].kind {
                NodeKind::Leaf(entries) => {
                    if entries.is_empty() {
                        self.nodes[root_idx].alive = false;
                        self.root = None;
                    }
                }
                NodeKind::Internal(children) => {
                    if children.is_empty() {
                        self.nodes[root_idx].alive = false;
                        self.root = None;
                    } else if children.len() == 1 {
                        let only_child = children[0].node_idx;
                        self.nodes[root_idx].alive = false;
                        self.root = Some(only_child);
                    }
                }
            }
        }

        // Reinsert orphaned subtrees at their original height.
        for (sub_idx, sub_height) in orphaned_subtrees {
            if self.nodes[sub_idx].alive {
                self.reinsert_subtree(sub_idx, sub_height);
            }
        }

        // Reinsert orphaned leaf entries (without double-counting `self.len`).
        for entry in orphaned_entries {
            self.len = self.len.saturating_sub(1);
            self.insert(entry.bounds, entry.value);
        }
    }

    /// Query all entries whose bounding box intersects `query` (inclusive).
    pub fn query_rect(&self, query: Aabb2D) -> Vec<&RTreeEntry<T>> {
        let mut out = Vec::new();
        self.query_rect_into(query, &mut out);
        out
    }

    /// Zero-reallocation variant of [`Self::query_rect`] appending hits into `out`.
    pub fn query_rect_into<'a>(&'a self, query: Aabb2D, out: &mut Vec<&'a RTreeEntry<T>>) {
        let Some(root_idx) = self.root else {
            return;
        };
        let use_packed = self.config.enable_packed_filter;
        let query_packed = if use_packed {
            self.quantizer.pack(query)
        } else {
            PackedBounds16::FULL
        };

        let mut stack: Vec<usize> = Vec::with_capacity(32);
        let root = &self.nodes[root_idx];
        if !root.alive {
            return;
        }
        if use_packed && !root.packed.intersects(query_packed) {
            return;
        }
        if !root.bounds.intersects(query) {
            return;
        }
        stack.push(root_idx);

        while let Some(node_idx) = stack.pop() {
            match &self.nodes[node_idx].kind {
                NodeKind::Leaf(entries) => {
                    for entry in entries {
                        if use_packed && !entry.packed.intersects(query_packed) {
                            continue;
                        }
                        if entry.bounds.intersects(query) {
                            out.push(entry);
                        }
                    }
                }
                NodeKind::Internal(children) => {
                    for child in children {
                        if use_packed && !child.packed.intersects(query_packed) {
                            continue;
                        }
                        if child.bounds.intersects(query) {
                            stack.push(child.node_idx);
                        }
                    }
                }
            }
        }
    }

    /// Query all entries strictly overlapping `query` (overlap width & height > `eps`).
    pub fn query_rect_strict(&self, query: Aabb2D, eps: f64) -> Vec<&RTreeEntry<T>> {
        let mut candidates = Vec::new();
        self.query_rect_into(query, &mut candidates);
        candidates
            .into_iter()
            .filter(|e| e.bounds.overlaps_strict(query, eps))
            .collect()
    }

    /// Query all entries whose bounding box contains point `(x, y)` (inclusive).
    pub fn query_point(&self, x: f64, y: f64) -> Vec<&RTreeEntry<T>> {
        self.query_rect(Aabb2D::new(x, y, x, y))
    }

    /// Query all entries fully contained inside `container`.
    pub fn query_contained(&self, container: Aabb2D) -> Vec<&RTreeEntry<T>> {
        let mut candidates = Vec::new();
        self.query_rect_into(container, &mut candidates);
        candidates
            .into_iter()
            .filter(|e| container.contains_aabb(e.bounds))
            .collect()
    }

    /// Query all entries within Euclidean distance `<= radius` of `(cx, cy)`, sorted by ascending
    /// distance.
    pub fn query_radius(&self, cx: f64, cy: f64, radius: f64) -> Vec<NearestHit<&RTreeEntry<T>>> {
        if !radius.is_finite() || radius < 0.0 {
            return Vec::new();
        }
        let r_sq = radius * radius;
        let query_box = Aabb2D::new(cx - radius, cy - radius, cx + radius, cy + radius);
        let candidates = self.query_rect(query_box);
        let mut hits: Vec<NearestHit<&RTreeEntry<T>>> = candidates
            .into_iter()
            .filter_map(|e| {
                let d_sq = e.bounds.min_distance_sq_to_point(cx, cy);
                if d_sq <= r_sq + SPATIAL_EPS {
                    Some(NearestHit {
                        item: e,
                        distance_sq: d_sq,
                        distance: d_sq.sqrt(),
                    })
                } else {
                    None
                }
            })
            .collect();
        hits.sort_by(|a, b| a.distance_sq.total_cmp(&b.distance_sq));
        hits
    }

    /// Exact Hjaltason-Samet best-first `k`-nearest-neighbor search from point `(x, y)`.
    pub fn nearest_k(&self, x: f64, y: f64, k: usize) -> Vec<NearestHit<&RTreeEntry<T>>> {
        if k == 0 {
            return Vec::new();
        }
        let Some(root_idx) = self.root else {
            return Vec::new();
        };
        let root = &self.nodes[root_idx];
        if !root.alive {
            return Vec::new();
        }

        let mut heap: BinaryHeap<KnnQueueItem> = BinaryHeap::with_capacity(64);
        heap.push(KnnQueueItem {
            dist_sq: root.bounds.min_distance_sq_to_point(x, y),
            is_leaf_entry: false,
            node_idx: root_idx,
            entry_idx: 0,
        });

        let mut results: Vec<NearestHit<&RTreeEntry<T>>> = Vec::with_capacity(k.min(self.len));
        while let Some(top) = heap.pop() {
            if top.is_leaf_entry {
                if let NodeKind::Leaf(entries) = &self.nodes[top.node_idx].kind {
                    let entry = &entries[top.entry_idx];
                    results.push(NearestHit {
                        item: entry,
                        distance_sq: top.dist_sq,
                        distance: top.dist_sq.sqrt(),
                    });
                    if results.len() >= k {
                        break;
                    }
                }
            } else {
                match &self.nodes[top.node_idx].kind {
                    NodeKind::Leaf(entries) => {
                        for (ei, entry) in entries.iter().enumerate() {
                            heap.push(KnnQueueItem {
                                dist_sq: entry.bounds.min_distance_sq_to_point(x, y),
                                is_leaf_entry: true,
                                node_idx: top.node_idx,
                                entry_idx: ei,
                            });
                        }
                    }
                    NodeKind::Internal(children) => {
                        for child in children {
                            heap.push(KnnQueueItem {
                                dist_sq: child.bounds.min_distance_sq_to_point(x, y),
                                is_leaf_entry: false,
                                node_idx: child.node_idx,
                                entry_idx: 0,
                            });
                        }
                    }
                }
            }
        }
        results
    }

    /// Exact best-first `k`-nearest-neighbor search measured from an axis-aligned target box.
    pub fn nearest_k_to_rect(&self, target: Aabb2D, k: usize) -> Vec<NearestHit<&RTreeEntry<T>>> {
        if k == 0 {
            return Vec::new();
        }
        let Some(root_idx) = self.root else {
            return Vec::new();
        };
        let root = &self.nodes[root_idx];
        if !root.alive {
            return Vec::new();
        }

        let mut heap: BinaryHeap<KnnQueueItem> = BinaryHeap::with_capacity(64);
        heap.push(KnnQueueItem {
            dist_sq: root.bounds.min_distance_sq_to_aabb(target),
            is_leaf_entry: false,
            node_idx: root_idx,
            entry_idx: 0,
        });

        let mut results: Vec<NearestHit<&RTreeEntry<T>>> = Vec::with_capacity(k.min(self.len));
        while let Some(top) = heap.pop() {
            if top.is_leaf_entry {
                if let NodeKind::Leaf(entries) = &self.nodes[top.node_idx].kind {
                    let entry = &entries[top.entry_idx];
                    results.push(NearestHit {
                        item: entry,
                        distance_sq: top.dist_sq,
                        distance: top.dist_sq.sqrt(),
                    });
                    if results.len() >= k {
                        break;
                    }
                }
            } else {
                match &self.nodes[top.node_idx].kind {
                    NodeKind::Leaf(entries) => {
                        for (ei, entry) in entries.iter().enumerate() {
                            heap.push(KnnQueueItem {
                                dist_sq: entry.bounds.min_distance_sq_to_aabb(target),
                                is_leaf_entry: true,
                                node_idx: top.node_idx,
                                entry_idx: ei,
                            });
                        }
                    }
                    NodeKind::Internal(children) => {
                        for child in children {
                            heap.push(KnnQueueItem {
                                dist_sq: child.bounds.min_distance_sq_to_aabb(target),
                                is_leaf_entry: false,
                                node_idx: child.node_idx,
                                entry_idx: 0,
                            });
                        }
                    }
                }
            }
        }
        results
    }

    /// Raycast against all indexed bounding boxes up to `max_t`, returning all hits ordered by
    /// ascending entry parameter `t_enter`.
    pub fn raycast(&self, ray: Ray2D, max_t: f64) -> Vec<RaycastHit<&RTreeEntry<T>>> {
        let Some(root_idx) = self.root else {
            return Vec::new();
        };
        let root = &self.nodes[root_idx];
        if !root.alive {
            return Vec::new();
        }
        let Some((root_enter, root_exit)) = ray.intersect_aabb(root.bounds, max_t) else {
            return Vec::new();
        };

        let mut heap: BinaryHeap<RayQueueItem> = BinaryHeap::with_capacity(32);
        heap.push(RayQueueItem {
            t_enter: root_enter,
            t_exit: root_exit,
            is_leaf_entry: false,
            node_idx: root_idx,
            entry_idx: 0,
        });

        let mut hits: Vec<RaycastHit<&RTreeEntry<T>>> = Vec::new();
        while let Some(top) = heap.pop() {
            if top.is_leaf_entry {
                if let NodeKind::Leaf(entries) = &self.nodes[top.node_idx].kind {
                    let entry = &entries[top.entry_idx];
                    hits.push(RaycastHit {
                        item: entry,
                        t_enter: top.t_enter,
                        t_exit: top.t_exit,
                        hit_point: ray.point_at(top.t_enter),
                    });
                }
            } else {
                match &self.nodes[top.node_idx].kind {
                    NodeKind::Leaf(entries) => {
                        for (ei, entry) in entries.iter().enumerate() {
                            if let Some((t_en, t_ex)) = ray.intersect_aabb(entry.bounds, max_t) {
                                heap.push(RayQueueItem {
                                    t_enter: t_en,
                                    t_exit: t_ex,
                                    is_leaf_entry: true,
                                    node_idx: top.node_idx,
                                    entry_idx: ei,
                                });
                            }
                        }
                    }
                    NodeKind::Internal(children) => {
                        for child in children {
                            if let Some((t_en, t_ex)) = ray.intersect_aabb(child.bounds, max_t) {
                                heap.push(RayQueueItem {
                                    t_enter: t_en,
                                    t_exit: t_ex,
                                    is_leaf_entry: false,
                                    node_idx: child.node_idx,
                                    entry_idx: 0,
                                });
                            }
                        }
                    }
                }
            }
        }
        hits
    }

    /// Fast closest-hit raycast returning only the earliest entry intersected along `ray`.
    pub fn raycast_first(&self, ray: Ray2D, max_t: f64) -> Option<RaycastHit<&RTreeEntry<T>>> {
        let root_idx = self.root?;
        let root = &self.nodes[root_idx];
        if !root.alive {
            return None;
        }
        let (root_enter, root_exit) = ray.intersect_aabb(root.bounds, max_t)?;

        let mut heap: BinaryHeap<RayQueueItem> = BinaryHeap::with_capacity(32);
        heap.push(RayQueueItem {
            t_enter: root_enter,
            t_exit: root_exit,
            is_leaf_entry: false,
            node_idx: root_idx,
            entry_idx: 0,
        });

        while let Some(top) = heap.pop() {
            if top.is_leaf_entry {
                if let NodeKind::Leaf(entries) = &self.nodes[top.node_idx].kind {
                    let entry = &entries[top.entry_idx];
                    return Some(RaycastHit {
                        item: entry,
                        t_enter: top.t_enter,
                        t_exit: top.t_exit,
                        hit_point: ray.point_at(top.t_enter),
                    });
                }
            } else {
                match &self.nodes[top.node_idx].kind {
                    NodeKind::Leaf(entries) => {
                        for (ei, entry) in entries.iter().enumerate() {
                            if let Some((t_en, t_ex)) = ray.intersect_aabb(entry.bounds, max_t) {
                                heap.push(RayQueueItem {
                                    t_enter: t_en,
                                    t_exit: t_ex,
                                    is_leaf_entry: true,
                                    node_idx: top.node_idx,
                                    entry_idx: ei,
                                });
                            }
                        }
                    }
                    NodeKind::Internal(children) => {
                        for child in children {
                            if let Some((t_en, t_ex)) = ray.intersect_aabb(child.bounds, max_t) {
                                heap.push(RayQueueItem {
                                    t_enter: t_en,
                                    t_exit: t_ex,
                                    is_leaf_entry: false,
                                    node_idx: child.node_idx,
                                    entry_idx: 0,
                                });
                            }
                        }
                    }
                }
            }
        }
        None
    }

    /// Dual-tree self-join returning every unordered pair of entries whose bounding boxes
    /// intersect (strict overlap when `strict_eps > 0.0`, inclusive when `strict_eps == 0.0`).
    pub fn find_overlapping_pairs(&self, strict_eps: f64) -> Vec<(&RTreeEntry<T>, &RTreeEntry<T>)> {
        let Some(root_idx) = self.root else {
            return Vec::new();
        };
        if !self.nodes[root_idx].alive {
            return Vec::new();
        }
        let mut pairs = Vec::new();
        self.join_same_node(root_idx, strict_eps, &mut pairs);
        pairs
    }

    fn join_same_node<'a>(
        &'a self,
        node_idx: usize,
        strict_eps: f64,
        out: &mut Vec<(&'a RTreeEntry<T>, &'a RTreeEntry<T>)>,
    ) {
        let use_packed = self.config.enable_packed_filter;
        match &self.nodes[node_idx].kind {
            NodeKind::Leaf(entries) => {
                for (i, a) in entries.iter().enumerate() {
                    for b in entries.iter().skip(i + 1) {
                        if use_packed && !a.packed.intersects(b.packed) {
                            continue;
                        }
                        let hit = if strict_eps > 0.0 {
                            a.bounds.overlaps_strict(b.bounds, strict_eps)
                        } else {
                            a.bounds.intersects(b.bounds)
                        };
                        if hit {
                            out.push((a, b));
                        }
                    }
                }
            }
            NodeKind::Internal(children) => {
                for (i, ca) in children.iter().enumerate() {
                    self.join_same_node(ca.node_idx, strict_eps, out);
                    for cb in children.iter().skip(i + 1) {
                        if use_packed && !ca.packed.intersects(cb.packed) {
                            continue;
                        }
                        if ca.bounds.intersects(cb.bounds) {
                            self.join_distinct_nodes(ca.node_idx, cb.node_idx, strict_eps, out);
                        }
                    }
                }
            }
        }
    }

    fn join_distinct_nodes<'a>(
        &'a self,
        a_idx: usize,
        b_idx: usize,
        strict_eps: f64,
        out: &mut Vec<(&'a RTreeEntry<T>, &'a RTreeEntry<T>)>,
    ) {
        let use_packed = self.config.enable_packed_filter;
        let node_a = &self.nodes[a_idx];
        let node_b = &self.nodes[b_idx];
        if use_packed && !node_a.packed.intersects(node_b.packed) {
            return;
        }
        if !node_a.bounds.intersects(node_b.bounds) {
            return;
        }

        match (&node_a.kind, &node_b.kind) {
            (NodeKind::Leaf(ea), NodeKind::Leaf(eb)) => {
                for a in ea {
                    for b in eb {
                        if use_packed && !a.packed.intersects(b.packed) {
                            continue;
                        }
                        let hit = if strict_eps > 0.0 {
                            a.bounds.overlaps_strict(b.bounds, strict_eps)
                        } else {
                            a.bounds.intersects(b.bounds)
                        };
                        if hit {
                            out.push((a, b));
                        }
                    }
                }
            }
            (NodeKind::Internal(ca), NodeKind::Internal(cb)) => {
                for sa in ca {
                    for sb in cb {
                        if use_packed && !sa.packed.intersects(sb.packed) {
                            continue;
                        }
                        if sa.bounds.intersects(sb.bounds) {
                            self.join_distinct_nodes(sa.node_idx, sb.node_idx, strict_eps, out);
                        }
                    }
                }
            }
            (NodeKind::Internal(ca), NodeKind::Leaf(_)) => {
                for sa in ca {
                    if use_packed && !sa.packed.intersects(node_b.packed) {
                        continue;
                    }
                    if sa.bounds.intersects(node_b.bounds) {
                        self.join_distinct_nodes(sa.node_idx, b_idx, strict_eps, out);
                    }
                }
            }
            (NodeKind::Leaf(_), NodeKind::Internal(cb)) => {
                for sb in cb {
                    if use_packed && !node_a.packed.intersects(sb.packed) {
                        continue;
                    }
                    if node_a.bounds.intersects(sb.bounds) {
                        self.join_distinct_nodes(a_idx, sb.node_idx, strict_eps, out);
                    }
                }
            }
        }
    }

    /// Collect references to every entry currently stored in the tree.
    pub fn entries(&self) -> Vec<&RTreeEntry<T>> {
        let mut out = Vec::with_capacity(self.len);
        let Some(root_idx) = self.root else {
            return out;
        };
        let mut stack = vec![root_idx];
        while let Some(idx) = stack.pop() {
            let node = &self.nodes[idx];
            if !node.alive {
                continue;
            }
            match &node.kind {
                NodeKind::Leaf(entries) => {
                    for e in entries {
                        out.push(e);
                    }
                }
                NodeKind::Internal(children) => {
                    for c in children {
                        stack.push(c.node_idx);
                    }
                }
            }
        }
        out
    }

    /// Compute structural statistics for profiling and diagnostics.
    pub fn stats(&self) -> RTreeStats {
        let mut live_nodes = 0usize;
        let mut leaf_nodes = 0usize;
        let mut internal_nodes = 0usize;
        let mut dead_slots = 0usize;
        let mut total_leaf_entries = 0usize;

        for node in &self.nodes {
            if !node.alive {
                dead_slots += 1;
                continue;
            }
            live_nodes += 1;
            match &node.kind {
                NodeKind::Leaf(entries) => {
                    leaf_nodes += 1;
                    total_leaf_entries += entries.len();
                }
                NodeKind::Internal(_) => {
                    internal_nodes += 1;
                }
            }
        }

        let avg_leaf_fill = if leaf_nodes > 0 {
            total_leaf_entries as f64 / leaf_nodes as f64
        } else {
            0.0
        };

        RTreeStats {
            item_count: self.len,
            live_nodes,
            leaf_nodes,
            internal_nodes,
            dead_slots,
            tree_height: self.depth(),
            avg_leaf_fill,
            root_bounds: self.root_bounds(),
        }
    }

    /// Verify all R-Tree structural and bounding-box invariants.
    ///
    /// Returns `Ok(())` when every parent strictly encloses every child's exact & packed bounds,
    /// heights decrease monotonically by 1 per level, fanouts stay within `max_entries`, and the
    /// total reachable leaf entry count equals `self.len()`.
    pub fn validate_invariants(&self) -> Result<(), String> {
        let Some(root_idx) = self.root else {
            if self.len != 0 {
                return Err(format!("root is None but len is {}", self.len));
            }
            return Ok(());
        };
        if root_idx >= self.nodes.len() || !self.nodes[root_idx].alive {
            return Err("root index is invalid or dead".to_string());
        }

        let mut counted = 0usize;
        self.validate_subtree(root_idx, true, &mut counted)?;
        if counted != self.len {
            return Err(format!(
                "entry count mismatch: reachable={counted}, tracked={}",
                self.len
            ));
        }
        Ok(())
    }

    fn validate_subtree(
        &self,
        node_idx: usize,
        is_root: bool,
        counted: &mut usize,
    ) -> Result<(), String> {
        let node = &self.nodes[node_idx];
        if !node.alive {
            return Err(format!("reachable node {node_idx} marked dead"));
        }
        let count = node.entry_count();
        if count > self.config.max_entries {
            return Err(format!(
                "node {node_idx} exceeds max_entries ({count} > {})",
                self.config.max_entries
            ));
        }
        if !is_root && count == 0 {
            return Err(format!("non-root node {node_idx} is empty"));
        }

        match &node.kind {
            NodeKind::Leaf(entries) => {
                if node.height != 0 {
                    return Err(format!(
                        "leaf node {node_idx} has non-zero height {}",
                        node.height
                    ));
                }
                for (i, e) in entries.iter().enumerate() {
                    if !node.bounds.contains_aabb(e.bounds) {
                        return Err(format!("leaf {node_idx} bounds do not enclose entry {i}"));
                    }
                    if !node.packed.contains(e.packed) {
                        return Err(format!(
                            "leaf {node_idx} packed bounds do not enclose entry {i}"
                        ));
                    }
                }
                *counted += entries.len();
            }
            NodeKind::Internal(children) => {
                if node.height == 0 {
                    return Err(format!("internal node {node_idx} has height 0"));
                }
                for (i, slot) in children.iter().enumerate() {
                    let child = &self.nodes[slot.node_idx];
                    if child.height + 1 != node.height {
                        return Err(format!(
                            "internal node {node_idx} (h={}) has child {} with h={}",
                            node.height, slot.node_idx, child.height
                        ));
                    }
                    if !node.bounds.contains_aabb(slot.bounds) {
                        return Err(format!(
                            "internal node {node_idx} bounds do not enclose child slot {i}"
                        ));
                    }
                    if !slot.bounds.contains_aabb(child.bounds) {
                        return Err(format!(
                            "child slot {i} in node {node_idx} is out of sync with child bounds"
                        ));
                    }
                    if !node.packed.contains(slot.packed) {
                        return Err(format!(
                            "internal node {node_idx} packed bounds do not enclose child slot {i}"
                        ));
                    }
                    self.validate_subtree(slot.node_idx, false, counted)?;
                }
            }
        }
        Ok(())
    }
}

/// Guttman quadratic `PickSeeds`: select the pair `(i, j)` maximizing wasted dead-space area
/// `area(union(i, j)) - area(i) - area(j)`.
fn pick_quadratic_seeds(boxes: &[Aabb2D]) -> (usize, usize) {
    let n = boxes.len();
    if n < 2 {
        return (0, 0);
    }
    let mut best_i = 0usize;
    let mut best_j = 1usize;
    let mut max_waste = f64::NEG_INFINITY;

    for i in 0..n {
        let bi = boxes[i];
        let area_i = bi.area();
        for (j, &bj) in boxes.iter().enumerate().skip(i + 1) {
            let waste = bi.union(bj).area() - area_i - bj.area();
            if waste > max_waste {
                max_waste = waste;
                best_i = i;
                best_j = j;
            }
        }
    }
    (best_i, best_j)
}

/// Guttman quadratic `PickNext` for leaf entries: choose the entry with maximum preference
/// difference `|enlargement(group_a) - enlargement(group_b)|`.
fn pick_quadratic_next_leaf<T>(entries: &[RTreeEntry<T>], box_a: Aabb2D, box_b: Aabb2D) -> usize {
    let mut best_pos = 0usize;
    let mut max_diff = f64::NEG_INFINITY;
    for (pos, entry) in entries.iter().enumerate() {
        let d_a = box_a.enlargement_for(entry.bounds);
        let d_b = box_b.enlargement_for(entry.bounds);
        let diff = (d_a - d_b).abs();
        if diff > max_diff {
            max_diff = diff;
            best_pos = pos;
        }
    }
    best_pos
}

/// Guttman quadratic `PickNext` for internal child slots.
fn pick_quadratic_next_slots(slots: &[ChildSlot], box_a: Aabb2D, box_b: Aabb2D) -> usize {
    let mut best_pos = 0usize;
    let mut max_diff = f64::NEG_INFINITY;
    for (pos, slot) in slots.iter().enumerate() {
        let d_a = box_a.enlargement_for(slot.bounds);
        let d_b = box_b.enlargement_for(slot.bounds);
        let diff = (d_a - d_b).abs();
        if diff > max_diff {
            max_diff = diff;
            best_pos = pos;
        }
    }
    best_pos
}
