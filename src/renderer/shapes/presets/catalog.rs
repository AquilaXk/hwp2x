//! 47 ECMA-376 DrawingML Basic & Corner Variant preset shape geometries.

use crate::paint::{FillRule, VectorPath};
use crate::renderer::shapes::presets::{
    AdjustmentValues, ConnectionSite, PresetGeometryResult, PresetShapeKind, append_arc_cubic,
    append_polygon, cardinal_sites, clamp_text_rect, eight_sites, inset_rect_frac, pt_norm,
    regular_polygon_vertices,
};
use crate::units::RectPx;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

const KAPPA: f64 = 0.552_284_749_830_793_6;

#[derive(Debug, Clone, Copy)]
enum CornerStyle {
    Sharp,
    Round(f64),
    Snip(f64),
}

/// Build a closed rectangle with independent sharp, rounded, or chamfer-snipped corners.
fn build_corner_rect(
    b: RectPx,
    tl: CornerStyle,
    tr: CornerStyle,
    br: CornerStyle,
    bl: CornerStyle,
) -> VectorPath {
    let x0 = b.x;
    let y0 = b.y;
    let x1 = b.x + b.width;
    let y1 = b.y + b.height;
    let half_w = b.width * 0.5;
    let half_h = b.height * 0.5;

    let clamp_r = |style: CornerStyle| -> CornerStyle {
        match style {
            CornerStyle::Sharp => CornerStyle::Sharp,
            CornerStyle::Round(r) => {
                let c = r.clamp(0.0, half_w.min(half_h));
                if c <= 1e-6 {
                    CornerStyle::Sharp
                } else {
                    CornerStyle::Round(c)
                }
            }
            CornerStyle::Snip(s) => {
                let c = s.clamp(0.0, half_w.min(half_h));
                if c <= 1e-6 {
                    CornerStyle::Sharp
                } else {
                    CornerStyle::Snip(c)
                }
            }
        }
    };

    let (tl, tr, br, bl) = (clamp_r(tl), clamp_r(tr), clamp_r(br), clamp_r(bl));
    let offset = |s: CornerStyle| match s {
        CornerStyle::Sharp => 0.0,
        CornerStyle::Round(r) | CornerStyle::Snip(r) => r,
    };

    let tl_o = offset(tl);
    let tr_o = offset(tr);
    let br_o = offset(br);
    let bl_o = offset(bl);

    let mut p = VectorPath::with_capacity(14);
    p.move_to(x0 + tl_o, y0);

    // Top edge -> Top-Right corner
    p.line_to(x1 - tr_o, y0);
    match tr {
        CornerStyle::Sharp => {}
        CornerStyle::Snip(s) => {
            p.line_to(x1, y0 + s);
        }
        CornerStyle::Round(r) => {
            let k = r * KAPPA;
            p.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
        }
    }

    // Right edge -> Bottom-Right corner
    p.line_to(x1, y1 - br_o);
    match br {
        CornerStyle::Sharp => {}
        CornerStyle::Snip(s) => {
            p.line_to(x1 - s, y1);
        }
        CornerStyle::Round(r) => {
            let k = r * KAPPA;
            p.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
        }
    }

    // Bottom edge -> Bottom-Left corner
    p.line_to(x0 + bl_o, y1);
    match bl {
        CornerStyle::Sharp => {}
        CornerStyle::Snip(s) => {
            p.line_to(x0, y1 - s);
        }
        CornerStyle::Round(r) => {
            let k = r * KAPPA;
            p.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
        }
    }

    // Left edge -> Top-Left corner
    p.line_to(x0, y0 + tl_o);
    match tl {
        CornerStyle::Sharp => {}
        CornerStyle::Snip(s) => {
            p.line_to(x0 + s, y0);
        }
        CornerStyle::Round(r) => {
            let k = r * KAPPA;
            p.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
        }
    }

    p.close();
    p
}

/// Normalize clockwise positive sweep in radians from `start_deg` to `end_deg`.
fn positive_sweep_rad(start_deg: f64, end_deg: f64) -> (f64, f64) {
    let s = start_deg.rem_euclid(360.0);
    let e = end_deg.rem_euclid(360.0);
    let mut sweep_deg = (e - s).rem_euclid(360.0);
    if sweep_deg < 1e-6 {
        sweep_deg = 360.0;
    }
    (s.to_radians(), sweep_deg.to_radians())
}

/// Build any of the 47 basic / corner-variant preset shapes.
pub fn build_basic_preset(
    kind: PresetShapeKind,
    b: RectPx,
    adj: &AdjustmentValues,
) -> PresetGeometryResult {
    let x0 = b.x;
    let y0 = b.y;
    let w = b.width;
    let h = b.height;
    let x1 = x0 + w;
    let y1 = y0 + h;
    let cx = x0 + w * 0.5;
    let cy = y0 + h * 0.5;
    let ss = w.min(h);

    match kind {
        PresetShapeKind::Rect => PresetGeometryResult {
            path: VectorPath::from_rect(x0, y0, w, h),
            detail_paths: Vec::new(),
            fillable: true,
            fill_rule: FillRule::NonZero,
            text_rect: b,
            connection_sites: eight_sites(b),
        },

        PresetShapeKind::RoundRect => {
            let r = adj.adj(0.16667, 0.0, 0.5) * ss;
            let inset = r * 0.29289;
            PresetGeometryResult {
                path: VectorPath::from_rounded_rect(x0, y0, w, h, r, r),
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + inset, y0 + inset, x1 - inset, y1 - inset),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Snip1Rect => {
            let s = adj.adj(0.16667, 0.0, 0.5) * ss;
            let path = build_corner_rect(
                b,
                CornerStyle::Sharp,
                CornerStyle::Snip(s),
                CornerStyle::Sharp,
                CornerStyle::Sharp,
            );
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0, y0 + s * 0.5, x1 - s * 0.5, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Snip2SameRect => {
            let s1 = adj.adj1(0.16667, 0.0, 0.5) * ss;
            let s2 = adj.adj2(0.0, 0.0, 0.5) * ss;
            let path = build_corner_rect(
                b,
                CornerStyle::Snip(s1),
                CornerStyle::Snip(s1),
                CornerStyle::Snip(s2),
                CornerStyle::Snip(s2),
            );
            let m = s1.max(s2) * 0.5;
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + m, y0 + s1 * 0.5, x1 - m, y1 - s2 * 0.5),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Snip2DiagRect => {
            let s1 = adj.adj1(0.0, 0.0, 0.5) * ss;
            let s2 = adj.adj2(0.16667, 0.0, 0.5) * ss;
            let path = build_corner_rect(
                b,
                CornerStyle::Snip(s1),
                CornerStyle::Snip(s2),
                CornerStyle::Snip(s1),
                CornerStyle::Snip(s2),
            );
            let m = s1.max(s2) * 0.5;
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + m, y0 + m, x1 - m, y1 - m),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::SnipRoundRect => {
            let r1 = adj.adj1(0.16667, 0.0, 0.5) * ss;
            let s2 = adj.adj2(0.16667, 0.0, 0.5) * ss;
            let path = build_corner_rect(
                b,
                CornerStyle::Round(r1),
                CornerStyle::Snip(s2),
                CornerStyle::Sharp,
                CornerStyle::Sharp,
            );
            let top_in = (r1 * 0.29289).max(s2 * 0.5);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + r1 * 0.29289, y0 + top_in, x1 - s2 * 0.5, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Round1Rect => {
            let r = adj.adj(0.16667, 0.0, 0.5) * ss;
            let path = build_corner_rect(
                b,
                CornerStyle::Sharp,
                CornerStyle::Round(r),
                CornerStyle::Sharp,
                CornerStyle::Sharp,
            );
            let inset = r * 0.29289;
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0, y0 + inset, x1 - inset, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Round2SameRect => {
            let r1 = adj.adj1(0.16667, 0.0, 0.5) * ss;
            let r2 = adj.adj2(0.0, 0.0, 0.5) * ss;
            let path = build_corner_rect(
                b,
                CornerStyle::Round(r1),
                CornerStyle::Round(r1),
                CornerStyle::Round(r2),
                CornerStyle::Round(r2),
            );
            let m = r1.max(r2) * 0.29289;
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + m, y0 + r1 * 0.29289, x1 - m, y1 - r2 * 0.29289),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Round2DiagRect => {
            let r1 = adj.adj1(0.16667, 0.0, 0.5) * ss;
            let r2 = adj.adj2(0.0, 0.0, 0.5) * ss;
            let path = build_corner_rect(
                b,
                CornerStyle::Round(r1),
                CornerStyle::Round(r2),
                CornerStyle::Round(r1),
                CornerStyle::Round(r2),
            );
            let m = r1.max(r2) * 0.29289;
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + m, y0 + m, x1 - m, y1 - m),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Ellipse => {
            let rx = w * 0.5;
            let ry = h * 0.5;
            let mut sites = Vec::with_capacity(8);
            for i in 0..8 {
                let deg = (i as f64) * 45.0;
                let rad = deg.to_radians();
                sites.push(ConnectionSite::new(
                    cx + rx * rad.cos(),
                    cy + ry * rad.sin(),
                    deg,
                ));
            }
            PresetGeometryResult {
                path: VectorPath::from_ellipse(cx, cy, rx, ry),
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.14645, 0.14645, 0.14645, 0.14645),
                connection_sites: sites,
            }
        }

        PresetShapeKind::Triangle => {
            let apex_u = adj.adj(0.5, 0.0, 1.0);
            let ax = x0 + w * apex_u;
            let pts = [(ax, y0), (x1, y1), (x0, y1)];
            let mut path = VectorPath::with_capacity(5);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + w * 0.25, y0 + h * 0.5, x0 + w * 0.75, y1),
                connection_sites: vec![
                    ConnectionSite::new(ax, y0, 270.0),
                    ConnectionSite::new((ax + x1) * 0.5, cy, 315.0),
                    ConnectionSite::new(cx, y1, 90.0),
                    ConnectionSite::new((ax + x0) * 0.5, cy, 225.0),
                ],
            }
        }

        PresetShapeKind::RtTriangle => {
            let pts = [(x0, y0), (x1, y1), (x0, y1)];
            let mut path = VectorPath::with_capacity(5);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.08, 0.5, 0.42, 0.08),
                connection_sites: vec![
                    ConnectionSite::new(x0, y0, 270.0),
                    ConnectionSite::new(cx, cy, 315.0),
                    ConnectionSite::new(cx, y1, 90.0),
                    ConnectionSite::new(x0, cy, 180.0),
                ],
            }
        }

        PresetShapeKind::Parallelogram => {
            let max_dx = w * 0.48;
            let dx = (adj.adj(0.25, 0.0, 1.0) * ss).min(max_dx);
            let pts = [(x0 + dx, y0), (x1, y0), (x1 - dx, y1), (x0, y1)];
            let mut path = VectorPath::with_capacity(6);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + dx, y0 + h * 0.1, x1 - dx, y1 - h * 0.1),
                connection_sites: vec![
                    ConnectionSite::new(cx, y0, 270.0),
                    ConnectionSite::new(x1 - dx * 0.5, cy, 0.0),
                    ConnectionSite::new(cx, y1, 90.0),
                    ConnectionSite::new(x0 + dx * 0.5, cy, 180.0),
                ],
            }
        }

        PresetShapeKind::Trapezoid => {
            let dx = (adj.adj(0.25, 0.0, 0.5) * ss).min(w * 0.48);
            let pts = [(x0 + dx, y0), (x1 - dx, y0), (x1, y1), (x0, y1)];
            let mut path = VectorPath::with_capacity(6);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + dx, y0 + h * 0.12, x1 - dx, y1 - h * 0.08),
                connection_sites: vec![
                    ConnectionSite::new(cx, y0, 270.0),
                    ConnectionSite::new(x1 - dx * 0.5, cy, 0.0),
                    ConnectionSite::new(cx, y1, 90.0),
                    ConnectionSite::new(x0 + dx * 0.5, cy, 180.0),
                ],
            }
        }

        PresetShapeKind::Diamond => {
            let pts = [(cx, y0), (x1, cy), (cx, y1), (x0, cy)];
            let mut path = VectorPath::with_capacity(6);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.25, 0.25, 0.25, 0.25),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Pentagon => {
            let pts = regular_polygon_vertices(b, 5, -FRAC_PI_2);
            let mut path = VectorPath::with_capacity(7);
            append_polygon(&mut path, &pts, true);
            let sites = pts
                .iter()
                .enumerate()
                .map(|(i, &(px, py))| {
                    ConnectionSite::new(px, py, (270.0 + i as f64 * 72.0) % 360.0)
                })
                .collect();
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.19, 0.25, 0.19, 0.12),
                connection_sites: sites,
            }
        }

        PresetShapeKind::Hexagon => {
            let dx = (adj.adj(0.25, 0.0, 0.5) * ss).min(w * 0.48);
            let pts = [
                (x0 + dx, y0),
                (x1 - dx, y0),
                (x1, cy),
                (x1 - dx, y1),
                (x0 + dx, y1),
                (x0, cy),
            ];
            let mut path = VectorPath::with_capacity(8);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + dx, y0 + h * 0.08, x1 - dx, y1 - h * 0.08),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Heptagon => {
            let pts = regular_polygon_vertices(b, 7, -FRAC_PI_2);
            let mut path = VectorPath::with_capacity(9);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.18, 0.18, 0.18, 0.14),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Octagon => {
            let d = (adj.adj(0.29289, 0.0, 0.48) * ss)
                .min(w * 0.48)
                .min(h * 0.48);
            let pts = [
                (x0 + d, y0),
                (x1 - d, y0),
                (x1, y0 + d),
                (x1, y1 - d),
                (x1 - d, y1),
                (x0 + d, y1),
                (x0, y1 - d),
                (x0, y0 + d),
            ];
            let mut path = VectorPath::with_capacity(10);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(
                    b,
                    x0 + d * 0.5,
                    y0 + d * 0.5,
                    x1 - d * 0.5,
                    y1 - d * 0.5,
                ),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Decagon => {
            let pts = regular_polygon_vertices(b, 10, -FRAC_PI_2);
            let mut path = VectorPath::with_capacity(12);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.16, 0.16, 0.16, 0.16),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Dodecagon => {
            let pts = regular_polygon_vertices(b, 12, -FRAC_PI_2);
            let mut path = VectorPath::with_capacity(14);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.15, 0.15, 0.15, 0.15),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Pie => {
            let a1 = adj.adj1(0.0, -3600.0, 3600.0);
            let a2 = adj.adj2(270.0, -3600.0, 3600.0);
            let (start_rad, sweep_rad) = positive_sweep_rad(a1, a2);
            let mut path = VectorPath::with_capacity(10);
            path.move_to(cx, cy);
            append_arc_cubic(
                &mut path,
                cx,
                cy,
                w * 0.5,
                h * 0.5,
                start_rad,
                sweep_rad,
                false,
                true,
            );
            path.close();
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.2, 0.2, 0.2, 0.2),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Chord => {
            let a1 = adj.adj1(45.0, -3600.0, 3600.0);
            let a2 = adj.adj2(270.0, -3600.0, 3600.0);
            let (start_rad, sweep_rad) = positive_sweep_rad(a1, a2);
            let mut path = VectorPath::with_capacity(10);
            append_arc_cubic(
                &mut path,
                cx,
                cy,
                w * 0.5,
                h * 0.5,
                start_rad,
                sweep_rad,
                true,
                false,
            );
            path.close();
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.2, 0.2, 0.2, 0.2),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Arc => {
            let a1 = adj.adj1(270.0, -3600.0, 3600.0);
            let a2 = adj.adj2(0.0, -3600.0, 3600.0);
            let (start_rad, sweep_rad) = positive_sweep_rad(a1, a2);
            let mut path = VectorPath::with_capacity(8);
            append_arc_cubic(
                &mut path,
                cx,
                cy,
                w * 0.5,
                h * 0.5,
                start_rad,
                sweep_rad,
                true,
                false,
            );
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: false,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.2, 0.2, 0.2, 0.2),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::BlockArc => {
            let a1 = adj.adj1(180.0, -3600.0, 3600.0);
            let a2 = adj.adj2(0.0, -3600.0, 3600.0);
            let thickness = adj.adj3(0.25, 0.02, 0.49);
            let (start_rad, sweep_rad) = positive_sweep_rad(a1, a2);
            let rx_out = w * 0.5;
            let ry_out = h * 0.5;
            let rx_in = (rx_out - ss * thickness).max(rx_out * 0.05);
            let ry_in = (ry_out - ss * thickness).max(ry_out * 0.05);

            let mut path = VectorPath::with_capacity(16);
            append_arc_cubic(
                &mut path, cx, cy, rx_out, ry_out, start_rad, sweep_rad, true, false,
            );
            append_arc_cubic(
                &mut path,
                cx,
                cy,
                rx_in,
                ry_in,
                start_rad + sweep_rad,
                -sweep_rad,
                false,
                true,
            );
            path.close();

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.2, 0.2, 0.2, 0.2),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Donut => {
            let t = adj.adj(0.25, 0.02, 0.48) * ss;
            let rx_out = w * 0.5;
            let ry_out = h * 0.5;
            let rx_in = (rx_out - t).max(rx_out * 0.05);
            let ry_in = (ry_out - t).max(ry_out * 0.05);

            let mut path = VectorPath::with_capacity(14);
            append_arc_cubic(&mut path, cx, cy, rx_out, ry_out, 0.0, TAU, true, false);
            path.close();
            // Inner hole with opposite winding so both NonZero and EvenOdd cut out the center.
            append_arc_cubic(&mut path, cx, cy, rx_in, ry_in, 0.0, -TAU, true, false);
            path.close();

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::EvenOdd,
                text_rect: inset_rect_frac(b, 0.2, 0.2, 0.2, 0.2),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Frame => {
            let t = adj.adj(0.125, 0.02, 0.48) * ss;
            let ix0 = x0 + t;
            let iy0 = y0 + t;
            let ix1 = (x1 - t).max(ix0 + 1e-3);
            let iy1 = (y1 - t).max(iy0 + 1e-3);

            let mut path = VectorPath::with_capacity(12);
            // Outer CW
            append_polygon(&mut path, &[(x0, y0), (x1, y0), (x1, y1), (x0, y1)], true);
            // Inner CCW
            append_polygon(
                &mut path,
                &[(ix0, iy0), (ix0, iy1), (ix1, iy1), (ix1, iy0)],
                true,
            );

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::EvenOdd,
                text_rect: clamp_text_rect(b, ix0, iy0, ix1, iy1),
                connection_sites: eight_sites(b),
            }
        }

        PresetShapeKind::HalfFrame => {
            let t_top = (adj.adj1(0.33333, 0.05, 0.85) * ss).min(h * 0.85);
            let t_left = (adj.adj2(0.33333, 0.05, 0.85) * ss).min(w * 0.85);
            let pts = [
                (x0, y0),
                (x1, y0),
                (x1 - t_top.min(w - t_left), y0 + t_top),
                (x0 + t_left, y0 + t_top),
                (x0 + t_left, y1 - t_left.min(h - t_top)),
                (x0, y1),
            ];
            let mut path = VectorPath::with_capacity(8);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0, y0, x1 - t_top * 0.5, y0 + t_top),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Corner => {
            let t_bot = (adj.adj1(0.5, 0.05, 0.9) * ss).min(h * 0.9);
            let t_left = (adj.adj2(0.5, 0.05, 0.9) * ss).min(w * 0.9);
            let pts = [
                (x0, y0),
                (x0 + t_left, y0),
                (x0 + t_left, y1 - t_bot),
                (x1, y1 - t_bot),
                (x1, y1),
                (x0, y1),
            ];
            let mut path = VectorPath::with_capacity(8);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0, y1 - t_bot, x1, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::DiagStripe => {
            let f = adj.adj(0.5, 0.05, 0.95);
            let pts = [(x0 + w * f, y0), (x1, y0), (x0, y1), (x0, y0 + h * f)];
            let mut path = VectorPath::with_capacity(6);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.15, 0.15, 0.4, 0.4),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Can => {
            let cap_h = (adj.adj(0.25, 0.05, 0.45) * ss).min(h * 0.45);
            let ry = cap_h * 0.5;
            let rx = w * 0.5;
            let top_cy = y0 + ry;
            let bot_cy = y1 - ry;

            // Outer closed cylinder silhouette
            let mut path = VectorPath::with_capacity(14);
            append_arc_cubic(&mut path, cx, top_cy, rx, ry, PI, PI, true, false);
            path.line_to(x1, bot_cy);
            append_arc_cubic(&mut path, cx, bot_cy, rx, ry, 0.0, PI, false, false);
            path.close();

            // Front rim of the top cap as detail path
            let mut rim = VectorPath::with_capacity(6);
            append_arc_cubic(&mut rim, cx, top_cy, rx, ry, 0.0, PI, true, false);

            PresetGeometryResult {
                path,
                detail_paths: vec![rim],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + w * 0.05, y0 + cap_h, x1 - w * 0.05, y1 - ry),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Cube => {
            let d = (adj.adj(0.25, 0.05, 0.45) * ss).min(w * 0.45).min(h * 0.45);
            // Outer silhouette hexagon
            let mut path = VectorPath::with_capacity(8);
            append_polygon(
                &mut path,
                &[
                    (x0, y0 + d),
                    (x0 + d, y0),
                    (x1, y0),
                    (x1, y1 - d),
                    (x1 - d, y1),
                    (x0, y1),
                ],
                true,
            );
            // Interior 3D crease lines (front top edge, front right edge, top-right depth edge)
            let mut creases = VectorPath::with_capacity(7);
            creases
                .move_to(x0, y0 + d)
                .line_to(x1 - d, y0 + d)
                .line_to(x1, y0)
                .move_to(x1 - d, y0 + d)
                .line_to(x1 - d, y1);

            PresetGeometryResult {
                path,
                detail_paths: vec![creases],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0, y0 + d, x1 - d, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Bevel => {
            let d = (adj.adj(0.125, 0.02, 0.45) * ss)
                .min(w * 0.45)
                .min(h * 0.45);
            let path = VectorPath::from_rect(x0, y0, w, h);
            let mut detail = VectorPath::with_capacity(18);
            // Inner face + 4 diagonal miter ridges
            append_polygon(
                &mut detail,
                &[
                    (x0 + d, y0 + d),
                    (x1 - d, y0 + d),
                    (x1 - d, y1 - d),
                    (x0 + d, y1 - d),
                ],
                true,
            );
            detail
                .move_to(x0, y0)
                .line_to(x0 + d, y0 + d)
                .move_to(x1, y0)
                .line_to(x1 - d, y0 + d)
                .move_to(x1, y1)
                .line_to(x1 - d, y1 - d)
                .move_to(x0, y1)
                .line_to(x0 + d, y1 - d);

            PresetGeometryResult {
                path,
                detail_paths: vec![detail],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + d, y0 + d, x1 - d, y1 - d),
                connection_sites: eight_sites(b),
            }
        }

        PresetShapeKind::FoldedCorner => {
            let d = (adj.adj(0.16667, 0.02, 0.48) * ss)
                .min(w * 0.48)
                .min(h * 0.48);
            let mut path = VectorPath::with_capacity(7);
            append_polygon(
                &mut path,
                &[(x0, y0), (x1, y0), (x1, y1 - d), (x1 - d, y1), (x0, y1)],
                true,
            );
            // Folded triangular flap crease
            let mut flap = VectorPath::with_capacity(5);
            flap.move_to(x1 - d, y1)
                .line_to(x1 - d * 0.8, y1 - d * 0.8)
                .line_to(x1, y1 - d);

            PresetGeometryResult {
                path,
                detail_paths: vec![flap],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0, y0, x1, y1 - d),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::SmileyFace => {
            let smile_adj = adj.adj(0.04653, -0.16, 0.16);
            let path = VectorPath::from_ellipse(cx, cy, w * 0.5, h * 0.5);

            // Eyes
            let eye_rx = w * 0.052;
            let eye_ry = h * 0.052;
            let left_eye = VectorPath::from_ellipse(x0 + w * 0.34, y0 + h * 0.36, eye_rx, eye_ry);
            let right_eye = VectorPath::from_ellipse(x0 + w * 0.66, y0 + h * 0.36, eye_rx, eye_ry);

            // Mouth curve
            let mouth_y = y0 + h * (0.68 - smile_adj * 0.4);
            let ctrl_y = y0 + h * (0.68 + smile_adj * 1.8);
            let mut mouth = VectorPath::with_capacity(3);
            mouth
                .move_to(x0 + w * 0.28, mouth_y)
                .quad_to(cx, ctrl_y, x0 + w * 0.72, mouth_y);

            PresetGeometryResult {
                path,
                detail_paths: vec![left_eye, right_eye, mouth],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.15, 0.15, 0.15, 0.15),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Heart => {
            let mut path = VectorPath::with_capacity(8);
            let (tx, ty) = pt_norm(b, 0.5, 0.25);
            let (bx, by) = pt_norm(b, 0.5, 1.0);
            path.move_to(tx, ty);
            // Right lobe
            let (c1x, c1y) = pt_norm(b, 0.64, -0.05);
            let (c2x, c2y) = pt_norm(b, 1.02, 0.05);
            let (rx, ry) = pt_norm(b, 0.98, 0.38);
            path.cubic_to(c1x, c1y, c2x, c2y, rx, ry);
            // Right lower taper to bottom tip
            let (c3x, c3y) = pt_norm(b, 0.95, 0.66);
            let (c4x, c4y) = pt_norm(b, 0.65, 0.84);
            path.cubic_to(c3x, c3y, c4x, c4y, bx, by);
            // Left lower taper up to left lobe
            let (c5x, c5y) = pt_norm(b, 0.35, 0.84);
            let (c6x, c6y) = pt_norm(b, 0.05, 0.66);
            let (lx, ly) = pt_norm(b, 0.02, 0.38);
            path.cubic_to(c5x, c5y, c6x, c6y, lx, ly);
            // Left lobe back to top cleft
            let (c7x, c7y) = pt_norm(b, -0.02, 0.05);
            let (c8x, c8y) = pt_norm(b, 0.36, -0.05);
            path.cubic_to(c7x, c7y, c8x, c8y, tx, ty);
            path.close();

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.22, 0.24, 0.22, 0.34),
                connection_sites: vec![
                    ConnectionSite::new(tx, ty, 270.0),
                    ConnectionSite::new(x1, y0 + h * 0.38, 0.0),
                    ConnectionSite::new(bx, by, 90.0),
                    ConnectionSite::new(x0, y0 + h * 0.38, 180.0),
                ],
            }
        }

        PresetShapeKind::LightningBolt => {
            let norm_pts = [
                (0.39, 0.0),
                (0.57, 0.35),
                (0.49, 0.39),
                (0.76, 0.66),
                (0.67, 0.70),
                (1.0, 1.0),
                (0.42, 0.74),
                (0.51, 0.70),
                (0.20, 0.48),
                (0.30, 0.43),
                (0.0, 0.18),
            ];
            let pts: Vec<(f64, f64)> = norm_pts.iter().map(|&(u, v)| pt_norm(b, u, v)).collect();
            let mut path = VectorPath::with_capacity(pts.len() + 2);
            append_polygon(&mut path, &pts, true);

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.28, 0.32, 0.32, 0.32),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Sun => {
            let ray_frac = adj.adj(0.25, 0.1, 0.45);
            let core_frac = (0.5 - ray_frac).max(0.08);
            let core_rx = w * core_frac;
            let core_ry = h * core_frac;

            let mut path = VectorPath::from_ellipse(cx, cy, core_rx, core_ry);

            // 8 radial triangular sun rays
            let ray_inner_r = core_frac + ray_frac * 0.18;
            let half_angle = 0.16_f64;
            for i in 0..8 {
                let a = (i as f64) * (PI / 4.0);
                let tip = (cx + w * 0.5 * a.cos(), cy + h * 0.5 * a.sin());
                let p1 = (
                    cx + w * ray_inner_r * (a - half_angle).cos(),
                    cy + h * ray_inner_r * (a - half_angle).sin(),
                );
                let p2 = (
                    cx + w * ray_inner_r * (a + half_angle).cos(),
                    cy + h * ray_inner_r * (a + half_angle).sin(),
                );
                append_polygon(&mut path, &[p1, tip, p2], true);
            }

            let ti = 0.5 - core_frac * 0.7;
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, ti, ti, ti, ti),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Moon => {
            let thickness = adj.adj(0.5, 0.1, 0.9);
            let rx_outer = w;
            let ry_outer = h * 0.5;
            let rx_inner = w * (1.0 - thickness).max(0.08);

            let mut path = VectorPath::with_capacity(10);
            // Outer left semicircle from top-right (x1, y0) counter-clockwise around left to bottom-right (x1, y1)
            append_arc_cubic(
                &mut path, x1, cy, rx_outer, ry_outer, -FRAC_PI_2, -PI, true, false,
            );
            // Inner concave arc returning clockwise from (x1, y1) up to (x1, y0)
            append_arc_cubic(
                &mut path, x1, cy, rx_inner, ry_outer, FRAC_PI_2, PI, false, false,
            );
            path.close();

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(
                    b,
                    0.08,
                    0.25,
                    (1.0 - thickness * 0.7).clamp(0.25, 0.45),
                    0.25,
                ),
                connection_sites: vec![
                    ConnectionSite::new(x1, y0, 270.0),
                    ConnectionSite::new(x1 - rx_inner, cy, 0.0),
                    ConnectionSite::new(x1, y1, 90.0),
                    ConnectionSite::new(x0, cy, 180.0),
                ],
            }
        }

        PresetShapeKind::Cloud => {
            type CubicPuff = ((f64, f64), (f64, f64), (f64, f64));
            let mut path = VectorPath::with_capacity(20);
            let puffs: [CubicPuff; 9] = [
                ((0.02, 0.36), (0.04, 0.16), (0.18, 0.18)),
                ((0.20, 0.02), (0.40, 0.0), (0.48, 0.12)),
                ((0.56, 0.0), (0.76, 0.02), (0.80, 0.20)),
                ((0.96, 0.22), (1.02, 0.40), (0.94, 0.54)),
                ((1.02, 0.68), (0.92, 0.86), (0.76, 0.84)),
                ((0.72, 0.98), (0.54, 1.0), (0.46, 0.88)),
                ((0.36, 1.0), (0.18, 0.96), (0.16, 0.82)),
                ((0.02, 0.82), (-0.02, 0.66), (0.06, 0.56)),
                ((0.0, 0.48), (0.01, 0.40), (0.08, 0.36)),
            ];
            let (sx, sy) = pt_norm(b, 0.08, 0.36);
            path.move_to(sx, sy);
            for &(c1, c2, end) in &puffs {
                let p1 = pt_norm(b, c1.0, c1.1);
                let p2 = pt_norm(b, c2.0, c2.1);
                let pe = pt_norm(b, end.0, end.1);
                path.cubic_to(p1.0, p1.1, p2.0, p2.1, pe.0, pe.1);
            }
            path.close();

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.16, 0.2, 0.16, 0.2),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Plaque => {
            let r = (adj.adj(0.16667, 0.02, 0.48) * ss)
                .min(w * 0.48)
                .min(h * 0.48);
            let mut path = VectorPath::with_capacity(14);
            // Top edge
            path.move_to(x0 + r, y0).line_to(x1 - r, y0);
            // Top-right concave quarter circle centered at (x1, y0)
            append_arc_cubic(&mut path, x1, y0, r, r, PI, -FRAC_PI_2, false, false);
            // Right edge
            path.line_to(x1, y1 - r);
            // Bottom-right concave quarter circle centered at (x1, y1)
            append_arc_cubic(
                &mut path, x1, y1, r, r, -FRAC_PI_2, -FRAC_PI_2, false, false,
            );
            // Bottom edge
            path.line_to(x0 + r, y1);
            // Bottom-left concave quarter circle centered at (x0, y1)
            append_arc_cubic(&mut path, x0, y1, r, r, 0.0, -FRAC_PI_2, false, false);
            // Left edge
            path.line_to(x0, y0 + r);
            // Top-left concave quarter circle centered at (x0, y0)
            append_arc_cubic(&mut path, x0, y0, r, r, FRAC_PI_2, -FRAC_PI_2, false, false);
            path.close();

            let inset = r * std::f64::consts::FRAC_1_SQRT_2;
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + inset, y0 + inset, x1 - inset, y1 - inset),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::BracketPair => {
            let r = (adj.adj(0.16667, 0.02, 0.48) * ss)
                .min(w * 0.45)
                .min(h * 0.48);
            let mut path = VectorPath::with_capacity(14);
            // Left bracket
            path.move_to(x0 + r, y1);
            append_arc_cubic(
                &mut path,
                x0 + r,
                y1 - r,
                r,
                r,
                FRAC_PI_2,
                FRAC_PI_2,
                false,
                false,
            );
            path.line_to(x0, y0 + r);
            append_arc_cubic(&mut path, x0 + r, y0 + r, r, r, PI, FRAC_PI_2, false, false);
            // Right bracket
            path.move_to(x1 - r, y0);
            append_arc_cubic(
                &mut path,
                x1 - r,
                y0 + r,
                r,
                r,
                -FRAC_PI_2,
                FRAC_PI_2,
                false,
                false,
            );
            path.line_to(x1, y1 - r);
            append_arc_cubic(
                &mut path,
                x1 - r,
                y1 - r,
                r,
                r,
                0.0,
                FRAC_PI_2,
                false,
                false,
            );

            let inset = r * 0.35;
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: false,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + inset, y0 + inset, x1 - inset, y1 - inset),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::BracePair => {
            let r = (adj.adj(0.08333, 0.02, 0.24) * ss)
                .min(w * 0.24)
                .min(h * 0.24);
            let mut path = VectorPath::with_capacity(22);
            // Left curly brace
            append_left_brace(&mut path, x0, y0, x0 + r * 2.0, y1, cy, r);
            // Right curly brace
            append_right_brace(&mut path, x1 - r * 2.0, y0, x1, y1, cy, r);

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: false,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + r * 2.0, y0 + r, x1 - r * 2.0, y1 - r),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::LeftBrace => {
            let r = (adj.adj1(0.08333, 0.02, 0.24) * h)
                .min(w * 0.5)
                .min(h * 0.24);
            let tip_y = y0 + h * adj.adj2(0.5, 0.25, 0.75);
            let mut path = VectorPath::with_capacity(12);
            append_left_brace(&mut path, x0, y0, x1, y1, tip_y, r);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: false,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.35, 0.08, 0.05, 0.08),
                connection_sites: vec![
                    ConnectionSite::new(x1, y0, 270.0),
                    ConnectionSite::new(x0, tip_y, 180.0),
                    ConnectionSite::new(x1, y1, 90.0),
                ],
            }
        }

        PresetShapeKind::RightBrace => {
            let r = (adj.adj1(0.08333, 0.02, 0.24) * h)
                .min(w * 0.5)
                .min(h * 0.24);
            let tip_y = y0 + h * adj.adj2(0.5, 0.25, 0.75);
            let mut path = VectorPath::with_capacity(12);
            append_right_brace(&mut path, x0, y0, x1, y1, tip_y, r);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: false,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.05, 0.08, 0.35, 0.08),
                connection_sites: vec![
                    ConnectionSite::new(x0, y0, 270.0),
                    ConnectionSite::new(x1, tip_y, 0.0),
                    ConnectionSite::new(x0, y1, 90.0),
                ],
            }
        }

        PresetShapeKind::LeftBracket => {
            let r = (adj.adj(0.08333, 0.02, 0.48) * h).min(w).min(h * 0.48);
            let mut path = VectorPath::with_capacity(8);
            path.move_to(x1, y1);
            append_arc_cubic(
                &mut path,
                x1,
                y1 - r,
                w,
                r,
                FRAC_PI_2,
                FRAC_PI_2,
                false,
                false,
            );
            path.line_to(x0, y0 + r);
            append_arc_cubic(&mut path, x1, y0 + r, w, r, PI, FRAC_PI_2, false, false);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: false,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.2, 0.08, 0.05, 0.08),
                connection_sites: vec![
                    ConnectionSite::new(x1, y0, 270.0),
                    ConnectionSite::new(x0, cy, 180.0),
                    ConnectionSite::new(x1, y1, 90.0),
                ],
            }
        }

        PresetShapeKind::RightBracket => {
            let r = (adj.adj(0.08333, 0.02, 0.48) * h).min(w).min(h * 0.48);
            let mut path = VectorPath::with_capacity(8);
            path.move_to(x0, y0);
            append_arc_cubic(
                &mut path,
                x0,
                y0 + r,
                w,
                r,
                -FRAC_PI_2,
                FRAC_PI_2,
                false,
                false,
            );
            path.line_to(x1, y1 - r);
            append_arc_cubic(&mut path, x0, y1 - r, w, r, 0.0, FRAC_PI_2, false, false);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: false,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.05, 0.08, 0.2, 0.08),
                connection_sites: vec![
                    ConnectionSite::new(x0, y0, 270.0),
                    ConnectionSite::new(x1, cy, 0.0),
                    ConnectionSite::new(x0, y1, 90.0),
                ],
            }
        }

        _ => unreachable!("non-basic preset routed to catalog::build_basic_preset"),
    }
}

fn append_left_brace(
    path: &mut VectorPath,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    tip_y: f64,
    r_y: f64,
) {
    let mid_x = (x0 + x1) * 0.5;
    let rx = (x1 - x0) * 0.5;
    let r_top = r_y.min((tip_y - y0) * 0.49).max(1e-3);
    let r_bot = r_y.min((y1 - tip_y) * 0.49).max(1e-3);

    path.move_to(x1, y0);
    append_arc_cubic(
        path,
        x1,
        y0 + r_top,
        rx,
        r_top,
        -FRAC_PI_2,
        -FRAC_PI_2,
        false,
        false,
    );
    path.line_to(mid_x, tip_y - r_top);
    append_arc_cubic(
        path,
        x0,
        tip_y - r_top,
        rx,
        r_top,
        0.0,
        FRAC_PI_2,
        false,
        false,
    );
    append_arc_cubic(
        path,
        x0,
        tip_y + r_bot,
        rx,
        r_bot,
        -FRAC_PI_2,
        FRAC_PI_2,
        false,
        false,
    );
    path.line_to(mid_x, y1 - r_bot);
    append_arc_cubic(
        path,
        x1,
        y1 - r_bot,
        rx,
        r_bot,
        PI,
        -FRAC_PI_2,
        false,
        false,
    );
}

fn append_right_brace(
    path: &mut VectorPath,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    tip_y: f64,
    r_y: f64,
) {
    let mid_x = (x0 + x1) * 0.5;
    let rx = (x1 - x0) * 0.5;
    let r_top = r_y.min((tip_y - y0) * 0.49).max(1e-3);
    let r_bot = r_y.min((y1 - tip_y) * 0.49).max(1e-3);

    path.move_to(x0, y0);
    append_arc_cubic(
        path,
        x0,
        y0 + r_top,
        rx,
        r_top,
        -FRAC_PI_2,
        FRAC_PI_2,
        false,
        false,
    );
    path.line_to(mid_x, tip_y - r_top);
    append_arc_cubic(
        path,
        x1,
        tip_y - r_top,
        rx,
        r_top,
        PI,
        -FRAC_PI_2,
        false,
        false,
    );
    append_arc_cubic(
        path,
        x1,
        tip_y + r_bot,
        rx,
        r_bot,
        -FRAC_PI_2,
        -FRAC_PI_2,
        false,
        false,
    );
    path.line_to(mid_x, y1 - r_bot);
    append_arc_cubic(
        path,
        x0,
        y1 - r_bot,
        rx,
        r_bot,
        0.0,
        FRAC_PI_2,
        false,
        false,
    );
}
