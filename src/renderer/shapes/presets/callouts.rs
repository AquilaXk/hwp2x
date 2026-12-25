//! 13 ECMA-376 DrawingML Callout & Mathematical Operator preset shape geometries.

use crate::paint::{FillRule, VectorPath};
use crate::renderer::shapes::presets::{
    AdjustmentValues, ConnectionSite, PresetGeometryResult, PresetShapeKind, append_arc_cubic,
    append_polygon, cardinal_sites, clamp_text_rect, inset_rect_frac, pt_norm,
};
use crate::units::RectPx;
use std::f64::consts::TAU;

const KAPPA: f64 = 0.552_284_749_830_793_6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WedgeSide {
    Top,
    Right,
    Bottom,
    Left,
}

fn determine_wedge_side(dx_norm: f64, dy_norm: f64) -> WedgeSide {
    if dx_norm.abs() > dy_norm.abs() {
        if dx_norm >= 0.0 {
            WedgeSide::Right
        } else {
            WedgeSide::Left
        }
    } else if dy_norm >= 0.0 {
        WedgeSide::Bottom
    } else {
        WedgeSide::Top
    }
}

/// Build a closed rectangle (with optional corner radius `r`) seamlessly spliced with a triangular
/// callout wedge pointing to `(tip_x, tip_y)`.
fn build_wedge_box_path(b: RectPx, r: f64, tip_x: f64, tip_y: f64) -> VectorPath {
    let x0 = b.x;
    let y0 = b.y;
    let x1 = b.x + b.width;
    let y1 = b.y + b.height;
    let cx = x0 + b.width * 0.5;
    let cy = y0 + b.height * 0.5;
    let r = r.clamp(0.0, b.width.min(b.height) * 0.45);
    let k = r * KAPPA;

    let dx_norm = (tip_x - cx) / b.width.max(1e-6);
    let dy_norm = (tip_y - cy) / b.height.max(1e-6);
    let side = determine_wedge_side(dx_norm, dy_norm);

    let span_x = (b.width - 2.0 * r).max(0.0);
    let span_y = (b.height - 2.0 * r).max(0.0);
    let base_half_x = (span_x * 0.14).max(1e-3);
    let base_half_y = (span_y * 0.14).max(1e-3);

    // Anchor center along the chosen edge biased softly toward the tip coordinate.
    let anchor_x = (cx + (tip_x - cx) * 0.35).clamp(x0 + r + base_half_x, x1 - r - base_half_x);
    let anchor_y = (cy + (tip_y - cy) * 0.35).clamp(y0 + r + base_half_y, y1 - r - base_half_y);

    let mut p = VectorPath::with_capacity(18);
    p.move_to(x0 + r, y0);

    // Top edge
    if side == WedgeSide::Top && span_x > 2.0 * base_half_x {
        p.line_to(anchor_x - base_half_x, y0)
            .line_to(tip_x, tip_y)
            .line_to(anchor_x + base_half_x, y0);
    }
    p.line_to(x1 - r, y0);
    if r > 1e-6 {
        p.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
    }

    // Right edge
    if side == WedgeSide::Right && span_y > 2.0 * base_half_y {
        p.line_to(x1, anchor_y - base_half_y)
            .line_to(tip_x, tip_y)
            .line_to(x1, anchor_y + base_half_y);
    }
    p.line_to(x1, y1 - r);
    if r > 1e-6 {
        p.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    }

    // Bottom edge
    if side == WedgeSide::Bottom && span_x > 2.0 * base_half_x {
        p.line_to(anchor_x + base_half_x, y1)
            .line_to(tip_x, tip_y)
            .line_to(anchor_x - base_half_x, y1);
    }
    p.line_to(x0 + r, y1);
    if r > 1e-6 {
        p.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
    }

    // Left edge
    if side == WedgeSide::Left && span_y > 2.0 * base_half_y {
        p.line_to(x0, anchor_y + base_half_y)
            .line_to(tip_x, tip_y)
            .line_to(x0, anchor_y - base_half_y);
    }
    p.line_to(x0, y0 + r);
    if r > 1e-6 {
        p.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
    }

    p.close();
    p
}

/// Build any of the 13 Callout or Math Operator preset shapes.
pub fn build_callout_or_math_preset(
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
        PresetShapeKind::WedgeRectCallout => {
            let tip_x = cx + w * adj.adj1(-0.20833, -3.0, 3.0);
            let tip_y = cy + h * adj.adj2(0.625, -3.0, 3.0);
            let path = build_wedge_box_path(b, 0.0, tip_x, tip_y);
            let mut sites = cardinal_sites(b);
            sites.push(ConnectionSite::new(tip_x, tip_y, 90.0));
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: b,
                connection_sites: sites,
            }
        }

        PresetShapeKind::WedgeRoundRectCallout => {
            let tip_x = cx + w * adj.adj1(-0.20833, -3.0, 3.0);
            let tip_y = cy + h * adj.adj2(0.625, -3.0, 3.0);
            let r = adj.adj3(0.16667, 0.0, 0.45) * ss;
            let path = build_wedge_box_path(b, r, tip_x, tip_y);
            let inset = r * 0.29289;
            let mut sites = cardinal_sites(b);
            sites.push(ConnectionSite::new(tip_x, tip_y, 90.0));
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + inset, y0 + inset, x1 - inset, y1 - inset),
                connection_sites: sites,
            }
        }

        PresetShapeKind::WedgeEllipseCallout => {
            let tip_x = cx + w * adj.adj1(-0.20833, -3.0, 3.0);
            let tip_y = cy + h * adj.adj2(0.625, -3.0, 3.0);
            let rx = w * 0.5;
            let ry = h * 0.5;
            let base_angle = ((tip_y - cy) / ry.max(1e-6)).atan2((tip_x - cx) / rx.max(1e-6));
            let gap = 0.22_f64;
            let start_angle = base_angle + gap;
            let sweep = TAU - 2.0 * gap;

            let mut path = VectorPath::with_capacity(14);
            append_arc_cubic(&mut path, cx, cy, rx, ry, start_angle, sweep, true, false);
            path.line_to(tip_x, tip_y).close();

            let mut sites = cardinal_sites(b);
            sites.push(ConnectionSite::new(
                tip_x,
                tip_y,
                base_angle.to_degrees().rem_euclid(360.0),
            ));
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.14645, 0.14645, 0.14645, 0.14645),
                connection_sites: sites,
            }
        }

        PresetShapeKind::CloudCallout => {
            let tip_x = cx + w * adj.adj1(-0.35, -3.0, 3.0);
            let tip_y = cy + h * adj.adj2(0.72, -3.0, 3.0);

            // Fluffy cloud main body
            type CubicPuff = ((f64, f64), (f64, f64), (f64, f64));
            let mut path = VectorPath::with_capacity(32);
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

            // 3 descending thought bubbles from edge toward tip
            let bubble_specs: [(f64, f64); 3] = [(0.56, 0.085), (0.76, 0.058), (0.94, 0.036)];
            for &(t, rad_frac) in &bubble_specs {
                let bx = cx + (tip_x - cx) * t;
                let by = cy + (tip_y - cy) * t;
                let r = ss * rad_frac;
                append_arc_cubic(&mut path, bx, by, r, r, 0.0, TAU, true, false);
                path.close();
            }

            let mut sites = cardinal_sites(b);
            sites.push(ConnectionSite::new(tip_x, tip_y, 90.0));
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.16, 0.2, 0.16, 0.2),
                connection_sites: sites,
            }
        }

        PresetShapeKind::AccentCallout1 => {
            // Single-segment straight leader line + vertical accent bar
            let attach_y = y0 + h * adj.adj1(0.1875, -2.0, 3.0);
            let attach_x = x0 + w * adj.adj2(-0.08333, -3.0, 4.0);
            let tip_y = y0 + h * adj.adj3(1.125, -3.0, 4.0);
            let tip_x = x0 + w * adj.adj4(-0.38333, -3.0, 4.0);

            let path = VectorPath::from_rect(x0, y0, w, h);
            let accent_x = if attach_x < cx { x0 } else { x1 };
            let mut detail = VectorPath::with_capacity(6);
            // Vertical accent bar along the box side
            detail.move_to(accent_x, y0).line_to(accent_x, y1);
            // Single straight callout leader
            detail.move_to(attach_x, attach_y).line_to(tip_x, tip_y);

            let mut sites = cardinal_sites(b);
            sites.push(ConnectionSite::new(tip_x, tip_y, 180.0));
            PresetGeometryResult {
                path,
                detail_paths: vec![detail],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: b,
                connection_sites: sites,
            }
        }

        PresetShapeKind::AccentCallout2 => {
            // Two-segment elbow leader line + vertical accent bar
            let p1_y = y0 + h * adj.adj1(0.1875, -2.0, 3.0);
            let p1_x = x0 + w * adj.adj2(-0.08333, -3.0, 4.0);
            let p2_y = y0 + h * adj.adj3(0.1875, -3.0, 4.0);
            let p2_x = x0 + w * adj.adj4(-0.25, -3.0, 4.0);
            let tip_y = y0 + h * adj.get_clamped("adj5", 1.125, -3.0, 4.0);
            let tip_x = x0 + w * adj.get_clamped("adj6", -0.45, -3.0, 4.0);

            let path = VectorPath::from_rect(x0, y0, w, h);
            let accent_x = if p1_x < cx { x0 } else { x1 };
            let mut detail = VectorPath::with_capacity(8);
            detail.move_to(accent_x, y0).line_to(accent_x, y1);
            detail
                .move_to(p1_x, p1_y)
                .line_to(p2_x, p2_y)
                .line_to(tip_x, tip_y);

            let mut sites = cardinal_sites(b);
            sites.push(ConnectionSite::new(tip_x, tip_y, 180.0));
            PresetGeometryResult {
                path,
                detail_paths: vec![detail],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: b,
                connection_sites: sites,
            }
        }

        PresetShapeKind::AccentCallout3 => {
            // Three-segment leader line + vertical accent bar
            let p1_y = y0 + h * adj.adj1(0.1875, -2.0, 3.0);
            let p1_x = x0 + w * adj.adj2(-0.08333, -3.0, 4.0);
            let p2_y = y0 + h * adj.adj3(0.1875, -3.0, 4.0);
            let p2_x = x0 + w * adj.adj4(-0.22, -3.0, 4.0);
            let p3_y = y0 + h * adj.get_clamped("adj5", 0.72, -3.0, 4.0);
            let p3_x = x0 + w * adj.get_clamped("adj6", -0.22, -3.0, 4.0);
            let tip_y = y0 + h * adj.get_clamped("adj7", 1.125, -3.0, 4.0);
            let tip_x = x0 + w * adj.get_clamped("adj8", -0.45, -3.0, 4.0);

            let path = VectorPath::from_rect(x0, y0, w, h);
            let accent_x = if p1_x < cx { x0 } else { x1 };
            let mut detail = VectorPath::with_capacity(10);
            detail.move_to(accent_x, y0).line_to(accent_x, y1);
            detail
                .move_to(p1_x, p1_y)
                .line_to(p2_x, p2_y)
                .line_to(p3_x, p3_y)
                .line_to(tip_x, tip_y);

            let mut sites = cardinal_sites(b);
            sites.push(ConnectionSite::new(tip_x, tip_y, 180.0));
            PresetGeometryResult {
                path,
                detail_paths: vec![detail],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: b,
                connection_sites: sites,
            }
        }

        // ── 6 Mathematical Operator Shapes ───────────────────────────────────
        PresetShapeKind::MathPlus => {
            let t = adj.adj1(0.23522, 0.05, 0.85) * ss;
            let ht = t * 0.5;
            let margin_x = w * 0.13;
            let margin_y = h * 0.13;
            let lx = x0 + margin_x;
            let rx = x1 - margin_x;
            let ty = y0 + margin_y;
            let by = y1 - margin_y;
            let pts = [
                (cx - ht, ty),
                (cx + ht, ty),
                (cx + ht, cy - ht),
                (rx, cy - ht),
                (rx, cy + ht),
                (cx + ht, cy + ht),
                (cx + ht, by),
                (cx - ht, by),
                (cx - ht, cy + ht),
                (lx, cy + ht),
                (lx, cy - ht),
                (cx - ht, cy - ht),
            ];
            let mut path = VectorPath::with_capacity(14);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, lx, cy - ht, rx, cy + ht),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::MathMinus => {
            let t = adj.adj1(0.23522, 0.05, 0.85) * h;
            let ht = t * 0.5;
            let margin_x = w * 0.13;
            let lx = x0 + margin_x;
            let rx = x1 - margin_x;
            let path = VectorPath::from_rect(lx, cy - ht, rx - lx, t);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, lx, cy - ht, rx, cy + ht),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::MathMultiply => {
            let t = adj.adj1(0.23522, 0.05, 0.6) * ss;
            let half_len = ss * 0.42;
            let half_t = t * 0.5;
            let diag = std::f64::consts::FRAC_1_SQRT_2;
            // Rotate a symmetric cross by 45 degrees about (cx, cy)
            let raw = [
                (-half_t, -half_len),
                (half_t, -half_len),
                (half_t, -half_t),
                (half_len, -half_t),
                (half_len, half_t),
                (half_t, half_t),
                (half_t, half_len),
                (-half_t, half_len),
                (-half_t, half_t),
                (-half_len, half_t),
                (-half_len, -half_t),
                (-half_t, -half_t),
            ];
            let pts: Vec<(f64, f64)> = raw
                .iter()
                .map(|&(px, py)| {
                    let rx = (px - py) * diag;
                    let ry = (px + py) * diag;
                    (cx + rx, cy + ry)
                })
                .collect();
            let mut path = VectorPath::with_capacity(14);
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

        PresetShapeKind::MathDivide => {
            let bar_h = adj.adj1(0.23522, 0.05, 0.45) * h;
            let dot_r = (adj.adj2(0.11761, 0.04, 0.22) * ss).min(h * 0.22);
            let gap = adj.adj3(0.06, 0.02, 0.2) * h;
            let margin_x = w * 0.13;
            let lx = x0 + margin_x;
            let rx = x1 - margin_x;

            let mut path = VectorPath::with_capacity(20);
            // Center bar
            append_polygon(
                &mut path,
                &[
                    (lx, cy - bar_h * 0.5),
                    (rx, cy - bar_h * 0.5),
                    (rx, cy + bar_h * 0.5),
                    (lx, cy + bar_h * 0.5),
                ],
                true,
            );
            // Top dot
            let top_dot_y = (cy - bar_h * 0.5 - gap - dot_r).max(y0 + dot_r);
            append_arc_cubic(
                &mut path, cx, top_dot_y, dot_r, dot_r, 0.0, TAU, true, false,
            );
            path.close();
            // Bottom dot
            let bot_dot_y = (cy + bar_h * 0.5 + gap + dot_r).min(y1 - dot_r);
            append_arc_cubic(
                &mut path, cx, bot_dot_y, dot_r, dot_r, 0.0, TAU, true, false,
            );
            path.close();

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, lx, cy - bar_h * 0.5, rx, cy + bar_h * 0.5),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::MathEqual => {
            let bar_h = adj.adj1(0.23522, 0.05, 0.42) * h;
            let gap = adj.adj2(0.11761, 0.02, 0.45) * h;
            let margin_x = w * 0.13;
            let lx = x0 + margin_x;
            let rx = x1 - margin_x;
            let top_y0 = (cy - gap * 0.5 - bar_h).max(y0);
            let top_y1 = top_y0 + bar_h;
            let bot_y0 = (cy + gap * 0.5).min(y1 - bar_h);
            let bot_y1 = bot_y0 + bar_h;

            let mut path = VectorPath::with_capacity(12);
            append_polygon(
                &mut path,
                &[(lx, top_y0), (rx, top_y0), (rx, top_y1), (lx, top_y1)],
                true,
            );
            append_polygon(
                &mut path,
                &[(lx, bot_y0), (rx, bot_y0), (rx, bot_y1), (lx, bot_y1)],
                true,
            );

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, lx, top_y0, rx, bot_y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::MathNotEqual => {
            let bar_h = adj.adj1(0.23522, 0.05, 0.4) * h;
            let slash_deg = adj.adj2(110.0, 60.0, 140.0);
            let gap = adj.adj3(0.11761, 0.02, 0.4) * h;
            let margin_x = w * 0.13;
            let lx = x0 + margin_x;
            let rx = x1 - margin_x;
            let top_y0 = (cy - gap * 0.5 - bar_h).max(y0 + h * 0.08);
            let top_y1 = top_y0 + bar_h;
            let bot_y0 = (cy + gap * 0.5).min(y1 - h * 0.08 - bar_h);
            let bot_y1 = bot_y0 + bar_h;

            let mut path = VectorPath::with_capacity(18);
            // Upper horizontal bar
            append_polygon(
                &mut path,
                &[(lx, top_y0), (rx, top_y0), (rx, top_y1), (lx, top_y1)],
                true,
            );
            // Lower horizontal bar
            append_polygon(
                &mut path,
                &[(lx, bot_y0), (rx, bot_y0), (rx, bot_y1), (lx, bot_y1)],
                true,
            );
            // Diagonal slash bar centered at (cx, cy)
            let rad = slash_deg.to_radians();
            let dir_x = rad.cos();
            let dir_y = rad.sin();
            let nx = -dir_y * (bar_h * 0.45);
            let ny = dir_x * (bar_h * 0.45);
            let slash_half = ss * 0.45;
            let sx0 = cx - dir_x * slash_half;
            let sy0 = cy - dir_y * slash_half;
            let sx1 = cx + dir_x * slash_half;
            let sy1 = cy + dir_y * slash_half;
            append_polygon(
                &mut path,
                &[
                    (sx0 + nx, sy0 + ny),
                    (sx1 + nx, sy1 + ny),
                    (sx1 - nx, sy1 - ny),
                    (sx0 - nx, sy0 - ny),
                ],
                true,
            );

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, lx, top_y0, rx, bot_y1),
                connection_sites: cardinal_sites(b),
            }
        }

        _ => {
            unreachable!("non-callout/math preset routed to callouts::build_callout_or_math_preset")
        }
    }
}
