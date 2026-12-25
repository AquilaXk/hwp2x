//! Exact Analytical Signed Distance Field (SDF), Pseudo-SDF (PSDF),
//! Multi-Channel Signed Distance Field (MSDF), and MTSDF Glyph Generator
//! with Skyline-Packed RGBA8 Atlas Tile Writer.
//!
//! ## Mathematical Foundations
//!
//! 1. **Signed Distance Convention**:
//!    - Positive (`> 0.0`): inside filled glyph ink (`> 127` in RGBA8).
//!    - Zero (`0.0`): exact outline boundary (`128` in RGBA8).
//!    - Negative (`< 0.0`): outside filled glyph ink (`< 128` in RGBA8).
//!    - Encoding: `byte = round(((0.5 + d / spread_px).clamp(0.0, 1.0)) * 255.0)`.
//! 2. **Exact Quadratic Bezier Distance Solver**:
//!    Minimizes `|B(t) - q|^2` analytically by solving the depressed cubic
//!    `a*t^3 + b*t^2 + c*t + d = 0` via Cardano's formula (1 real root) and
//!    Vieta's trigonometric closed form (3 real roots), followed by Newton-Raphson
//!    refinement to full `f64` precision.
//! 3. **Corner-Angle Edge Coloring (`R`/`G`/`B`)**:
//!    Detects sharp corners where incoming/outgoing unit tangents turn by more than
//!    `corner_angle_threshold_rad`, assigns channel bitmasks (`YELLOW`, `CYAN`,
//!    `MAGENTA`, `WHITE`) so adjacent corner edges share exactly one channel, and
//!    converts each channel's closest edge to pseudo-distance so `median(r, g, b)`
//!    reconstructs razor-sharp corners under arbitrary magnification.
//! 4. **Packed RGBA8 Atlas Tile Writer**:
//!    [`SdfAtlasPacker`] packs multiple [`SdfFieldOutput`] glyph tiles into a single
//!    deterministic RGBA8 texture atlas with configurable gutter spacing and normalized
//!    UV coordinates.

use std::f64::consts::PI;

use super::{GlyphOutline, OutlineSegment, Point2D, SdfFieldOutput, SdfMode, WindingDirection};

// ============================================================================
// 1. Channel Color Bitmask & Signed Distance Primitives
// ============================================================================

/// RGB channel bitmask assigned to each outline segment for MSDF generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct EdgeColor(pub u8);

impl EdgeColor {
    pub const BLACK: Self = Self(0);
    pub const RED: Self = Self(1);
    pub const GREEN: Self = Self(2);
    pub const YELLOW: Self = Self(3); // RED | GREEN
    pub const BLUE: Self = Self(4);
    pub const MAGENTA: Self = Self(5); // RED | BLUE
    pub const CYAN: Self = Self(6); // GREEN | BLUE
    pub const WHITE: Self = Self(7); // RED | GREEN | BLUE

    #[inline]
    pub const fn has_red(self) -> bool {
        (self.0 & Self::RED.0) != 0
    }

    #[inline]
    pub const fn has_green(self) -> bool {
        (self.0 & Self::GREEN.0) != 0
    }

    #[inline]
    pub const fn has_blue(self) -> bool {
        (self.0 & Self::BLUE.0) != 0
    }

    #[inline]
    pub const fn contains(self, channel: Self) -> bool {
        (self.0 & channel.0) == channel.0
    }

    #[inline]
    pub const fn bit_count(self) -> u32 {
        self.0.count_ones()
    }
}

/// Analytical signed distance paired with an orthogonality tie-breaker.
///
/// When two edges share an endpoint at equal distance `|d1| == |d2|`, the edge
/// with the larger orthogonality `dot = |cross(unit_tangent, unit_delta)|` wins.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SignedDistance {
    pub distance: f64,
    pub dot: f64,
}

impl SignedDistance {
    /// Sentinel value representing infinitely far exterior distance.
    pub const INFINITE: Self = Self {
        distance: -1.0e30,
        dot: 0.0,
    };

    #[inline]
    pub const fn new(distance: f64, dot: f64) -> Self {
        Self { distance, dot }
    }

    /// Returns `true` if `self` is closer (smaller `|distance|`, breaking ties by larger `dot`) than `other`.
    #[inline]
    pub fn is_closer_than(self, other: Self) -> bool {
        let a = self.distance.abs();
        let b = other.distance.abs();
        if (a - b).abs() > 1e-11 {
            a < b
        } else {
            self.dot > other.dot
        }
    }
}

/// Segment annotated with its MSDF RGB edge color and topology indices.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColoredSegment {
    pub segment: OutlineSegment,
    pub color: EdgeColor,
    pub contour_index: usize,
    pub edge_index: usize,
}

/// Single normalized contour whose segments have been edge-colored for MSDF.
#[derive(Debug, Clone, PartialEq)]
pub struct ColoredContour {
    pub segments: Vec<ColoredSegment>,
    pub winding: WindingDirection,
    pub corner_indices: Vec<usize>,
}

/// Post-generation MSDF artifact correction policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MsdfErrorCorrectionMode {
    /// Do not alter raw multi-channel distances.
    Disabled,
    /// Detect bilateral channel clashes across adjacent texels while protecting sharp corners.
    #[default]
    EdgePriority,
    /// Correct any adjacent-texel multi-channel clash unconditionally.
    Indiscriminate,
}

/// Configuration for analytical SDF/PSDF/MSDF/MTSDF field generation.
#[derive(Debug, Clone, PartialEq)]
pub struct MsdfGeneratorConfig {
    pub mode: SdfMode,
    /// Total signed distance range mapped to `[0.0, 1.0]` in outline units.
    pub spread_px: f64,
    /// Border padding in texels around the glyph's bounding box.
    pub padding_px: u32,
    /// Turning angle threshold in radians above which a vertex is marked as a sharp corner.
    pub corner_angle_threshold_rad: f64,
    /// MSDF bilateral clash error-correction mode.
    pub error_correction: MsdfErrorCorrectionMode,
    /// Deterministic seed controlling initial corner edge-color permutation.
    pub edge_coloring_seed: u64,
    /// Enable multi-contour overlap-safe distance combination (handles holes and disjoint strokes).
    pub overlap_support: bool,
}

impl Default for MsdfGeneratorConfig {
    fn default() -> Self {
        Self {
            mode: SdfMode::Msdf,
            spread_px: 4.0,
            padding_px: 2,
            corner_angle_threshold_rad: 0.25,
            error_correction: MsdfErrorCorrectionMode::EdgePriority,
            edge_coloring_seed: 0,
            overlap_support: true,
        }
    }
}

/// Median of three floating-point channel values (`median(r, g, b)`).
#[inline]
pub fn median3(a: f64, b: f64, c: f64) -> f64 {
    a.min(b).max(a.max(b).min(c))
}

/// Non-zero sign helper: returns `+1.0` for `>= 0.0` and `-1.0` for `< 0.0`.
#[inline]
fn non_zero_sign(v: f64) -> f64 {
    if v >= 0.0 { 1.0 } else { -1.0 }
}

// ============================================================================
// 2. Exact Cardano / Trigonometric Depressed Cubic Solver
// ============================================================================

/// Solve the real roots of `a*t^3 + b*t^2 + c*t + d = 0` in closed form.
///
/// Uses Cardano's formula when discriminant `Delta > 0` (1 real root) and
/// Vieta's trigonometric closed form when `Delta <= 0` (3 real roots),
/// falling back cleanly to exact quadratic and linear equations when `|a| < 1e-12`,
/// followed by 2 Newton-Raphson polish iterations per root for full `f64` accuracy.
///
/// Returns `(roots, count)` where `roots[..count]` holds the real solutions.
pub fn solve_cubic_real(a: f64, b: f64, c: f64, d: f64) -> ([f64; 3], usize) {
    // Handle degenerate cubic -> quadratic or linear.
    if a.abs() < 1e-12 {
        return solve_quadratic_real(b, c, d);
    }

    let inv_a = 1.0 / a;
    let b1 = b * inv_a;
    let c1 = c * inv_a;
    let d1 = d * inv_a;

    // Depress via `t = u - b1 / 3` -> `u^3 + p*u + q = 0`.
    let b1_sq = b1 * b1;
    let p = c1 - b1_sq / 3.0;
    let q = (2.0 * b1_sq * b1) / 27.0 - (b1 * c1) / 3.0 + d1;
    let shift = b1 / 3.0;

    let half_q = 0.5 * q;
    let third_p = p / 3.0;
    let disc = half_q * half_q + third_p * third_p * third_p;

    let mut roots = [0.0f64; 3];

    let count = if disc > 1e-14 {
        // Cardano: single real root.
        let sqrt_disc = disc.sqrt();
        let u = (-half_q + sqrt_disc).cbrt() + (-half_q - sqrt_disc).cbrt();
        roots[0] = u - shift;
        1
    } else if p.abs() < 1e-14 {
        // Triple root `u^3 + q = 0`.
        roots[0] = (-q).cbrt() - shift;
        1
    } else if disc >= -1e-14 {
        // Repeated real root case (`disc ≈ 0`, `p < 0`).
        let u1 = (-half_q).cbrt();
        roots[0] = 2.0 * u1 - shift;
        roots[1] = -u1 - shift;
        2
    } else {
        // Vieta's trigonometric closed form: 3 distinct real roots (`p < 0`).
        let r = (-third_p).sqrt();
        let denom = r * r * r;
        let cos_arg = if denom > 1e-18 {
            (-half_q / denom).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let theta = cos_arg.acos() / 3.0;
        let two_r = 2.0 * r;
        let two_pi_over_3 = (2.0 * PI) / 3.0;
        roots[0] = two_r * theta.cos() - shift;
        roots[1] = two_r * (theta - two_pi_over_3).cos() - shift;
        roots[2] = two_r * (theta - 2.0 * two_pi_over_3).cos() - shift;
        3
    };

    // Polish each root with 2 Newton-Raphson iterations on the original polynomial.
    for root in &mut roots[..count] {
        let mut t = *root;
        for _ in 0..2 {
            let f = ((a * t + b) * t + c) * t + d;
            let df = (3.0 * a * t + 2.0 * b) * t + c;
            if df.abs() > 1e-15 {
                let step = f / df;
                t -= step;
                if step.abs() < 1e-15 {
                    break;
                }
            } else {
                break;
            }
        }
        if t.is_finite() {
            *root = t;
        }
    }

    (roots, count)
}

/// Exact quadratic/linear real root solver fallback for `b*t^2 + c*t + d = 0`.
fn solve_quadratic_real(b: f64, c: f64, d: f64) -> ([f64; 3], usize) {
    if b.abs() < 1e-12 {
        if c.abs() < 1e-12 {
            return ([0.0; 3], 0);
        }
        return ([-d / c, 0.0, 0.0], 1);
    }
    let disc = c * c - 4.0 * b * d;
    if disc < -1e-14 {
        ([0.0; 3], 0)
    } else if disc <= 1e-14 {
        ([-c / (2.0 * b), 0.0, 0.0], 1)
    } else {
        let s = disc.sqrt();
        // Citardauq numerically stable formulation avoids cancellation.
        let q = -0.5 * (c + non_zero_sign(c) * s);
        let r0 = if q.abs() > 1e-15 {
            q / b
        } else {
            (-c + s) / (2.0 * b)
        };
        let r1 = if q.abs() > 1e-15 {
            d / q
        } else {
            (-c - s) / (2.0 * b)
        };
        ([r0, r1, 0.0], 2)
    }
}

// ============================================================================
// 3. Exact Analytical Primitive Signed Distances & Pseudo-Distance
// ============================================================================

/// Exact analytical signed distance from query point `q` to line segment `p0 -> p1`.
///
/// Sign convention (CCW exterior contour): `cross(p1 - p0, q - p0) > 0` yields positive (inside).
/// Returns `(SignedDistance, closest_t)` where `closest_t` is the unclamped projection parameter
/// (used when converting endpoint hits to pseudo-distance).
pub fn signed_distance_line(p0: Point2D, p1: Point2D, q: Point2D) -> (SignedDistance, f64) {
    let ab = p1.sub(p0);
    let aq = q.sub(p0);
    let ab_len_sq = ab.len_sq();
    if ab_len_sq <= 1e-18 {
        return (SignedDistance::new(-aq.len(), 0.0), 0.0);
    }

    let param = aq.dot(ab) / ab_len_sq;
    let clamped_t = param.clamp(0.0, 1.0);
    let closest = p0.add(ab.scale(clamped_t));
    let delta = q.sub(closest);
    let dist = delta.len();

    // Sign from 2D cross product `ab × aq`: positive on left side of directed edge.
    let sign = non_zero_sign(ab.cross(aq));

    // Orthogonality dot for endpoint tie-breaking: `|cross(unit(ab), unit(delta))|`.
    let ortho_dot = if dist > 1e-12 {
        (ab.normalized().cross(delta.normalized())).abs()
    } else {
        1.0
    };

    (SignedDistance::new(sign * dist, ortho_dot), param)
}

/// Exact analytical signed distance from query point `q` to quadratic Bezier `(p0, p1, p2)`.
///
/// Solves `(B(t) - q) · B'(t) = 0` via [`solve_cubic_real`], checks all real roots in `(0, 1)`
/// plus both endpoints `t = 0` and `t = 1`, and computes exact sign and orthogonality tie-breaker.
pub fn signed_distance_quad_bezier(
    p0: Point2D,
    p1: Point2D,
    p2: Point2D,
    q: Point2D,
) -> (SignedDistance, f64) {
    let v1 = p1.sub(p0);
    let v2 = p2.sub(p1.scale(2.0)).add(p0);

    // Degenerate straight quadratic -> exact line segment.
    if v2.len_sq() < 1e-16 {
        return signed_distance_line(p0, p2, q);
    }

    let p = p0.sub(q);
    let a = v2.dot(v2);
    let b = 3.0 * v1.dot(v2);
    let c = 2.0 * v1.dot(v1) + p.dot(v2);
    let d = p.dot(v1);

    let (roots, root_count) = solve_cubic_real(a, b, c, d);

    // Start with endpoints t = 0 and t = 1.
    let d0_vec = q.sub(p0);
    let d1_vec = q.sub(p2);
    let mut best_t = 0.0;
    let mut best_dist = d0_vec.len();
    let tan0 = {
        let t0 = p1.sub(p0);
        if t0.len_sq() > 1e-18 { t0 } else { p2.sub(p0) }
    };
    let mut best_sign = non_zero_sign(tan0.cross(d0_vec));
    let mut best_vec = d0_vec;
    let mut best_tan = tan0;

    let dist1 = d1_vec.len();
    if dist1 < best_dist {
        let tan1 = {
            let t1 = p2.sub(p1);
            if t1.len_sq() > 1e-18 { t1 } else { p2.sub(p0) }
        };
        best_t = 1.0;
        best_dist = dist1;
        best_sign = non_zero_sign(tan1.cross(d1_vec));
        best_vec = d1_vec;
        best_tan = tan1;
    }

    // Evaluate interior real roots in (0, 1).
    for &t in &roots[..root_count] {
        if t > 0.0 && t < 1.0 {
            let pt = p0.add(v1.scale(2.0 * t)).add(v2.scale(t * t));
            let delta = q.sub(pt);
            let dist = delta.len();
            if dist < best_dist {
                let tan = v1.add(v2.scale(t)).scale(2.0);
                best_t = t;
                best_dist = dist;
                best_sign = non_zero_sign(tan.cross(delta));
                best_vec = delta;
                best_tan = tan;
            }
        }
    }

    // Compute unclamped projection parameter at endpoints for pseudo-distance conversion.
    let out_param = if best_t <= 0.0 {
        let len_sq = tan0.len_sq();
        if len_sq > 1e-18 {
            d0_vec.dot(tan0) / len_sq
        } else {
            0.0
        }
    } else if best_t >= 1.0 {
        let tan1 = {
            let t1 = p2.sub(p1);
            if t1.len_sq() > 1e-18 { t1 } else { p2.sub(p0) }
        };
        let len_sq = tan1.len_sq();
        if len_sq > 1e-18 {
            1.0 + d1_vec.dot(tan1) / len_sq
        } else {
            1.0
        }
    } else {
        best_t
    };

    let ortho_dot = if best_dist > 1e-12 && best_tan.len_sq() > 1e-18 {
        best_tan.normalized().cross(best_vec.normalized()).abs()
    } else {
        1.0
    };

    (
        SignedDistance::new(best_sign * best_dist, ortho_dot),
        out_param,
    )
}

/// Exact analytical/Newton-refined signed distance from query point `q` to cubic Bezier `(p0, p1, p2, p3)`.
pub fn signed_distance_cubic_bezier(
    p0: Point2D,
    p1: Point2D,
    p2: Point2D,
    p3: Point2D,
    q: Point2D,
) -> (SignedDistance, f64) {
    let seg = OutlineSegment::Cubic { p0, p1, p2, p3 };

    // Multi-start Newton-Raphson from 8 evenly spaced seeds guarantees global minimum convergence.
    const SEEDS: usize = 8;
    let mut best_t = 0.0;
    let mut best_dist = q.dist(p0);
    let mut best_tan = seg.start_direction();
    let mut best_vec = q.sub(p0);

    let d_end = q.dist(p3);
    if d_end < best_dist {
        best_t = 1.0;
        best_dist = d_end;
        best_tan = seg.end_direction();
        best_vec = q.sub(p3);
    }

    // Second derivative coefficients: B''(t) = 6*((1-t)*(p2 - 2*p1 + p0) + t*(p3 - 2*p2 + p1)).
    let dd0 = p2.sub(p1.scale(2.0)).add(p0);
    let dd1 = p3.sub(p2.scale(2.0)).add(p1);

    for s in 0..=SEEDS {
        let mut t = (s as f64) / (SEEDS as f64);
        for _ in 0..6 {
            let pt = seg.eval(t);
            let diff = pt.sub(q);
            let d1 = seg.deriv(t);
            let d2 = dd0.scale(1.0 - t).add(dd1.scale(t)).scale(6.0);
            let f = diff.dot(d1);
            let df = d1.dot(d1) + diff.dot(d2);
            if df.abs() < 1e-14 {
                break;
            }
            let next_t = (t - f / df).clamp(0.0, 1.0);
            let step = (next_t - t).abs();
            t = next_t;
            if step < 1e-12 {
                break;
            }
        }
        let pt = seg.eval(t);
        let delta = q.sub(pt);
        let dist = delta.len();
        if dist < best_dist {
            best_t = t;
            best_dist = dist;
            best_vec = delta;
            let raw_tan = seg.deriv(t);
            best_tan = if raw_tan.len_sq() > 1e-18 {
                raw_tan
            } else if t < 0.5 {
                seg.start_direction()
            } else {
                seg.end_direction()
            };
        }
    }

    let sign = non_zero_sign(best_tan.cross(best_vec));
    let ortho_dot = if best_dist > 1e-12 && best_tan.len_sq() > 1e-18 {
        best_tan.normalized().cross(best_vec.normalized()).abs()
    } else {
        1.0
    };

    let out_param = if best_t <= 1e-9 {
        let dir = seg.start_direction();
        q.sub(p0).dot(dir)
    } else if best_t >= 1.0 - 1e-9 {
        let dir = seg.end_direction();
        1.0 + q.sub(p3).dot(dir)
    } else {
        best_t
    };

    (SignedDistance::new(sign * best_dist, ortho_dot), out_param)
}

/// Dispatch signed distance evaluation for any [`OutlineSegment`].
#[inline]
pub fn signed_distance_segment(seg: &OutlineSegment, q: Point2D) -> (SignedDistance, f64) {
    match *seg {
        OutlineSegment::Line { p0, p1 } => signed_distance_line(p0, p1, q),
        OutlineSegment::Quad { p0, p1, p2 } => signed_distance_quad_bezier(p0, p1, p2, q),
        OutlineSegment::Cubic { p0, p1, p2, p3 } => signed_distance_cubic_bezier(p0, p1, p2, p3, q),
    }
}

/// Convert a segment's true Euclidean [`SignedDistance`] at parameter `param` into its
/// **pseudo-distance** (perpendicular signed distance to the infinite tangent extension
/// when `param < 0` or `param > 1`). Preserves sharp corners under MSDF `median(r, g, b)`.
pub fn to_pseudo_distance(
    seg: &OutlineSegment,
    q: Point2D,
    true_dist: SignedDistance,
    param: f64,
) -> f64 {
    if param < 0.0 {
        let dir = seg.start_direction();
        let aq = q.sub(seg.start());
        let ts = aq.dot(dir);
        if ts < 0.0 {
            let pd = dir.cross(aq);
            if pd.abs() <= true_dist.distance.abs() {
                return pd;
            }
        }
    } else if param > 1.0 {
        let dir = seg.end_direction();
        let bq = q.sub(seg.end());
        let ts = bq.dot(dir);
        if ts > 0.0 {
            let pd = dir.cross(bq);
            if pd.abs() <= true_dist.distance.abs() {
                return pd;
            }
        }
    }
    true_dist.distance
}

// ============================================================================
// 4. Corner-Angle Edge Coloring (Chlumsky Simple Coloring)
// ============================================================================

/// Returns `true` if the vertex connecting incoming tangent `t_in` and outgoing tangent `t_out`
/// turns by at least `angle_threshold_rad` (or reverses direction).
#[inline]
pub fn is_sharp_corner(t_in: Point2D, t_out: Point2D, angle_threshold_rad: f64) -> bool {
    let dot = t_in.dot(t_out);
    let cross = t_in.cross(t_out).abs();
    let turn_angle = cross.atan2(dot);
    turn_angle >= angle_threshold_rad
}

/// Deterministic next color chooser cycling among `CYAN`, `MAGENTA`, and `YELLOW` so adjacent
/// edges at every corner share exactly one channel and differ in the other two.
fn switch_color(current: EdgeColor, seed: &mut u64, banned: EdgeColor) -> EdgeColor {
    let combined = EdgeColor(current.0 & banned.0);
    if matches!(
        combined,
        EdgeColor::RED | EdgeColor::GREEN | EdgeColor::BLUE
    ) {
        return EdgeColor(combined.0 ^ EdgeColor::WHITE.0);
    }
    if current == EdgeColor::BLACK || current == EdgeColor::WHITE {
        const START_PALETTE: [EdgeColor; 3] =
            [EdgeColor::CYAN, EdgeColor::MAGENTA, EdgeColor::YELLOW];
        let idx = (*seed % 3) as usize;
        *seed /= 3;
        return START_PALETTE[idx];
    }
    // Rotate left or right among {YELLOW(3), MAGENTA(5), CYAN(6)} by shifting bits in 3-bit ring.
    let shift = 1 + ((*seed & 1) as u8);
    *seed >>= 1;
    let shifted = current.0 << shift;
    let wrapped = (shifted | (shifted >> 3)) & EdgeColor::WHITE.0;
    EdgeColor(wrapped)
}

/// Normalize glyph contour winding (ensuring outer contours are CCW and holes are CW in Y-up space),
/// detect all sharp corners, and color every segment across `R`/`G`/`B` channels for MSDF.
pub fn assign_edge_colors(
    outline: &GlyphOutline,
    corner_angle_threshold_rad: f64,
    seed: u64,
) -> Vec<ColoredContour> {
    let total_signed_area: f64 = outline.contours.iter().map(|c| c.signed_area()).sum();
    let flip_all = total_signed_area < 0.0;

    let mut color_seed = seed.wrapping_add(1);
    let mut colored_contours = Vec::with_capacity(outline.contours.len());

    for (contour_index, contour) in outline.contours.iter().enumerate() {
        let mut raw_segs = contour.to_segments();
        if raw_segs.is_empty() {
            continue;
        }
        if flip_all {
            raw_segs.reverse();
            for s in &mut raw_segs {
                *s = s.reversed();
            }
        }

        let area: f64 = raw_segs
            .iter()
            .map(OutlineSegment::signed_area_contribution)
            .sum();
        let winding = if area > 1e-9 {
            WindingDirection::CounterClockwise
        } else if area < -1e-9 {
            WindingDirection::Clockwise
        } else {
            WindingDirection::Degenerate
        };

        // Detect corners between consecutive segments `(prev -> cur)`.
        let m = raw_segs.len();
        let mut corners = Vec::new();
        for i in 0..m {
            let prev = &raw_segs[(i + m - 1) % m];
            let cur = &raw_segs[i];
            if is_sharp_corner(
                prev.end_direction(),
                cur.start_direction(),
                corner_angle_threshold_rad,
            ) {
                corners.push(i);
            }
        }

        let mut colored_segs = Vec::new();
        let mut out_corner_indices = Vec::new();
        if corners.is_empty() {
            // Smooth closed contour (e.g., circle/oval): all segments carry WHITE (R|G|B).
            for (edge_index, seg) in raw_segs.into_iter().enumerate() {
                colored_segs.push(ColoredSegment {
                    segment: seg,
                    color: EdgeColor::WHITE,
                    contour_index,
                    edge_index,
                });
            }
        } else if corners.len() == 1 {
            // Teardrop contour with a single corner: assign 3 distinct colors along the loop,
            // splitting edges if fewer than 3 segments exist so the corner meets 2 distinct colors.
            out_corner_indices.push(0);
            let c0 = corners[0];
            let mut rotated = Vec::with_capacity(m);
            for step in 0..m {
                rotated.push(raw_segs[(c0 + step) % m]);
            }

            let c_start = switch_color(EdgeColor::WHITE, &mut color_seed, EdgeColor::BLACK);
            let c_mid = EdgeColor::WHITE;
            let c_end = switch_color(c_start, &mut color_seed, EdgeColor::BLACK);
            let palette = [c_start, c_mid, c_end];

            if rotated.len() == 1 {
                let parts = rotated[0].split_thirds();
                for (k, part) in parts.into_iter().enumerate() {
                    colored_segs.push(ColoredSegment {
                        segment: part,
                        color: palette[k],
                        contour_index,
                        edge_index: k,
                    });
                }
            } else if rotated.len() == 2 {
                let (a0, a1) = rotated[0].split(0.5);
                let (b0, b1) = rotated[1].split(0.5);
                let pieces = [
                    (a0, palette[0]),
                    (a1, palette[1]),
                    (b0, palette[1]),
                    (b1, palette[2]),
                ];
                for (k, (seg, color)) in pieces.into_iter().enumerate() {
                    colored_segs.push(ColoredSegment {
                        segment: seg,
                        color,
                        contour_index,
                        edge_index: k,
                    });
                }
            } else {
                let count = rotated.len();
                for (i, seg) in rotated.into_iter().enumerate() {
                    let bucket = if i == 0 {
                        0
                    } else if i + 1 == count {
                        2
                    } else {
                        1
                    };
                    colored_segs.push(ColoredSegment {
                        segment: seg,
                        color: palette[bucket],
                        contour_index,
                        edge_index: i,
                    });
                }
            }
        } else {
            // Multiple corners (>= 2): assign distinct alternating colors to each corner-to-corner chain,
            // ensuring the last chain differs from both its predecessor and the first chain.
            let num_corners = corners.len();
            let first_color = switch_color(EdgeColor::WHITE, &mut color_seed, EdgeColor::BLACK);
            let mut cur_color = first_color;
            let mut edge_counter = 0usize;

            for chain_idx in 0..num_corners {
                out_corner_indices.push(colored_segs.len());
                let start_seg = corners[chain_idx];
                let end_seg = corners[(chain_idx + 1) % num_corners];
                let chain_len = if end_seg > start_seg {
                    end_seg - start_seg
                } else {
                    m - start_seg + end_seg
                };

                if chain_idx > 0 {
                    let banned = if chain_idx + 1 == num_corners {
                        first_color
                    } else {
                        EdgeColor::BLACK
                    };
                    cur_color = switch_color(cur_color, &mut color_seed, banned);
                }

                for step in 0..chain_len {
                    let seg = raw_segs[(start_seg + step) % m];
                    colored_segs.push(ColoredSegment {
                        segment: seg,
                        color: cur_color,
                        contour_index,
                        edge_index: edge_counter,
                    });
                    edge_counter += 1;
                }
            }
        }

        colored_contours.push(ColoredContour {
            segments: colored_segs,
            winding,
            corner_indices: out_corner_indices,
        });
    }

    colored_contours
}

// ============================================================================
// 5. Per-Contour & Multi-Contour Distance Evaluation + Error Correction
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct ChannelTracker {
    best_dist: SignedDistance,
    best_param: f64,
    best_seg: Option<OutlineSegment>,
}

impl ChannelTracker {
    const EMPTY: Self = Self {
        best_dist: SignedDistance::INFINITE,
        best_param: 0.0,
        best_seg: None,
    };

    #[inline]
    fn update(&mut self, seg: OutlineSegment, dist: SignedDistance, param: f64) {
        if dist.is_closer_than(self.best_dist) {
            self.best_dist = dist;
            self.best_param = param;
            self.best_seg = Some(seg);
        }
    }

    #[inline]
    fn resolve_pseudo(&self, q: Point2D) -> f64 {
        match self.best_seg {
            Some(ref seg) => to_pseudo_distance(seg, q, self.best_dist, self.best_param),
            None => self.best_dist.distance,
        }
    }

    #[inline]
    fn resolve_true(&self) -> f64 {
        self.best_dist.distance
    }
}

/// Evaluate `[r, g, b, true_sdf]` signed distances at point `q` for a single [`ColoredContour`].
fn evaluate_contour_channels(contour: &ColoredContour, q: Point2D, mode: SdfMode) -> [f64; 4] {
    let mut tr_r = ChannelTracker::EMPTY;
    let mut tr_g = ChannelTracker::EMPTY;
    let mut tr_b = ChannelTracker::EMPTY;
    let mut tr_all = ChannelTracker::EMPTY;

    for cs in &contour.segments {
        let (sd, param) = signed_distance_segment(&cs.segment, q);
        tr_all.update(cs.segment, sd, param);
        if matches!(mode, SdfMode::Msdf | SdfMode::Mtsdf) {
            if cs.color.has_red() {
                tr_r.update(cs.segment, sd, param);
            }
            if cs.color.has_green() {
                tr_g.update(cs.segment, sd, param);
            }
            if cs.color.has_blue() {
                tr_b.update(cs.segment, sd, param);
            }
        }
    }

    let true_sd = tr_all.resolve_true();
    match mode {
        SdfMode::Sdf => [true_sd, true_sd, true_sd, true_sd],
        SdfMode::Psdf => {
            let pd = tr_all.resolve_pseudo(q);
            [pd, pd, pd, true_sd]
        }
        SdfMode::Msdf | SdfMode::Mtsdf => {
            let r = tr_r.resolve_pseudo(q);
            let g = tr_g.resolve_pseudo(q);
            let b = tr_b.resolve_pseudo(q);
            [r, g, b, true_sd]
        }
    }
}

/// Evaluate combined `[r, g, b, true_sdf]` across all colored contours at point `q`.
fn evaluate_glyph_channels(
    contours: &[ColoredContour],
    q: Point2D,
    mode: SdfMode,
    overlap_support: bool,
) -> [f64; 4] {
    if contours.is_empty() {
        return [-1.0e6; 4];
    }

    if contours.len() == 1 || !overlap_support {
        // Single-pass global closest edge across all contours.
        let mut tr_r = ChannelTracker::EMPTY;
        let mut tr_g = ChannelTracker::EMPTY;
        let mut tr_b = ChannelTracker::EMPTY;
        let mut tr_all = ChannelTracker::EMPTY;

        for c in contours {
            for cs in &c.segments {
                let (sd, param) = signed_distance_segment(&cs.segment, q);
                tr_all.update(cs.segment, sd, param);
                if matches!(mode, SdfMode::Msdf | SdfMode::Mtsdf) {
                    if cs.color.has_red() {
                        tr_r.update(cs.segment, sd, param);
                    }
                    if cs.color.has_green() {
                        tr_g.update(cs.segment, sd, param);
                    }
                    if cs.color.has_blue() {
                        tr_b.update(cs.segment, sd, param);
                    }
                }
            }
        }
        let true_sd = tr_all.resolve_true();
        return match mode {
            SdfMode::Sdf => [true_sd, true_sd, true_sd, true_sd],
            SdfMode::Psdf => {
                let pd = tr_all.resolve_pseudo(q);
                [pd, pd, pd, true_sd]
            }
            SdfMode::Msdf | SdfMode::Mtsdf => [
                tr_r.resolve_pseudo(q),
                tr_g.resolve_pseudo(q),
                tr_b.resolve_pseudo(q),
                true_sd,
            ],
        };
    }

    // Overlap-safe multi-contour combiner:
    // - Positive-winding (CCW) contours represent filled ink -> combined by union (`max`).
    // - Negative-winding (CW) contours represent holes -> combined by intersection (`min`).
    let mut has_outer = false;
    let mut outer_acc = [f64::NEG_INFINITY; 4];
    let mut has_hole = false;
    let mut hole_acc = [f64::INFINITY; 4];

    for contour in contours {
        let ch = evaluate_contour_channels(contour, q, mode);
        if contour.winding == WindingDirection::Clockwise {
            has_hole = true;
            for i in 0..4 {
                if ch[i] < hole_acc[i] {
                    hole_acc[i] = ch[i];
                }
            }
        } else {
            has_outer = true;
            for i in 0..4 {
                if ch[i] > outer_acc[i] {
                    outer_acc[i] = ch[i];
                }
            }
        }
    }

    match (has_outer, has_hole) {
        (true, true) => [
            outer_acc[0].min(hole_acc[0]),
            outer_acc[1].min(hole_acc[1]),
            outer_acc[2].min(hole_acc[2]),
            outer_acc[3].min(hole_acc[3]),
        ],
        (true, false) => outer_acc,
        (false, true) => hole_acc,
        (false, false) => [-1.0e6; 4],
    }
}

/// Detect and resolve rare MSDF bilateral channel clashes across adjacent texels where
/// two channels jump steeply in opposite directions across the zero iso-contour.
fn apply_msdf_error_correction(
    raw: &mut [[f64; 4]],
    width: usize,
    height: usize,
    spread_px: f64,
    mode: MsdfErrorCorrectionMode,
) {
    if mode == MsdfErrorCorrectionMode::Disabled || width < 2 || height < 2 {
        return;
    }

    let threshold = 1.001 * spread_px * 0.5;
    let mut clash_flags = vec![false; width * height];

    for y in 0..height {
        for x in 0..width {
            let idx = y * width + x;
            let a = raw[idx];
            let med_a = median3(a[0], a[1], a[2]);

            // Inspect 4-connected neighbors.
            let neighbors = [
                (x > 0).then(|| idx - 1),
                (x + 1 < width).then(|| idx + 1),
                (y > 0).then(|| idx - width),
                (y + 1 < height).then(|| idx + width),
            ];

            let mut clash = false;
            for n_opt in neighbors.into_iter().flatten() {
                let b = raw[n_opt];
                if has_bilateral_clash(a, b, threshold) {
                    if mode == MsdfErrorCorrectionMode::Indiscriminate {
                        clash = true;
                        break;
                    }
                    // EdgePriority: only correct if median disagrees with true SDF sign
                    // or interpolation midpoint flips sign spuriously.
                    let sign_disagrees = (med_a >= 0.0) != (a[3] >= 0.0);
                    if sign_disagrees {
                        clash = true;
                        break;
                    }
                }
            }
            clash_flags[idx] = clash;
        }
    }

    for (idx, &clashed) in clash_flags.iter().enumerate() {
        if clashed {
            let m = median3(raw[idx][0], raw[idx][1], raw[idx][2]);
            raw[idx][0] = m;
            raw[idx][1] = m;
            raw[idx][2] = m;
        }
    }
}

fn has_bilateral_clash(a: [f64; 4], b: [f64; 4], threshold: f64) -> bool {
    let mut pair_clashes = 0usize;
    for (c0, c1) in [(0, 1), (0, 2), (1, 2)] {
        let d0 = (a[c0] - b[c0]).abs();
        let d1 = (a[c1] - b[c1]).abs();
        let opposite_order = (a[c0] - a[c1]) * (b[c0] - b[c1]) < 0.0;
        if opposite_order && d0 > threshold && d1 > threshold {
            pair_clashes += 1;
        }
    }
    pair_clashes >= 1
}

/// Encode a single signed distance into `[0, 255]` (`0.5 + d / spread_px`).
#[inline]
fn quantize_distance_u8(dist: f64, spread_px: f64) -> u8 {
    let norm = (0.5 + dist / spread_px).clamp(0.0, 1.0);
    (norm * 255.0).round() as u8
}

// ============================================================================
// 6. Main Analytical SDF / PSDF / MSDF / MTSDF Generator
// ============================================================================

/// Generate an analytical SDF / PSDF / MSDF / MTSDF field for `outline`.
///
/// The outline is evaluated directly in its current coordinate units (1 texel = 1 unit).
/// Output `rgba8` is laid out top-to-bottom (row 0 = top of glyph bounds + padding).
pub fn generate_glyph_sdf(outline: &GlyphOutline, config: &MsdfGeneratorConfig) -> SdfFieldOutput {
    let bounds = outline.bounds();
    if !bounds.is_valid() || outline.is_empty() {
        return SdfFieldOutput {
            width: 0,
            height: 0,
            mode: config.mode,
            spread_px: config.spread_px,
            origin_x: 0.0,
            origin_y: 0.0,
            rgba8: Vec::new(),
            raw_distances: Vec::new(),
            corner_count: 0,
            edge_count: 0,
        };
    }

    let spread = config.spread_px.max(1e-3);
    let pad = f64::from(config.padding_px).max((0.5 * spread).ceil());
    let origin_x = (bounds.x_min - pad).floor();
    let origin_y = (bounds.y_min - pad).floor();
    let max_x = (bounds.x_max + pad).ceil();
    let max_y = (bounds.y_max + pad).ceil();
    let width = ((max_x - origin_x).max(1.0)) as u32;
    let height = ((max_y - origin_y).max(1.0)) as u32;

    let colored = assign_edge_colors(
        outline,
        config.corner_angle_threshold_rad,
        config.edge_coloring_seed,
    );
    let corner_count: usize = colored.iter().map(|c| c.corner_indices.len()).sum();
    let edge_count: usize = colored.iter().map(|c| c.segments.len()).sum();

    let w = width as usize;
    let h = height as usize;
    let mut raw_distances = vec![[0.0f64; 4]; w * h];

    for row in 0..h {
        // Row 0 corresponds to top edge `origin_y + height`, texel center offset -0.5.
        let y = origin_y + ((h - 1 - row) as f64) + 0.5;
        for col in 0..w {
            let x = origin_x + (col as f64) + 0.5;
            let q = Point2D::new(x, y);
            raw_distances[row * w + col] =
                evaluate_glyph_channels(&colored, q, config.mode, config.overlap_support);
        }
    }

    if matches!(config.mode, SdfMode::Msdf | SdfMode::Mtsdf) {
        apply_msdf_error_correction(&mut raw_distances, w, h, spread, config.error_correction);
    }

    let mut rgba8 = vec![0u8; w * h * 4];
    for (idx, ch) in raw_distances.iter().enumerate() {
        let base = idx * 4;
        rgba8[base] = quantize_distance_u8(ch[0], spread);
        rgba8[base + 1] = quantize_distance_u8(ch[1], spread);
        rgba8[base + 2] = quantize_distance_u8(ch[2], spread);
        rgba8[base + 3] = match config.mode {
            SdfMode::Mtsdf => quantize_distance_u8(ch[3], spread),
            SdfMode::Sdf | SdfMode::Psdf | SdfMode::Msdf => 255,
        };
    }

    SdfFieldOutput {
        width,
        height,
        mode: config.mode,
        spread_px: spread,
        origin_x,
        origin_y,
        rgba8,
        raw_distances,
        corner_count,
        edge_count,
    }
}

// ============================================================================
// 7. MSDF `median(r, g, b)` Reconstruction Verifier
// ============================================================================

/// Diagnostic accuracy report verifying `median(r, g, b)` MSDF reconstruction
/// against exact analytical glyph containment and corner sharpness.
#[derive(Debug, Clone, PartialEq)]
pub struct MsdfReconstructionReport {
    pub checked_pixels: usize,
    pub sign_agreements: usize,
    pub sign_agreement_ratio: f64,
    pub max_median_error: f64,
    pub mean_median_error: f64,
    pub sharp_corners_preserved: usize,
}

/// Verify an [`SdfFieldOutput`] against the analytical ground truth of `outline`:
/// checks interior/exterior sign agreement via `median(r, g, b)`, quantization error
/// against unquantized distance, and corner sharpness preservation under bilinear sampling.
pub fn verify_msdf_reconstruction(
    outline: &GlyphOutline,
    field: &SdfFieldOutput,
) -> MsdfReconstructionReport {
    let w = field.width as usize;
    let h = field.height as usize;
    if w == 0 || h == 0 {
        return MsdfReconstructionReport {
            checked_pixels: 0,
            sign_agreements: 0,
            sign_agreement_ratio: 1.0,
            max_median_error: 0.0,
            mean_median_error: 0.0,
            sharp_corners_preserved: 0,
        };
    }

    let mut checked = 0usize;
    let mut agreements = 0usize;
    let mut max_err = 0.0f64;
    let mut sum_err = 0.0f64;
    let mut err_samples = 0usize;
    let half_spread = 0.5 * field.spread_px;

    for row in 0..h {
        let y = field.origin_y + ((h - 1 - row) as f64) + 0.5;
        for col in 0..w {
            let x = field.origin_x + (col as f64) + 0.5;
            let raw = field.raw_distances[row * w + col];
            let raw_med = match field.mode {
                SdfMode::Sdf | SdfMode::Psdf => raw[0],
                SdfMode::Msdf | SdfMode::Mtsdf => median3(raw[0], raw[1], raw[2]),
            };

            let reconstructed = field
                .sample_median_distance(col as u32, row as u32)
                .unwrap_or(0.0);

            // Check quantization error inside the unclamped distance band.
            if raw_med.abs() < half_spread * 0.92 {
                let err = (reconstructed - raw_med).abs();
                if err > max_err {
                    max_err = err;
                }
                sum_err += err;
                err_samples += 1;
            }

            // Check interior/exterior sign agreement strictly away from the exact zero boundary.
            if raw[3].abs() > 0.15 {
                let exact_inside = outline.contains_nonzero(Point2D::new(x, y));
                let reconstructed_inside = reconstructed > 0.0;
                checked += 1;
                if exact_inside == reconstructed_inside {
                    agreements += 1;
                }
            }
        }
    }

    // Verify sharp corners: probe 0.25 px along the inward corner bisector at each detected corner
    // using bilinear MSDF channel interpolation + `median(r, g, b)`.
    let colored = assign_edge_colors(outline, 0.25, 0);
    let mut sharp_corners_preserved = 0usize;
    for contour in &colored {
        let m = contour.segments.len();
        if m < 2 {
            continue;
        }
        for &c_idx in &contour.corner_indices {
            if c_idx >= m {
                continue;
            }
            let prev = &contour.segments[(c_idx + m - 1) % m].segment;
            let cur = &contour.segments[c_idx].segment;
            let corner_pt = cur.start();
            let t_in = prev.end_direction();
            let t_out = cur.start_direction();
            // Inward normals (left of tangent for CCW, right for CW).
            let ccw = contour.winding != WindingDirection::Clockwise;
            let n_in = t_in.ortho(ccw);
            let n_out = t_out.ortho(ccw);
            let bisector = n_in.add(n_out).normalized();
            if bisector.len_sq() < 1e-6 {
                continue;
            }

            let probe_in = corner_pt.add(bisector.scale(0.30));
            let probe_out = corner_pt.sub(bisector.scale(0.30));
            let fx_in = probe_in.x - field.origin_x - 0.5;
            let fy_in = (field.origin_y + f64::from(field.height)) - probe_in.y - 0.5;
            let fx_out = probe_out.x - field.origin_x - 0.5;
            let fy_out = (field.origin_y + f64::from(field.height)) - probe_out.y - 0.5;

            let sd_in = field.sample_bilinear_median(fx_in, fy_in) - 0.5;
            let sd_out = field.sample_bilinear_median(fx_out, fy_out) - 0.5;

            // For CCW outer corner, inward bisector is inside (> 0) and outward is outside (< 0);
            // for CW hole corner, inward bisector points into hole (< 0) and outward into ink (> 0).
            let preserved = if ccw {
                sd_in > -0.05 && sd_out < 0.05 && sd_in > sd_out
            } else {
                sd_in < 0.05 && sd_out > -0.05 && sd_out > sd_in
            };
            if preserved {
                sharp_corners_preserved += 1;
            }
        }
    }

    let sign_agreement_ratio = if checked > 0 {
        (agreements as f64) / (checked as f64)
    } else {
        1.0
    };
    let mean_median_error = if err_samples > 0 {
        sum_err / (err_samples as f64)
    } else {
        0.0
    };

    MsdfReconstructionReport {
        checked_pixels: checked,
        sign_agreements: agreements,
        sign_agreement_ratio,
        max_median_error: max_err,
        mean_median_error,
        sharp_corners_preserved,
    }
}

// ============================================================================
// 8. Packed RGBA8 Atlas Tile Writer (Skyline Bin Packer)
// ============================================================================

/// Placement metadata and normalized UV coordinates of a single packed glyph tile inside [`SdfAtlas`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtlasTilePlacement {
    pub glyph_id: u32,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
    pub origin_x: f64,
    pub origin_y: f64,
    pub spread_px: f64,
}

/// Completed RGBA8 SDF/MSDF texture atlas containing all packed glyph tiles.
#[derive(Debug, Clone, PartialEq)]
pub struct SdfAtlas {
    pub width: u32,
    pub height: u32,
    pub gutter_px: u32,
    pub rgba8: Vec<u8>,
    pub placements: Vec<AtlasTilePlacement>,
}

impl SdfAtlas {
    /// Sample a single RGBA8 texel at `(x, y)` in the packed atlas.
    pub fn sample_rgba8(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        let s = self.rgba8.get(idx..idx + 4)?;
        Some([s[0], s[1], s[2], s[3]])
    }

    /// Look up the placement metadata for `glyph_id`.
    pub fn find_glyph(&self, glyph_id: u32) -> Option<&AtlasTilePlacement> {
        self.placements.iter().find(|p| p.glyph_id == glyph_id)
    }

    /// Extract the raw RGBA8 pixels for a placed tile (useful for verifying atlas copy integrity).
    pub fn read_tile_rgba8(&self, placement: &AtlasTilePlacement) -> Vec<u8> {
        let tw = placement.width as usize;
        let th = placement.height as usize;
        let aw = self.width as usize;
        let mut out = vec![0u8; tw * th * 4];
        for row in 0..th {
            let src_off = (((placement.y as usize) + row) * aw + (placement.x as usize)) * 4;
            let dst_off = row * tw * 4;
            let row_bytes = tw * 4;
            if src_off + row_bytes <= self.rgba8.len() {
                out[dst_off..dst_off + row_bytes]
                    .copy_from_slice(&self.rgba8[src_off..src_off + row_bytes]);
            }
        }
        out
    }

    /// Fill utilization ratio `(sum of tile areas) / (atlas_width * atlas_height)`.
    pub fn occupancy_ratio(&self) -> f64 {
        let total = f64::from(self.width) * f64::from(self.height);
        if total <= 0.0 {
            return 0.0;
        }
        let used: f64 = self
            .placements
            .iter()
            .map(|p| f64::from(p.width) * f64::from(p.height))
            .sum();
        used / total
    }

    /// Verify that no two placements overlap inside the atlas (including optional gutter check).
    pub fn has_overlaps(&self) -> bool {
        let n = self.placements.len();
        for i in 0..n {
            let a = self.placements[i];
            for b in &self.placements[(i + 1)..] {
                let x_overlap = a.x < b.x + b.width && b.x < a.x + a.width;
                let y_overlap = a.y < b.y + b.height && b.y < a.y + a.height;
                if x_overlap && y_overlap {
                    return true;
                }
            }
        }
        false
    }

    /// Count non-zero alpha texels using Rust 2024 `as_chunks::<4>()`.
    pub fn opaque_texel_count(&self) -> usize {
        self.rgba8
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 0)
            .count()
    }
}

#[derive(Debug, Clone, Copy)]
struct SkylineSpan {
    x: u32,
    y: u32,
    width: u32,
}

/// Deterministic bottom-left Skyline bin packer writing [`SdfFieldOutput`] tiles into RGBA8 atlas memory.
#[derive(Debug, Clone)]
pub struct SdfAtlasPacker {
    width: u32,
    height: u32,
    gutter_px: u32,
    skyline: Vec<SkylineSpan>,
    rgba8: Vec<u8>,
    placements: Vec<AtlasTilePlacement>,
}

impl SdfAtlasPacker {
    /// Allocate an empty RGBA8 atlas packer with dimensions `(width, height)` and inter-tile `gutter_px`.
    /// Empty exterior texels are initialized to `[0, 0, 0, 255]` (far-outside distance).
    pub fn new(width: u32, height: u32, gutter_px: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let mut rgba8 = vec![0u8; (w as usize) * (h as usize) * 4];
        for px in rgba8.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Self {
            width: w,
            height: h,
            gutter_px,
            skyline: vec![SkylineSpan {
                x: gutter_px,
                y: gutter_px,
                width: w.saturating_sub(gutter_px * 2),
            }],
            rgba8,
            placements: Vec::new(),
        }
    }

    /// Insert an [`SdfFieldOutput`] tile for `glyph_id`, copying its RGBA8 texels into the atlas
    /// and returning its [`AtlasTilePlacement`], or `None` if no space remains.
    pub fn insert(&mut self, glyph_id: u32, tile: &SdfFieldOutput) -> Option<AtlasTilePlacement> {
        let tw = tile.width;
        let th = tile.height;
        if tw == 0 || th == 0 {
            let placement = AtlasTilePlacement {
                glyph_id,
                x: 0,
                y: 0,
                width: 0,
                height: 0,
                u0: 0.0,
                v0: 0.0,
                u1: 0.0,
                v1: 0.0,
                origin_x: tile.origin_x,
                origin_y: tile.origin_y,
                spread_px: tile.spread_px,
            };
            self.placements.push(placement);
            return Some(placement);
        }

        let alloc_w = tw.checked_add(self.gutter_px)?;
        let alloc_h = th.checked_add(self.gutter_px)?;

        // Find lowest-Y skyline placement (breaking ties by smallest X).
        let mut best: Option<(usize, u32, u32)> = None;
        for i in 0..self.skyline.len() {
            if let Some(y) = self.fit_skyline(i, alloc_w, alloc_h) {
                let x = self.skyline[i].x;
                let better = match best {
                    None => true,
                    Some((_, best_x, best_y)) => y < best_y || (y == best_y && x < best_x),
                };
                if better {
                    best = Some((i, x, y));
                }
            }
        }

        let (best_idx, px, py) = best?;
        self.add_skyline_level(best_idx, px, py, alloc_w, alloc_h);

        // Blit RGBA8 rows from `tile.rgba8` into `self.rgba8`.
        let aw = self.width as usize;
        let row_bytes = (tw as usize) * 4;
        for row in 0..(th as usize) {
            let src_off = row * row_bytes;
            let dst_off = (((py as usize) + row) * aw + (px as usize)) * 4;
            if src_off + row_bytes <= tile.rgba8.len() && dst_off + row_bytes <= self.rgba8.len() {
                self.rgba8[dst_off..dst_off + row_bytes]
                    .copy_from_slice(&tile.rgba8[src_off..src_off + row_bytes]);
            }
        }

        let inv_w = 1.0 / (self.width as f32);
        let inv_h = 1.0 / (self.height as f32);
        let placement = AtlasTilePlacement {
            glyph_id,
            x: px,
            y: py,
            width: tw,
            height: th,
            u0: (px as f32) * inv_w,
            v0: (py as f32) * inv_h,
            u1: ((px + tw) as f32) * inv_w,
            v1: ((py + th) as f32) * inv_h,
            origin_x: tile.origin_x,
            origin_y: tile.origin_y,
            spread_px: tile.spread_px,
        };
        self.placements.push(placement);
        Some(placement)
    }

    fn fit_skyline(&self, start_idx: usize, width: u32, height: u32) -> Option<u32> {
        let x = self.skyline[start_idx].x;
        if x.checked_add(width)? > self.width.saturating_sub(self.gutter_px) {
            return None;
        }
        let mut remaining = width;
        let mut idx = start_idx;
        let mut max_y = self.skyline[start_idx].y;
        while remaining > 0 {
            let node = self.skyline.get(idx)?;
            if node.y > max_y {
                max_y = node.y;
            }
            if max_y.checked_add(height)? > self.height.saturating_sub(self.gutter_px) {
                return None;
            }
            remaining = remaining.saturating_sub(node.width);
            idx += 1;
        }
        Some(max_y)
    }

    fn add_skyline_level(&mut self, idx: usize, x: u32, y: u32, width: u32, height: u32) {
        let new_node = SkylineSpan {
            x,
            y: y + height,
            width,
        };
        self.skyline.insert(idx, new_node);

        let i = idx + 1;
        while i < self.skyline.len() {
            let prev_end = self.skyline[i - 1].x + self.skyline[i - 1].width;
            if self.skyline[i].x < prev_end {
                let shrink = prev_end - self.skyline[i].x;
                if self.skyline[i].width <= shrink {
                    self.skyline.remove(i);
                    continue;
                } else {
                    self.skyline[i].x += shrink;
                    self.skyline[i].width -= shrink;
                    break;
                }
            } else {
                break;
            }
        }

        // Merge adjacent skyline spans having identical Y elevation.
        let mut j = 0;
        while j + 1 < self.skyline.len() {
            if self.skyline[j].y == self.skyline[j + 1].y {
                self.skyline[j].width += self.skyline[j + 1].width;
                self.skyline.remove(j + 1);
            } else {
                j += 1;
            }
        }
    }

    /// Consume the packer and return the finalized [`SdfAtlas`].
    pub fn finish(self) -> SdfAtlas {
        SdfAtlas {
            width: self.width,
            height: self.height,
            gutter_px: self.gutter_px,
            rgba8: self.rgba8,
            placements: self.placements,
        }
    }
}
