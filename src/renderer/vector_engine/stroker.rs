//! Analytical 2D path stroker, dash splitter, and compound border outline expander.
//!
//! Converts any [`VectorPath`] + [`StrokeStyle`] into an analytical filled [`VectorPath`]
//! supporting:
//! - `LineCap::{Butt, Round, Square}`
//! - `LineJoin::{Miter, Round, Bevel}` with exact `miter_limit` bevel fallback
//! - Arbitrary `dash_array` + `dash_offset` splitting across subpaths (preserving exact Beziers)
//! - Compound double, triple, wave, double-wave, and 3D Hancom [`BorderLineStyle`] outline expansion

use crate::paint::{
    BorderLineStyle, LineCap, LineJoin, PaintColor, PathVerb, StrokeStyle, VectorPath,
};
use crate::renderer::vector_engine::curves::{CubicBezier, KAPPA_90, Point2, QuadBezier};
use std::f64::consts::{FRAC_PI_2, PI};

/// Default curve offset tolerance used by [`stroke_to_fill_path`].
const DEFAULT_STROKE_TOLERANCE: f64 = 0.1;

/// Elementary path segment inside a [`Subpath`].
#[derive(Debug, Clone, Copy)]
enum Segment {
    Line(Point2, Point2),
    Quad(QuadBezier),
    Cubic(CubicBezier),
}

impl Segment {
    fn start(self) -> Point2 {
        match self {
            Self::Line(a, _) => a,
            Self::Quad(q) => q.p0,
            Self::Cubic(c) => c.p0,
        }
    }

    fn end(self) -> Point2 {
        match self {
            Self::Line(_, b) => b,
            Self::Quad(q) => q.p2,
            Self::Cubic(c) => c.p3,
        }
    }

    fn reverse(self) -> Self {
        match self {
            Self::Line(a, b) => Self::Line(b, a),
            Self::Quad(q) => Self::Quad(q.reverse()),
            Self::Cubic(c) => Self::Cubic(c.reverse()),
        }
    }

    fn start_tangent(self) -> Option<Point2> {
        match self {
            Self::Line(a, b) => (b - a).normalize(),
            Self::Quad(q) => q.tangent(0.0),
            Self::Cubic(c) => c.tangent(0.0),
        }
    }

    fn end_tangent(self) -> Option<Point2> {
        match self {
            Self::Line(a, b) => (b - a).normalize(),
            Self::Quad(q) => q.tangent(1.0),
            Self::Cubic(c) => c.tangent(1.0),
        }
    }

    fn arc_length(self) -> f64 {
        match self {
            Self::Line(a, b) => a.distance(b),
            Self::Quad(q) => q.arc_length(),
            Self::Cubic(c) => c.arc_length(),
        }
    }

    fn subsegment_by_length(self, s0: f64, s1: f64, total_len: f64) -> Self {
        if total_len <= 1e-12 {
            return self;
        }
        let s0 = s0.clamp(0.0, total_len);
        let s1 = s1.clamp(0.0, total_len);
        match self {
            Self::Line(a, b) => {
                let t0 = s0 / total_len;
                let t1 = s1 / total_len;
                Self::Line(a.lerp(b, t0), a.lerp(b, t1))
            }
            Self::Quad(q) => {
                let t0 = q.t_at_arc_length(s0);
                let t1 = q.t_at_arc_length(s1);
                Self::Quad(q.subsegment(t0, t1))
            }
            Self::Cubic(c) => {
                let t0 = c.t_at_arc_length(s0);
                let t1 = c.t_at_arc_length(s1);
                Self::Cubic(c.subsegment(t0, t1))
            }
        }
    }

    fn is_degenerate(self) -> bool {
        match self {
            Self::Line(a, b) => a.distance(b) <= 1e-10,
            Self::Quad(q) => q.p0.distance(q.p2) <= 1e-10 && q.p0.distance(q.p1) <= 1e-10,
            Self::Cubic(c) => {
                c.p0.distance(c.p3) <= 1e-10
                    && c.p0.distance(c.p1) <= 1e-10
                    && c.p0.distance(c.p2) <= 1e-10
            }
        }
    }

    /// Push this segment onto `out` assuming cursor is already at `self.start()`.
    fn push_verb(self, out: &mut VectorPath) {
        match self {
            Self::Line(_, b) => {
                out.line_to(b.x, b.y);
            }
            Self::Quad(q) => {
                out.quad_to(q.p1.x, q.p1.y, q.p2.x, q.p2.y);
            }
            Self::Cubic(c) => {
                out.cubic_to(c.p1.x, c.p1.y, c.p2.x, c.p2.y, c.p3.x, c.p3.y);
            }
        }
    }
}

#[derive(Debug, Clone)]
struct Subpath {
    origin: Point2,
    segments: Vec<Segment>,
    closed: bool,
}

impl Subpath {
    fn reversed(&self) -> Self {
        let segments: Vec<Segment> = self.segments.iter().rev().map(|s| s.reverse()).collect();
        let origin = segments.first().map_or(self.origin, |s| s.start());
        Self {
            origin,
            segments,
            closed: self.closed,
        }
    }
}

/// Offset representation of a single original segment on its left (`+r * normal`) side.
#[derive(Debug, Clone)]
enum OffsetPiece {
    Line(Point2, Point2),
    Cubics(Vec<CubicBezier>),
}

impl OffsetPiece {
    fn start(&self) -> Point2 {
        match self {
            Self::Line(a, _) => *a,
            Self::Cubics(v) => v[0].p0,
        }
    }

    fn end(&self) -> Point2 {
        match self {
            Self::Line(_, b) => *b,
            Self::Cubics(v) => v[v.len() - 1].p3,
        }
    }
}

/// Convert a stroked [`VectorPath`] into an analytical filled [`VectorPath`] using the default
/// curve offset tolerance (`0.1`).
pub fn stroke_to_fill_path(path: &VectorPath, style: &StrokeStyle) -> VectorPath {
    stroke_to_fill_path_with_tolerance(path, style, DEFAULT_STROKE_TOLERANCE)
}

/// Convert a stroked [`VectorPath`] into an analytical filled [`VectorPath`] with explicit
/// curve offset tolerance.
pub fn stroke_to_fill_path_with_tolerance(
    path: &VectorPath,
    style: &StrokeStyle,
    tolerance: f64,
) -> VectorPath {
    if !style.width.is_finite() || style.width <= 0.0 || path.is_empty() {
        return VectorPath::new();
    }

    let dashed_storage;
    let effective_path = if has_active_dash(&style.dash_array) {
        dashed_storage = dash_path(path, &style.dash_array, style.dash_offset);
        &dashed_storage
    } else {
        path
    };

    let subpaths = extract_subpaths(effective_path);
    let half_w = style.width * 0.5;
    let miter_limit = if style.miter_limit.is_finite() {
        style.miter_limit.max(1.0)
    } else {
        4.0
    };
    let tol = if tolerance.is_finite() && tolerance > 1e-6 {
        tolerance
    } else {
        DEFAULT_STROKE_TOLERANCE
    };

    let mut out = VectorPath::new();
    for sp in &subpaths {
        stroke_subpath(
            sp,
            half_w,
            style.cap,
            style.join,
            miter_limit,
            tol,
            &mut out,
        );
    }
    out
}

/// Split `path` into dashed open subpaths according to `dash_array` and `dash_offset`.
///
/// Follows the SVG / PDF / Canvas2D specification:
/// - Odd-length dash arrays are duplicated so dashes and gaps alternate evenly.
/// - Negative or out-of-range `dash_offset` wraps modulo the full cycle length.
/// - Dash state resets at each subpath start, and closed subpaths preserve wrap-around dashes
///   without inserting an artificial seam cap.
pub fn dash_path(path: &VectorPath, dash_array: &[f64], dash_offset: f64) -> VectorPath {
    let Some(pattern) = normalize_dash_pattern(dash_array) else {
        return path.clone();
    };
    let cycle_len: f64 = pattern.iter().sum();
    if cycle_len <= 1e-12 {
        return path.clone();
    }

    let offset = if dash_offset.is_finite() {
        dash_offset.rem_euclid(cycle_len)
    } else {
        0.0
    };

    let subpaths = extract_subpaths(path);
    let mut out = VectorPath::new();

    for sp in subpaths {
        if sp.segments.is_empty() {
            continue;
        }

        // Advance pattern cursor by `offset`.
        let mut pat_idx = 0usize;
        let mut rem = offset;
        while rem >= pattern[pat_idx] - 1e-12 {
            rem -= pattern[pat_idx];
            pat_idx = (pat_idx + 1) % pattern.len();
            if rem < 0.0 {
                rem = 0.0;
            }
        }
        let mut drawing = pat_idx.is_multiple_of(2);
        let mut pat_rem = (pattern[pat_idx] - rem).max(0.0);

        let mut dashes: Vec<Vec<Segment>> = Vec::new();
        let mut current_dash: Vec<Segment> = Vec::new();

        for seg in sp.segments {
            let seg_len = seg.arc_length();
            if seg_len <= 1e-12 {
                continue;
            }
            let mut cursor = 0.0;
            while cursor < seg_len - 1e-12 {
                let avail = seg_len - cursor;
                if pat_rem <= 1e-12 {
                    // Advance zero-length dash/gap entry cleanly.
                    if drawing && current_dash.is_empty() {
                        // Zero-length dash emits a degenerate dot segment (useful for Round/Square dots).
                        let p = seg.subsegment_by_length(cursor, cursor, seg_len).start();
                        dashes.push(vec![Segment::Line(p, p)]);
                    }
                    pat_idx = (pat_idx + 1) % pattern.len();
                    drawing = pat_idx.is_multiple_of(2);
                    pat_rem = pattern[pat_idx];
                    continue;
                }

                let step = avail.min(pat_rem);
                let next_cursor = cursor + step;

                if drawing {
                    let sub = if cursor <= 1e-12 && (next_cursor - seg_len).abs() <= 1e-12 {
                        seg
                    } else {
                        seg.subsegment_by_length(cursor, next_cursor, seg_len)
                    };
                    current_dash.push(sub);
                }

                cursor = next_cursor;
                pat_rem -= step;

                if pat_rem <= 1e-12 {
                    if drawing && !current_dash.is_empty() {
                        dashes.push(std::mem::take(&mut current_dash));
                    }
                    pat_idx = (pat_idx + 1) % pattern.len();
                    drawing = pat_idx.is_multiple_of(2);
                    pat_rem = pattern[pat_idx];
                }
            }
        }

        if drawing && !current_dash.is_empty() {
            dashes.push(current_dash);
        }

        // If the original subpath was closed and the final dash meets the first dash at the seam,
        // merge them so no artificial caps appear at the start vertex.
        if sp.closed && dashes.len() >= 2 {
            let first_start = dashes[0][0].start();
            if let Some(last_end) = dashes
                .last()
                .and_then(|d| d.last())
                .copied()
                .map(Segment::end)
                && first_start.distance(last_end) <= 1e-6
                && let Some(tail) = dashes.pop()
            {
                let head = std::mem::take(&mut dashes[0]);
                let mut merged = tail;
                merged.extend(head);
                dashes[0] = merged;
            }
        }

        for dash_segs in dashes {
            if dash_segs.is_empty() {
                continue;
            }
            let p0 = dash_segs[0].start();
            out.move_to(p0.x, p0.y);
            for s in dash_segs {
                s.push_verb(&mut out);
            }
        }
    }

    out
}

/// Produce a single-sided parallel offset path shifted by `distance` along the left-hand normal
/// (`distance > 0` left, `distance < 0` right).
pub fn offset_path(
    path: &VectorPath,
    distance: f64,
    join: LineJoin,
    miter_limit: f64,
    tolerance: f64,
) -> VectorPath {
    if !distance.is_finite() || distance.abs() <= 1e-12 {
        return path.clone();
    }
    let subpaths = extract_subpaths(path);
    let tol = if tolerance.is_finite() && tolerance > 1e-6 {
        tolerance
    } else {
        DEFAULT_STROKE_TOLERANCE
    };
    let ml = if miter_limit.is_finite() {
        miter_limit.max(1.0)
    } else {
        4.0
    };

    let mut out = VectorPath::new();
    for sp in &subpaths {
        if sp.segments.is_empty() {
            continue;
        }
        if distance > 0.0 {
            let pieces = build_left_offset_pieces(&sp.segments, distance, tol);
            emit_offset_chain(
                &sp.segments,
                &pieces,
                distance,
                join,
                ml,
                sp.closed,
                true,
                &mut out,
            );
            if sp.closed {
                out.close();
            }
        } else {
            let rev = sp.reversed();
            let dist = -distance;
            let pieces = build_left_offset_pieces(&rev.segments, dist, tol);
            let mut tmp = VectorPath::new();
            emit_offset_chain(
                &rev.segments,
                &pieces,
                dist,
                join,
                ml,
                rev.closed,
                true,
                &mut tmp,
            );
            if rev.closed {
                tmp.close();
            }
            // Reverse back so orientation matches original path direction.
            for sub in extract_subpaths(&tmp) {
                let restored = sub.reversed();
                if let Some(first) = restored.segments.first() {
                    let s = first.start();
                    out.move_to(s.x, s.y);
                    for seg in &restored.segments {
                        seg.push_verb(&mut out);
                    }
                    if sp.closed {
                        out.close();
                    }
                }
            }
        }
    }
    out
}

/// Transform every straight or curved segment of `path` into a sinusoidal cubic-Bezier wave curve.
pub fn wave_transform_path(path: &VectorPath, amplitude: f64, wavelength: f64) -> VectorPath {
    let amp = amplitude.abs();
    let wl = wavelength.abs().max(1.0);
    if !amp.is_finite() || amp <= 1e-9 || !wl.is_finite() {
        return path.clone();
    }

    let subpaths = extract_subpaths(path);
    let mut out = VectorPath::new();

    for sp in subpaths {
        if sp.segments.is_empty() {
            continue;
        }
        // Flatten gently into chords and modulate each chord with sinusoidal cubic half-waves.
        let mut poly: Vec<Point2> = vec![sp.origin];
        for seg in sp.segments {
            match seg {
                Segment::Line(_, b) => poly.push(b),
                Segment::Quad(q) => {
                    let pts = q.flatten_adaptive(0.5);
                    poly.extend_from_slice(&pts[1..]);
                }
                Segment::Cubic(c) => {
                    let pts = c.flatten_adaptive(0.5);
                    poly.extend_from_slice(&pts[1..]);
                }
            }
        }

        let mut started = false;
        let ctrl_amp = amp * (4.0 / 3.0);
        let half_wl = wl * 0.5;
        let mut phase_flip = false;

        for win in poly.windows(2) {
            let p0 = win[0];
            let p1 = win[1];
            let delta = p1 - p0;
            let len = delta.length();
            if len <= 1e-9 {
                continue;
            }
            let t = delta / len;
            let n = t.perp();
            let half_waves = ((len / half_wl).round().max(1.0)) as usize;
            let step = len / (half_waves as f64);

            if !started {
                out.move_to(p0.x, p0.y);
                started = true;
            }

            for i in 0..half_waves {
                let s0 = (i as f64) * step;
                let s1 = ((i + 1) as f64) * step;
                let sign = if phase_flip { -1.0 } else { 1.0 };
                phase_flip = !phase_flip;

                let c1 = p0 + t * (s0 + step / 3.0) + n * (sign * ctrl_amp);
                let c2 = p0 + t * (s0 + step * (2.0 / 3.0)) + n * (sign * ctrl_amp);
                let end = p0 + t * s1;
                out.cubic_to(c1.x, c1.y, c2.x, c2.y, end.x, end.y);
            }
        }
        if sp.closed && started {
            out.close();
        }
    }

    out
}

/// Expand a compound multi-band stroke where each band is `(offset_fraction, width_fraction)`
/// relative to `style.width`.
///
/// For example, a symmetric double line with 1/3 stripes and 1/3 gap uses
/// `&[(-1.0 / 3.0, 1.0 / 3.0), (1.0 / 3.0, 1.0 / 3.0)]`.
pub fn stroke_compound_path(
    path: &VectorPath,
    style: &StrokeStyle,
    bands: &[(f64, f64)],
) -> VectorPath {
    if !style.width.is_finite() || style.width <= 0.0 || bands.is_empty() {
        return VectorPath::new();
    }
    let mut combined = VectorPath::new();
    for &(offset_frac, width_frac) in bands {
        let band_w = style.width * width_frac;
        if !band_w.is_finite() || band_w <= 0.0 {
            continue;
        }
        let shifted = if offset_frac.abs() > 1e-9 {
            offset_path(
                path,
                style.width * offset_frac,
                style.join,
                style.miter_limit,
                DEFAULT_STROKE_TOLERANCE,
            )
        } else {
            path.clone()
        };
        let mut band_style = style.clone();
        band_style.width = band_w;
        let filled = stroke_to_fill_path(&shifted, &band_style);
        combined.verbs.extend(filled.verbs);
    }
    combined
}

/// Expand any of the 18 Hancom [`BorderLineStyle`] variants along an arbitrary [`VectorPath`]
/// into an analytical filled outline [`VectorPath`].
pub fn expand_compound_border_path(
    path: &VectorPath,
    border_style: BorderLineStyle,
    width: f64,
    base_style: &StrokeStyle,
) -> VectorPath {
    let colored =
        expand_compound_border_colored(path, border_style, width, PaintColor::BLACK, base_style);
    let mut out = VectorPath::new();
    for (p, _) in colored {
        out.verbs.extend(p.verbs);
    }
    out
}

/// Expand any of the 18 Hancom [`BorderLineStyle`] variants along an arbitrary [`VectorPath`]
/// into colored analytical filled outlines (preserving 3D bevel highlight/shadow colors).
pub fn expand_compound_border_colored(
    path: &VectorPath,
    border_style: BorderLineStyle,
    width: f64,
    color: PaintColor,
    base_style: &StrokeStyle,
) -> Vec<(VectorPath, PaintColor)> {
    if border_style == BorderLineStyle::None
        || !width.is_finite()
        || width <= 0.0
        || path.is_empty()
    {
        return Vec::new();
    }

    let unit = width.max(0.75);
    let make_style = |w: f64, dash: Vec<f64>, cap: LineCap| StrokeStyle {
        width: w,
        dash_array: dash,
        dash_offset: base_style.dash_offset,
        cap,
        join: base_style.join,
        miter_limit: base_style.miter_limit,
    };

    match border_style {
        BorderLineStyle::None => Vec::new(),
        BorderLineStyle::Solid => {
            let s = make_style(width, Vec::new(), base_style.cap);
            vec![(stroke_to_fill_path(path, &s), color)]
        }
        BorderLineStyle::Dash => {
            let s = make_style(width, vec![3.0 * unit, 2.0 * unit], base_style.cap);
            vec![(stroke_to_fill_path(path, &s), color)]
        }
        BorderLineStyle::Dot => {
            let s = make_style(width, vec![unit, unit], base_style.cap);
            vec![(stroke_to_fill_path(path, &s), color)]
        }
        BorderLineStyle::DashDot => {
            let s = make_style(
                width,
                vec![4.0 * unit, 2.0 * unit, unit, 2.0 * unit],
                base_style.cap,
            );
            vec![(stroke_to_fill_path(path, &s), color)]
        }
        BorderLineStyle::DashDotDot => {
            let s = make_style(
                width,
                vec![4.0 * unit, 1.5 * unit, unit, 1.5 * unit, unit, 1.5 * unit],
                base_style.cap,
            );
            vec![(stroke_to_fill_path(path, &s), color)]
        }
        BorderLineStyle::LongDash => {
            let s = make_style(width, vec![6.0 * unit, 2.0 * unit], base_style.cap);
            vec![(stroke_to_fill_path(path, &s), color)]
        }
        BorderLineStyle::CircleDot => {
            let s = make_style(width, vec![0.01 * unit, 2.0 * unit], LineCap::Round);
            vec![(stroke_to_fill_path(path, &s), color)]
        }
        BorderLineStyle::DoubleSlim => {
            let s = make_style(width, Vec::new(), base_style.cap);
            let bands = [(-1.0 / 3.0, 1.0 / 3.0), (1.0 / 3.0, 1.0 / 3.0)];
            vec![(stroke_compound_path(path, &s, &bands), color)]
        }
        BorderLineStyle::SlimThick => {
            let s = make_style(width, Vec::new(), base_style.cap);
            // Thin outer (-0.375, 0.25), gap 0.25, thick inner (+0.25, 0.50).
            let bands = [(-0.375, 0.25), (0.25, 0.50)];
            vec![(stroke_compound_path(path, &s, &bands), color)]
        }
        BorderLineStyle::ThickSlim => {
            let s = make_style(width, Vec::new(), base_style.cap);
            let bands = [(-0.25, 0.50), (0.375, 0.25)];
            vec![(stroke_compound_path(path, &s, &bands), color)]
        }
        BorderLineStyle::SlimThickSlim => {
            let s = make_style(width, Vec::new(), base_style.cap);
            // Triple: slim (0.2), gap (0.12), thick (0.36), gap (0.12), slim (0.2).
            let bands = [(-0.40, 0.20), (0.0, 0.36), (0.40, 0.20)];
            vec![(stroke_compound_path(path, &s, &bands), color)]
        }
        BorderLineStyle::Wave => {
            let amp = (width * 0.65).max(1.0);
            let wl = (width * 3.0).max(4.0);
            let wave = wave_transform_path(path, amp, wl);
            let s = make_style((width * 0.55).max(0.5), Vec::new(), LineCap::Round);
            vec![(stroke_to_fill_path(&wave, &s), color)]
        }
        BorderLineStyle::DoubleWave => {
            let amp = (width * 0.45).max(0.8);
            let wl = (width * 2.8).max(4.0);
            let wave = wave_transform_path(path, amp, wl);
            let s = make_style(width, Vec::new(), LineCap::Round);
            let bands = [(-0.32, 0.32), (0.32, 0.32)];
            vec![(stroke_compound_path(&wave, &s, &bands), color)]
        }
        BorderLineStyle::Thick3D
        | BorderLineStyle::Thick3DReverse
        | BorderLineStyle::Slim3D
        | BorderLineStyle::Slim3DReverse => {
            let reversed = matches!(
                border_style,
                BorderLineStyle::Thick3DReverse | BorderLineStyle::Slim3DReverse
            );
            let slim = matches!(
                border_style,
                BorderLineStyle::Slim3D | BorderLineStyle::Slim3DReverse
            );
            let light = color.lighten(0.45);
            let dark = color.darken(0.45);
            let (c_left, c_right) = if reversed {
                (dark, light)
            } else {
                (light, dark)
            };
            let s = make_style(width, Vec::new(), base_style.cap);
            if slim {
                let p_left = stroke_compound_path(path, &s, &[(-0.32, 0.30)]);
                let p_right = stroke_compound_path(path, &s, &[(0.32, 0.30)]);
                vec![(p_left, c_left), (p_right, c_right)]
            } else {
                let p_left = stroke_compound_path(path, &s, &[(-0.25, 0.50)]);
                let p_right = stroke_compound_path(path, &s, &[(0.25, 0.50)]);
                vec![(p_left, c_left), (p_right, c_right)]
            }
        }
    }
}

fn has_active_dash(dash_array: &[f64]) -> bool {
    !dash_array.is_empty()
        && dash_array.iter().all(|d| d.is_finite() && *d >= 0.0)
        && dash_array.iter().sum::<f64>() > 1e-12
}

fn normalize_dash_pattern(dash_array: &[f64]) -> Option<Vec<f64>> {
    if !has_active_dash(dash_array) {
        return None;
    }
    let mut pat = dash_array.to_vec();
    if pat.len() % 2 == 1 {
        pat.extend_from_within(..);
    }
    Some(pat)
}

fn extract_subpaths(path: &VectorPath) -> Vec<Subpath> {
    let mut subpaths = Vec::new();
    let mut cur = Point2::ZERO;
    let mut start = Point2::ZERO;
    let mut segs: Vec<Segment> = Vec::new();
    let mut has_origin = false;

    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                if has_origin {
                    subpaths.push(Subpath {
                        origin: start,
                        segments: std::mem::take(&mut segs),
                        closed: false,
                    });
                }
                cur = Point2::new(x, y);
                start = cur;
                has_origin = true;
            }
            PathVerb::LineTo { x, y } => {
                let p = Point2::new(x, y);
                if !has_origin {
                    start = cur;
                    has_origin = true;
                }
                if cur.distance(p) > 1e-10 {
                    segs.push(Segment::Line(cur, p));
                }
                cur = p;
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                let q = QuadBezier::new(cur, Point2::new(x1, y1), Point2::new(x, y));
                if !has_origin {
                    start = cur;
                    has_origin = true;
                }
                let seg = Segment::Quad(q);
                if !seg.is_degenerate() {
                    segs.push(seg);
                }
                cur = q.p2;
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let c = CubicBezier::new(
                    cur,
                    Point2::new(x1, y1),
                    Point2::new(x2, y2),
                    Point2::new(x, y),
                );
                if !has_origin {
                    start = cur;
                    has_origin = true;
                }
                let seg = Segment::Cubic(c);
                if !seg.is_degenerate() {
                    segs.push(seg);
                }
                cur = c.p3;
            }
            PathVerb::Close => {
                if has_origin {
                    if cur.distance(start) > 1e-9 {
                        segs.push(Segment::Line(cur, start));
                    }
                    subpaths.push(Subpath {
                        origin: start,
                        segments: std::mem::take(&mut segs),
                        closed: true,
                    });
                    cur = start;
                    has_origin = false;
                }
            }
        }
    }

    if has_origin {
        subpaths.push(Subpath {
            origin: start,
            segments: segs,
            closed: false,
        });
    }

    subpaths
}

fn stroke_subpath(
    sp: &Subpath,
    half_w: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    tol: f64,
    out: &mut VectorPath,
) {
    // Handle zero-length subpaths (single dot / degenerate MoveTo+Close).
    if sp.segments.is_empty() {
        emit_point_cap(sp.origin, half_w, cap, out);
        return;
    }

    let left_pieces = build_left_offset_pieces(&sp.segments, half_w, tol);
    let rev = sp.reversed();
    let right_pieces = build_left_offset_pieces(&rev.segments, half_w, tol);

    if left_pieces.is_empty() || right_pieces.is_empty() {
        emit_point_cap(sp.origin, half_w, cap, out);
        return;
    }

    if sp.closed {
        // Closed subpath emits two opposite-winding closed loops: left contour and reversed right contour.
        emit_offset_chain(
            &sp.segments,
            &left_pieces,
            half_w,
            join,
            miter_limit,
            true,
            true,
            out,
        );
        out.close();

        emit_offset_chain(
            &rev.segments,
            &right_pieces,
            half_w,
            join,
            miter_limit,
            true,
            true,
            out,
        );
        out.close();
    } else {
        // Open subpath emits one closed contour: left forward -> end cap -> right backward -> start cap.
        emit_offset_chain(
            &sp.segments,
            &left_pieces,
            half_w,
            join,
            miter_limit,
            false,
            true,
            out,
        );

        if let Some(&end_seg) = sp.segments.last() {
            let end_pt = end_seg.end();
            let end_tan = end_seg.end_tangent().unwrap_or(Point2::new(1.0, 0.0));
            emit_cap(end_pt, end_tan, half_w, cap, right_pieces[0].start(), out);
        }

        emit_offset_chain(
            &rev.segments,
            &right_pieces,
            half_w,
            join,
            miter_limit,
            false,
            false,
            out,
        );

        if let Some(&start_seg) = rev.segments.last() {
            let start_pt = start_seg.end();
            let start_tan = start_seg.end_tangent().unwrap_or(Point2::new(-1.0, 0.0));
            emit_cap(
                start_pt,
                start_tan,
                half_w,
                cap,
                left_pieces[0].start(),
                out,
            );
        }
        out.close();
    }
}

fn build_left_offset_pieces(segments: &[Segment], dist: f64, tol: f64) -> Vec<OffsetPiece> {
    let mut pieces = Vec::with_capacity(segments.len());
    for &seg in segments {
        match seg {
            Segment::Line(a, b) => {
                let n = (b - a)
                    .normalize()
                    .map(Point2::perp)
                    .unwrap_or(Point2::new(0.0, 1.0));
                pieces.push(OffsetPiece::Line(a + n * dist, b + n * dist));
            }
            Segment::Quad(q) => {
                let cubics = q.offset_tiller_hanson(dist, tol);
                if cubics.is_empty() {
                    let n = q.normal(0.0).unwrap_or(Point2::new(0.0, 1.0));
                    pieces.push(OffsetPiece::Line(q.p0 + n * dist, q.p2 + n * dist));
                } else {
                    pieces.push(OffsetPiece::Cubics(cubics));
                }
            }
            Segment::Cubic(c) => {
                let cubics = c.offset_tiller_hanson(dist, tol);
                if cubics.is_empty() {
                    let n = c.normal(0.0).unwrap_or(Point2::new(0.0, 1.0));
                    pieces.push(OffsetPiece::Line(c.p0 + n * dist, c.p3 + n * dist));
                } else {
                    pieces.push(OffsetPiece::Cubics(cubics));
                }
            }
        }
    }
    pieces
}

#[allow(clippy::too_many_arguments)]
fn emit_offset_chain(
    segments: &[Segment],
    pieces: &[OffsetPiece],
    dist: f64,
    join: LineJoin,
    miter_limit: f64,
    closed: bool,
    emit_move_to: bool,
    out: &mut VectorPath,
) {
    let n = pieces.len();
    if n == 0 {
        return;
    }

    // Clone pieces so clean inner line-line corners can trim adjacent offset endpoints
    // without creating self-intersecting loops.
    let mut trimmed = pieces.to_vec();
    let mut inner_trimmed = vec![false; n];

    let join_count = if closed { n } else { n.saturating_sub(1) };
    for i in 0..join_count {
        let next = (i + 1) % n;
        let Some(t_in) = segments[i].end_tangent() else {
            continue;
        };
        let Some(t_out) = segments[next].start_tangent() else {
            continue;
        };
        // Cross > 0 means left side is the INNER turn.
        if t_in.cross(t_out) > 1e-7 {
            let line_pair = match (&trimmed[i], &trimmed[next]) {
                (&OffsetPiece::Line(a0, a1), &OffsetPiece::Line(b0, b1)) => Some((a0, a1, b0, b1)),
                _ => None,
            };
            if let Some((a0, a1, b0, b1)) = line_pair
                && let Some(hit) = intersect_segments_strict(a0, a1, b0, b1)
            {
                trimmed[i] = OffsetPiece::Line(a0, hit);
                trimmed[next] = OffsetPiece::Line(hit, b1);
                inner_trimmed[i] = true;
            }
        }
    }

    let first_pt = trimmed[0].start();
    if emit_move_to {
        out.move_to(first_pt.x, first_pt.y);
    }

    for i in 0..n {
        match &trimmed[i] {
            OffsetPiece::Line(_, b) => {
                out.line_to(b.x, b.y);
            }
            OffsetPiece::Cubics(cubics) => {
                for c in cubics {
                    out.cubic_to(c.p1.x, c.p1.y, c.p2.x, c.p2.y, c.p3.x, c.p3.y);
                }
            }
        }

        if i < join_count && !inner_trimmed[i] {
            let next = (i + 1) % n;
            let vertex = segments[i].end();
            let p_in = trimmed[i].end();
            let p_out = trimmed[next].start();
            if p_in.distance(p_out) > 1e-9 {
                let t_in = segments[i].end_tangent().unwrap_or(Point2::new(1.0, 0.0));
                let t_out = segments[next]
                    .start_tangent()
                    .unwrap_or(Point2::new(1.0, 0.0));
                emit_left_join(vertex, t_in, t_out, p_out, dist, join, miter_limit, out);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_left_join(
    vertex: Point2,
    t_in: Point2,
    t_out: Point2,
    p_out: Point2,
    radius: f64,
    join: LineJoin,
    miter_limit: f64,
    out: &mut VectorPath,
) {
    let cross = t_in.cross(t_out);
    let dot = t_in.dot(t_out).clamp(-1.0, 1.0);

    // Nearly collinear continuation: direct line.
    if cross.abs() <= 1e-9 && dot > 0.0 {
        out.line_to(p_out.x, p_out.y);
        return;
    }

    // Inner turn (left side turns inward): route cleanly via vertex to guarantee NonZero fill
    // without leaving gaps when adjacent segments were too short or curved for clean trimming.
    if cross > 1e-9 {
        out.line_to(vertex.x, vertex.y);
        out.line_to(p_out.x, p_out.y);
        return;
    }

    // Outer turn (cross <= 0, including 180-degree reversal).
    match join {
        LineJoin::Bevel => {
            out.line_to(p_out.x, p_out.y);
        }
        LineJoin::Miter => {
            // Miter ratio = 1 / cos(theta / 2) = 1 / sqrt((1 + dot) / 2).
            let half_cos_sq = 0.5 * (1.0 + dot);
            if half_cos_sq > 1e-12 {
                let half_cos = half_cos_sq.sqrt();
                let miter_ratio = 1.0 / half_cos;
                if miter_ratio <= miter_limit + 1e-9 {
                    let n_in = t_in.perp();
                    let n_out = t_out.perp();
                    if let Some(bisector) = (n_in + n_out).normalize() {
                        let miter_pt = vertex + bisector * (radius * miter_ratio);
                        out.line_to(miter_pt.x, miter_pt.y);
                    }
                }
            }
            out.line_to(p_out.x, p_out.y);
        }
        LineJoin::Round => {
            let n_in = t_in.perp();
            let n_out = t_out.perp();
            let a0 = n_in.y.atan2(n_in.x);
            let a1 = n_out.y.atan2(n_out.x);
            // Outer left turn sweeps clockwise (negative delta in (-2*PI, 0)).
            let mut sweep = a1 - a0;
            while sweep >= 0.0 {
                sweep -= 2.0 * PI;
            }
            if sweep < -PI - 1e-6 {
                sweep = -PI;
            }
            emit_cubic_arc(vertex, radius, a0, sweep, p_out, out);
        }
    }
}

fn emit_cap(
    endpoint: Point2,
    tangent: Point2,
    radius: f64,
    cap: LineCap,
    target_right: Point2,
    out: &mut VectorPath,
) {
    let n = tangent.perp();
    match cap {
        LineCap::Butt => {
            out.line_to(target_right.x, target_right.y);
        }
        LineCap::Square => {
            let c1 = endpoint + (n + tangent) * radius;
            let c2 = endpoint + (-n + tangent) * radius;
            out.line_to(c1.x, c1.y);
            out.line_to(c2.x, c2.y);
            out.line_to(target_right.x, target_right.y);
        }
        LineCap::Round => {
            // Exact 180-degree semicircle in two 90-degree cubic arcs from +n through +tangent to -n.
            let p_left = endpoint + n * radius;
            let p_tip = endpoint + tangent * radius;
            let k = radius * KAPPA_90;

            let c1 = p_left + tangent * k;
            let c2 = p_tip + n * k;
            out.cubic_to(c1.x, c1.y, c2.x, c2.y, p_tip.x, p_tip.y);

            let c3 = p_tip - n * k;
            let c4 = target_right + tangent * k;
            out.cubic_to(c3.x, c3.y, c4.x, c4.y, target_right.x, target_right.y);
        }
    }
}

fn emit_point_cap(center: Point2, radius: f64, cap: LineCap, out: &mut VectorPath) {
    match cap {
        LineCap::Butt => {}
        LineCap::Square => {
            let x0 = center.x - radius;
            let y0 = center.y - radius;
            let x1 = center.x + radius;
            let y1 = center.y + radius;
            out.move_to(x0, y0)
                .line_to(x1, y0)
                .line_to(x1, y1)
                .line_to(x0, y1)
                .close();
        }
        LineCap::Round => {
            let k = radius * KAPPA_90;
            let cx = center.x;
            let cy = center.y;
            out.move_to(cx + radius, cy)
                .cubic_to(cx + radius, cy + k, cx + k, cy + radius, cx, cy + radius)
                .cubic_to(cx - k, cy + radius, cx - radius, cy + k, cx - radius, cy)
                .cubic_to(cx - radius, cy - k, cx - k, cy - radius, cx, cy - radius)
                .cubic_to(cx + k, cy - radius, cx + radius, cy - k, cx + radius, cy)
                .close();
        }
    }
}

fn emit_cubic_arc(
    center: Point2,
    radius: f64,
    start_angle: f64,
    sweep: f64,
    exact_end: Point2,
    out: &mut VectorPath,
) {
    if sweep.abs() <= 1e-9 {
        out.line_to(exact_end.x, exact_end.y);
        return;
    }
    let segs = ((sweep.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 4);
    let delta = sweep / (segs as f64);
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    for i in 0..segs {
        let a0 = start_angle + delta * (i as f64);
        let a1 = a0 + delta;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();

        let p0 = Point2::new(center.x + radius * c0, center.y + radius * s0);
        let p3 = if i + 1 == segs {
            exact_end
        } else {
            Point2::new(center.x + radius * c1, center.y + radius * s1)
        };

        let c1p = Point2::new(p0.x - alpha * radius * s0, p0.y + alpha * radius * c0);
        let c2p = Point2::new(p3.x + alpha * radius * s1, p3.y - alpha * radius * c1);
        out.cubic_to(c1p.x, c1p.y, c2p.x, c2p.y, p3.x, p3.y);
    }
}

/// Intersect two line segments `(a0, a1)` and `(b0, b1)` only if the intersection lies
/// strictly inside both segments (`t in [0, 1]` and `u in [0, 1]`).
fn intersect_segments_strict(a0: Point2, a1: Point2, b0: Point2, b1: Point2) -> Option<Point2> {
    let r = a1 - a0;
    let s = b1 - b0;
    let denom = r.cross(s);
    if denom.abs() <= 1e-10 {
        return None;
    }
    let qp = b0 - a0;
    let t = qp.cross(s) / denom;
    let u = qp.cross(r) / denom;
    if (-1e-7..=1.0 + 1e-7).contains(&t) && (-1e-7..=1.0 + 1e-7).contains(&u) {
        Some(a0 + r * t.clamp(0.0, 1.0))
    } else {
        None
    }
}
