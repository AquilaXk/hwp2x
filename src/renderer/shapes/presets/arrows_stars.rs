//! 27 ECMA-376 DrawingML Block Arrow, Curved/Bent Arrow, Star (4–32 points), and Ribbon presets.

use crate::paint::{FillRule, VectorPath};
use crate::renderer::shapes::presets::{
    AdjustmentValues, ConnectionSite, PresetGeometryResult, PresetShapeKind, append_arc_cubic,
    append_polygon, cardinal_sites, clamp_text_rect, inset_rect_frac,
};
use crate::units::RectPx;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

fn build_star_preset(
    b: RectPx,
    points: usize,
    default_inner_ratio: f64,
    adj: &AdjustmentValues,
) -> PresetGeometryResult {
    let cx = b.x + b.width * 0.5;
    let cy = b.y + b.height * 0.5;
    let rx = b.width * 0.5;
    let ry = b.height * 0.5;
    let inner = adj.adj(default_inner_ratio, 0.05, 0.92);
    let total = points * 2;
    let mut verts = Vec::with_capacity(total);
    for i in 0..total {
        let angle = -FRAC_PI_2 + TAU * (i as f64) / (total as f64);
        let scale = if i % 2 == 0 { 1.0 } else { inner };
        verts.push((cx + rx * scale * angle.cos(), cy + ry * scale * angle.sin()));
    }
    let mut path = VectorPath::with_capacity(total + 2);
    append_polygon(&mut path, &verts, true);

    let text_scale = (inner * 0.65).clamp(0.12, 0.42);
    let ti = 0.5 - text_scale;
    PresetGeometryResult {
        path,
        detail_paths: Vec::new(),
        fillable: true,
        fill_rule: FillRule::NonZero,
        text_rect: inset_rect_frac(b, ti, ti, ti, ti),
        connection_sites: cardinal_sites(b),
    }
}

/// Build any of the 27 arrow, star, or ribbon preset shapes.
pub fn build_arrow_or_star_preset(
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
        PresetShapeKind::RightArrow => {
            let shaft_frac = adj.adj1(0.5, 0.08, 0.95);
            let head_len = (adj.adj2(0.5, 0.05, 1.0) * ss).min(w * 0.9);
            let dy = (h * (1.0 - shaft_frac)) * 0.5;
            let hx = x1 - head_len;
            let pts = [
                (x0, y0 + dy),
                (hx, y0 + dy),
                (hx, y0),
                (x1, cy),
                (hx, y1),
                (hx, y1 - dy),
                (x0, y1 - dy),
            ];
            let mut path = VectorPath::with_capacity(9);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0, y0 + dy, hx + head_len * 0.4, y1 - dy),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::LeftArrow => {
            let shaft_frac = adj.adj1(0.5, 0.08, 0.95);
            let head_len = (adj.adj2(0.5, 0.05, 1.0) * ss).min(w * 0.9);
            let dy = (h * (1.0 - shaft_frac)) * 0.5;
            let hx = x0 + head_len;
            let pts = [
                (x0, cy),
                (hx, y0),
                (hx, y0 + dy),
                (x1, y0 + dy),
                (x1, y1 - dy),
                (hx, y1 - dy),
                (hx, y1),
            ];
            let mut path = VectorPath::with_capacity(9);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, hx - head_len * 0.4, y0 + dy, x1, y1 - dy),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::UpArrow => {
            let shaft_frac = adj.adj1(0.5, 0.08, 0.95);
            let head_len = (adj.adj2(0.5, 0.05, 1.0) * ss).min(h * 0.9);
            let dx = (w * (1.0 - shaft_frac)) * 0.5;
            let hy = y0 + head_len;
            let pts = [
                (cx, y0),
                (x1, hy),
                (x1 - dx, hy),
                (x1 - dx, y1),
                (x0 + dx, y1),
                (x0 + dx, hy),
                (x0, hy),
            ];
            let mut path = VectorPath::with_capacity(9);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + dx, hy - head_len * 0.4, x1 - dx, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::DownArrow => {
            let shaft_frac = adj.adj1(0.5, 0.08, 0.95);
            let head_len = (adj.adj2(0.5, 0.05, 1.0) * ss).min(h * 0.9);
            let dx = (w * (1.0 - shaft_frac)) * 0.5;
            let hy = y1 - head_len;
            let pts = [
                (x0 + dx, y0),
                (x1 - dx, y0),
                (x1 - dx, hy),
                (x1, hy),
                (cx, y1),
                (x0, hy),
                (x0 + dx, hy),
            ];
            let mut path = VectorPath::with_capacity(9);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + dx, y0, x1 - dx, hy + head_len * 0.4),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::LeftRightArrow => {
            let shaft_frac = adj.adj1(0.5, 0.08, 0.95);
            let head_len = (adj.adj2(0.5, 0.05, 0.5) * ss).min(w * 0.45);
            let dy = (h * (1.0 - shaft_frac)) * 0.5;
            let lx = x0 + head_len;
            let rx = x1 - head_len;
            let pts = [
                (x0, cy),
                (lx, y0),
                (lx, y0 + dy),
                (rx, y0 + dy),
                (rx, y0),
                (x1, cy),
                (rx, y1),
                (rx, y1 - dy),
                (lx, y1 - dy),
                (lx, y1),
            ];
            let mut path = VectorPath::with_capacity(12);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, lx, y0 + dy, rx, y1 - dy),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::UpDownArrow => {
            let shaft_frac = adj.adj1(0.5, 0.08, 0.95);
            let head_len = (adj.adj2(0.5, 0.05, 0.5) * ss).min(h * 0.45);
            let dx = (w * (1.0 - shaft_frac)) * 0.5;
            let ty = y0 + head_len;
            let by = y1 - head_len;
            let pts = [
                (cx, y0),
                (x1, ty),
                (x1 - dx, ty),
                (x1 - dx, by),
                (x1, by),
                (cx, y1),
                (x0, by),
                (x0 + dx, by),
                (x0 + dx, ty),
                (x0, ty),
            ];
            let mut path = VectorPath::with_capacity(12);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + dx, ty, x1 - dx, by),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::QuadArrow => {
            let shaft_half = (adj.adj1(0.225, 0.05, 0.4) * ss) * 0.5;
            let head_half = (adj.adj2(0.225, 0.05, 0.45) * ss).max(shaft_half + ss * 0.04);
            let head_len = (adj.adj3(0.225, 0.05, 0.42) * ss)
                .min(w * 0.42)
                .min(h * 0.42);
            let pts = [
                // Top head
                (cx, y0),
                (cx + head_half, y0 + head_len),
                (cx + shaft_half, y0 + head_len),
                (cx + shaft_half, cy - shaft_half),
                // Right head
                (x1 - head_len, cy - shaft_half),
                (x1 - head_len, cy - head_half),
                (x1, cy),
                (x1 - head_len, cy + head_half),
                (x1 - head_len, cy + shaft_half),
                (cx + shaft_half, cy + shaft_half),
                // Bottom head
                (cx + shaft_half, y1 - head_len),
                (cx + head_half, y1 - head_len),
                (cx, y1),
                (cx - head_half, y1 - head_len),
                (cx - shaft_half, y1 - head_len),
                (cx - shaft_half, cy + shaft_half),
                // Left head
                (x0 + head_len, cy + shaft_half),
                (x0 + head_len, cy + head_half),
                (x0, cy),
                (x0 + head_len, cy - head_half),
                (x0 + head_len, cy - shaft_half),
                (cx - shaft_half, cy - shaft_half),
                (cx - shaft_half, y0 + head_len),
                (cx - head_half, y0 + head_len),
            ];
            let mut path = VectorPath::with_capacity(26);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(
                    b,
                    x0 + head_len,
                    cy - shaft_half,
                    x1 - head_len,
                    cy + shaft_half,
                ),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::BentArrow => {
            let thick = (adj.adj1(0.25, 0.06, 0.45) * ss).min(w * 0.4).min(h * 0.4);
            let wing = (adj.adj2(0.25, 0.04, 0.35) * ss).min(h * 0.25);
            let head_len = (adj.adj3(0.25, 0.08, 0.5) * ss).min(w * 0.45);
            let outer_r = (adj.adj4(0.4375, 0.1, 0.65) * ss)
                .min(w - head_len)
                .min(h - wing);
            let inner_r = (outer_r - thick).max(0.0);

            let top_shaft_y = y0 + wing;
            let bot_shaft_y = top_shaft_y + thick;
            let head_tip_y = top_shaft_y + thick * 0.5;
            let head_base_x = x1 - head_len;

            let mut path = VectorPath::with_capacity(16);
            path.move_to(x0, y1).line_to(x0, top_shaft_y + outer_r);
            append_arc_cubic(
                &mut path,
                x0 + outer_r,
                top_shaft_y + outer_r,
                outer_r,
                outer_r,
                PI,
                FRAC_PI_2,
                false,
                false,
            );
            path.line_to(head_base_x, top_shaft_y)
                .line_to(head_base_x, y0)
                .line_to(x1, head_tip_y)
                .line_to(head_base_x, bot_shaft_y + wing)
                .line_to(head_base_x, bot_shaft_y)
                .line_to(x0 + thick + inner_r, bot_shaft_y);
            if inner_r > 1e-3 {
                append_arc_cubic(
                    &mut path,
                    x0 + thick + inner_r,
                    bot_shaft_y + inner_r,
                    inner_r,
                    inner_r,
                    -FRAC_PI_2,
                    -FRAC_PI_2,
                    false,
                    false,
                );
            }
            path.line_to(x0 + thick, y1).close();

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(
                    b,
                    x0 + thick * 0.5,
                    top_shaft_y,
                    head_base_x,
                    bot_shaft_y,
                ),
                connection_sites: vec![
                    ConnectionSite::new(x0 + thick * 0.5, y1, 90.0),
                    ConnectionSite::new(x1, head_tip_y, 0.0),
                    ConnectionSite::new(cx, top_shaft_y, 270.0),
                    ConnectionSite::new(x0, cy, 180.0),
                ],
            }
        }

        PresetShapeKind::UTurnArrow => {
            let thick = (adj.adj1(0.25, 0.06, 0.35) * ss).min(w * 0.28);
            let wing = (adj.adj2(0.15, 0.04, 0.25) * ss).min(w * 0.16);
            let head_len = (adj.adj3(0.25, 0.08, 0.45) * ss).min(h * 0.45);
            let right_outer_x = x1 - wing;
            let outer_r = ((right_outer_x - x0) * 0.5).max(thick + 1.0);
            let inner_r = (outer_r - thick).max(1.0);
            let arc_cx = x0 + outer_r;
            let arc_cy = y0 + outer_r.min(h * 0.48);
            let ry_out = arc_cy - y0;
            let ry_in = (ry_out - thick).max(1.0);

            let head_base_y = (y1 - head_len).max(arc_cy);
            let head_center_x = right_outer_x - thick * 0.5;

            let mut path = VectorPath::with_capacity(20);
            path.move_to(x0, y1).line_to(x0, arc_cy);
            append_arc_cubic(
                &mut path, arc_cx, arc_cy, outer_r, ry_out, PI, PI, false, false,
            );
            path.line_to(right_outer_x, head_base_y)
                .line_to(x1, head_base_y)
                .line_to(head_center_x, y1)
                .line_to(right_outer_x - thick - wing, head_base_y)
                .line_to(right_outer_x - thick, head_base_y)
                .line_to(right_outer_x - thick, arc_cy);
            append_arc_cubic(
                &mut path, arc_cx, arc_cy, inner_r, ry_in, 0.0, -PI, false, false,
            );
            path.line_to(x0 + thick, y1).close();

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(
                    b,
                    x0,
                    y0 + thick * 0.15,
                    right_outer_x,
                    y0 + thick * 1.1,
                ),
                connection_sites: vec![
                    ConnectionSite::new(arc_cx, y0, 270.0),
                    ConnectionSite::new(head_center_x, y1, 90.0),
                    ConnectionSite::new(x0 + thick * 0.5, y1, 90.0),
                    ConnectionSite::new(x0, cy, 180.0),
                ],
            }
        }

        PresetShapeKind::CurvedRightArrow => {
            let thick = (adj.adj1(0.25, 0.08, 0.42) * h).min(h * 0.42);
            let head_w = (adj.adj2(0.35, 0.12, 0.65) * w).min(w * 0.6);
            let curve_depth = adj.adj3(0.25, 0.1, 0.45);
            let rx = w * (1.0 - curve_depth * 0.5);
            let ry_outer = h * 0.46;
            let ry_inner = (ry_outer - thick).max(h * 0.08);
            let arrow_tip_x = x1;
            let arrow_base_x = x1 - head_w;
            let lower_mid_y = y1 - thick * 0.65;
            let wing = (thick * 0.45).min(h * 0.15);

            // Outer sweeping C-curve from top-right around left to lower arrowhead
            let mut path = VectorPath::with_capacity(18);
            path.move_to(x0 + rx, y0);
            append_arc_cubic(
                &mut path,
                x0 + rx,
                y0 + ry_outer,
                rx,
                ry_outer,
                -FRAC_PI_2,
                -PI,
                false,
                false,
            );
            path.line_to(arrow_base_x, y0 + ry_outer * 2.0)
                .line_to(arrow_base_x, y1)
                .line_to(arrow_tip_x, lower_mid_y)
                .line_to(
                    arrow_base_x,
                    (lower_mid_y - thick * 0.5 - wing).max(y0 + thick),
                )
                .line_to(arrow_base_x, y0 + ry_outer * 2.0 - thick);
            append_arc_cubic(
                &mut path,
                x0 + rx,
                y0 + ry_outer,
                (rx - thick * 0.85).max(w * 0.15),
                ry_inner,
                FRAC_PI_2,
                PI,
                false,
                true,
            );
            path.close();

            // Subtle ribbon fold crease on the left turn
            let mut crease = VectorPath::with_capacity(4);
            crease
                .move_to(x0, y0 + ry_outer)
                .line_to(x0 + thick * 0.85, y0 + ry_outer);

            PresetGeometryResult {
                path,
                detail_paths: vec![crease],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.15, 0.52, 0.22, 0.12),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::StripedRightArrow => {
            let shaft_frac = adj.adj1(0.5, 0.1, 0.92);
            let head_len = (adj.adj2(0.5, 0.1, 0.75) * ss).min(w * 0.65);
            let dy = (h * (1.0 - shaft_frac)) * 0.5;
            let stripe1_w = w * 0.04;
            let gap1 = w * 0.035;
            let stripe2_w = w * 0.075;
            let gap2 = w * 0.035;
            let body_x0 = x0 + stripe1_w + gap1 + stripe2_w + gap2;
            let hx = (x1 - head_len).max(body_x0 + w * 0.05);

            let mut path = VectorPath::with_capacity(20);
            // Stripe 1
            append_polygon(
                &mut path,
                &[
                    (x0, y0 + dy),
                    (x0 + stripe1_w, y0 + dy),
                    (x0 + stripe1_w, y1 - dy),
                    (x0, y1 - dy),
                ],
                true,
            );
            // Stripe 2
            let s2_x0 = x0 + stripe1_w + gap1;
            append_polygon(
                &mut path,
                &[
                    (s2_x0, y0 + dy),
                    (s2_x0 + stripe2_w, y0 + dy),
                    (s2_x0 + stripe2_w, y1 - dy),
                    (s2_x0, y1 - dy),
                ],
                true,
            );
            // Main right arrow body
            append_polygon(
                &mut path,
                &[
                    (body_x0, y0 + dy),
                    (hx, y0 + dy),
                    (hx, y0),
                    (x1, cy),
                    (hx, y1),
                    (hx, y1 - dy),
                    (body_x0, y1 - dy),
                ],
                true,
            );

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, body_x0, y0 + dy, hx + head_len * 0.35, y1 - dy),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::NotchedRightArrow => {
            let shaft_frac = adj.adj1(0.5, 0.1, 0.92);
            let head_len = (adj.adj2(0.5, 0.1, 0.85) * ss).min(w * 0.75);
            let dy = (h * (1.0 - shaft_frac)) * 0.5;
            let notch_dx = (head_len * 0.5).min(w * 0.35);
            let hx = (x1 - head_len).max(x0 + notch_dx + w * 0.05);
            let pts = [
                (x0, y0 + dy),
                (hx, y0 + dy),
                (hx, y0),
                (x1, cy),
                (hx, y1),
                (hx, y1 - dy),
                (x0, y1 - dy),
                (x0 + notch_dx, cy),
            ];
            let mut path = VectorPath::with_capacity(10);
            append_polygon(&mut path, &pts, true);

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + notch_dx, y0 + dy, hx + head_len * 0.3, y1 - dy),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Chevron => {
            let tip = (adj.adj(0.5, 0.05, 0.95) * ss).min(w * 0.85);
            let pts = [
                (x0, y0),
                (x1 - tip, y0),
                (x1, cy),
                (x1 - tip, y1),
                (x0, y1),
                (x0 + tip, cy),
            ];
            let mut path = VectorPath::with_capacity(8);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + tip * 0.5, y0, x1 - tip * 0.5, y1),
                connection_sites: vec![
                    ConnectionSite::new(cx, y0, 270.0),
                    ConnectionSite::new(x1, cy, 0.0),
                    ConnectionSite::new(cx, y1, 90.0),
                    ConnectionSite::new(x0 + tip, cy, 180.0),
                ],
            }
        }

        PresetShapeKind::HomePlate => {
            let tip = (adj.adj(0.5, 0.05, 0.95) * ss).min(w * 0.9);
            let pts = [(x0, y0), (x1 - tip, y0), (x1, cy), (x1 - tip, y1), (x0, y1)];
            let mut path = VectorPath::with_capacity(7);
            append_polygon(&mut path, &pts, true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0, y0, x1 - tip * 0.5, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        // ── 10 Parametric Stars (4 to 32 points) ─────────────────────────────
        PresetShapeKind::Star4 => build_star_preset(b, 4, 0.25, adj),
        PresetShapeKind::Star5 => build_star_preset(b, 5, 0.38197, adj),
        PresetShapeKind::Star6 => build_star_preset(b, 6, 0.5, adj),
        PresetShapeKind::Star7 => build_star_preset(b, 7, 0.58, adj),
        PresetShapeKind::Star8 => build_star_preset(b, 8, 0.625, adj),
        PresetShapeKind::Star10 => build_star_preset(b, 10, 0.68, adj),
        PresetShapeKind::Star12 => build_star_preset(b, 12, 0.72, adj),
        PresetShapeKind::Star16 => build_star_preset(b, 16, 0.75, adj),
        PresetShapeKind::Star24 => build_star_preset(b, 24, 0.78, adj),
        PresetShapeKind::Star32 => build_star_preset(b, 32, 0.82, adj),

        // ── 3 Parametric Ribbons ─────────────────────────────────────────────
        PresetShapeKind::Ribbon => {
            // Down-ribbon: tails higher on sides, main front banner lower in center
            let side_in = adj.adj1(0.16667, 0.08, 0.35) * w;
            let banner_h = adj.adj2(0.5, 0.25, 0.85) * h;
            let drop = h - banner_h;
            let fold = (side_in * 0.4).min(w * 0.12);
            let notch = side_in * 0.45;
            let bx0 = x0 + side_in;
            let bx1 = x1 - side_in;

            let mut path = VectorPath::with_capacity(18);
            // Left tail
            append_polygon(
                &mut path,
                &[
                    (x0, y0),
                    (bx0 + fold, y0),
                    (bx0 + fold, y0 + banner_h),
                    (x0, y0 + banner_h),
                    (x0 + notch, y0 + banner_h * 0.5),
                ],
                true,
            );
            // Right tail
            append_polygon(
                &mut path,
                &[
                    (bx1 - fold, y0),
                    (x1, y0),
                    (x1 - notch, y0 + banner_h * 0.5),
                    (x1, y0 + banner_h),
                    (bx1 - fold, y0 + banner_h),
                ],
                true,
            );
            // Center front banner
            append_polygon(
                &mut path,
                &[(bx0, y0 + drop), (bx1, y0 + drop), (bx1, y1), (bx0, y1)],
                true,
            );

            // Fold creases
            let mut folds = VectorPath::with_capacity(8);
            folds
                .move_to(bx0, y0 + drop)
                .line_to(bx0 + fold, y0 + banner_h)
                .move_to(bx1, y0 + drop)
                .line_to(bx1 - fold, y0 + banner_h);

            PresetGeometryResult {
                path,
                detail_paths: vec![folds],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, bx0, y0 + drop, bx1, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Ribbon2 => {
            // Up-ribbon: center front banner at top, swallowtail ends dropped below
            let side_in = adj.adj1(0.16667, 0.08, 0.35) * w;
            let banner_h = adj.adj2(0.5, 0.25, 0.85) * h;
            let drop = h - banner_h;
            let fold = (side_in * 0.4).min(w * 0.12);
            let notch = side_in * 0.45;
            let bx0 = x0 + side_in;
            let bx1 = x1 - side_in;

            let mut path = VectorPath::with_capacity(18);
            // Left lower tail
            append_polygon(
                &mut path,
                &[
                    (x0, y0 + drop),
                    (bx0 + fold, y0 + drop),
                    (bx0 + fold, y1),
                    (x0, y1),
                    (x0 + notch, y0 + drop + banner_h * 0.5),
                ],
                true,
            );
            // Right lower tail
            append_polygon(
                &mut path,
                &[
                    (bx1 - fold, y0 + drop),
                    (x1, y0 + drop),
                    (x1 - notch, y0 + drop + banner_h * 0.5),
                    (x1, y1),
                    (bx1 - fold, y1),
                ],
                true,
            );
            // Center top banner
            append_polygon(
                &mut path,
                &[
                    (bx0, y0),
                    (bx1, y0),
                    (bx1, y0 + banner_h),
                    (bx0, y0 + banner_h),
                ],
                true,
            );

            let mut folds = VectorPath::with_capacity(8);
            folds
                .move_to(bx0, y0 + banner_h)
                .line_to(bx0 + fold, y0 + drop)
                .move_to(bx1, y0 + banner_h)
                .line_to(bx1 - fold, y0 + drop);

            PresetGeometryResult {
                path,
                detail_paths: vec![folds],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, bx0, y0, bx1, y0 + banner_h),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::EllipseRibbon => {
            // Curved arched ribbon banner with side swallowtail flaps
            let side_in = adj.adj1(0.22, 0.1, 0.35) * w;
            let band_h = adj.adj2(0.45, 0.22, 0.65) * h;
            let arch = adj.adj3(0.22, 0.05, 0.38) * h;
            let bx0 = x0 + side_in;
            let bx1 = x1 - side_in;
            let notch = side_in * 0.45;
            let tail_top = y0;
            let tail_bot = y0 + band_h;

            let mut path = VectorPath::with_capacity(20);
            // Left tail
            append_polygon(
                &mut path,
                &[
                    (x0, tail_top),
                    (bx0 + side_in * 0.25, tail_top + arch * 0.4),
                    (bx0 + side_in * 0.25, tail_bot + arch * 0.4),
                    (x0, tail_bot),
                    (x0 + notch, (tail_top + tail_bot) * 0.5),
                ],
                true,
            );
            // Right tail
            append_polygon(
                &mut path,
                &[
                    (bx1 - side_in * 0.25, tail_top + arch * 0.4),
                    (x1, tail_top),
                    (x1 - notch, (tail_top + tail_bot) * 0.5),
                    (x1, tail_bot),
                    (bx1 - side_in * 0.25, tail_bot + arch * 0.4),
                ],
                true,
            );
            // Curved center front banner (quadratic arch down)
            let front_top = y0 + arch;
            let front_bot = (front_top + band_h).min(y1);
            path.move_to(bx0, front_top)
                .quad_to(cx, front_top + arch * 0.85, bx1, front_top)
                .line_to(bx1, front_bot)
                .quad_to(cx, (front_bot + arch * 0.85).min(y1), bx0, front_bot)
                .close();

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, bx0, front_top, bx1, front_bot),
                connection_sites: cardinal_sites(b),
            }
        }

        _ => {
            unreachable!("non-arrow/star preset routed to arrows_stars::build_arrow_or_star_preset")
        }
    }
}
