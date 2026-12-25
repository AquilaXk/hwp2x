//! 28 ISO / ECMA-376 DrawingML Flowchart preset shape geometries.

use crate::paint::{FillRule, VectorPath};
use crate::renderer::shapes::presets::{
    AdjustmentValues, ConnectionSite, PresetGeometryResult, PresetShapeKind, append_arc_cubic,
    append_polygon, cardinal_sites, clamp_text_rect, eight_sites, inset_rect_frac,
};
use crate::units::RectPx;
use std::f64::consts::{FRAC_PI_2, PI};

/// Build any of the 28 ISO / ECMA-376 Flowchart preset shapes.
pub fn build_flowchart_preset(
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
        PresetShapeKind::Process => PresetGeometryResult {
            path: VectorPath::from_rect(x0, y0, w, h),
            detail_paths: Vec::new(),
            fillable: true,
            fill_rule: FillRule::NonZero,
            text_rect: b,
            connection_sites: eight_sites(b),
        },

        PresetShapeKind::AlternateProcess => {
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

        PresetShapeKind::Decision => {
            let mut path = VectorPath::with_capacity(6);
            append_polygon(&mut path, &[(cx, y0), (x1, cy), (cx, y1), (x0, cy)], true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.25, 0.25, 0.25, 0.25),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::InputOutput => {
            let skew = adj.adj(0.2, 0.05, 0.4) * w;
            let mut path = VectorPath::with_capacity(6);
            append_polygon(
                &mut path,
                &[(x0 + skew, y0), (x1, y0), (x1 - skew, y1), (x0, y1)],
                true,
            );
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + skew, y0, x1 - skew, y1),
                connection_sites: vec![
                    ConnectionSite::new(cx, y0, 270.0),
                    ConnectionSite::new(x1 - skew * 0.5, cy, 0.0),
                    ConnectionSite::new(cx, y1, 90.0),
                    ConnectionSite::new(x0 + skew * 0.5, cy, 180.0),
                ],
            }
        }

        PresetShapeKind::PredefinedProcess => {
            let bar = adj.adj(0.125, 0.05, 0.3) * w;
            let path = VectorPath::from_rect(x0, y0, w, h);
            let mut bars = VectorPath::with_capacity(4);
            bars.move_to(x0 + bar, y0)
                .line_to(x0 + bar, y1)
                .move_to(x1 - bar, y0)
                .line_to(x1 - bar, y1);
            PresetGeometryResult {
                path,
                detail_paths: vec![bars],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + bar, y0, x1 - bar, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::InternalStorage => {
            let dx = adj.adj1(0.125, 0.05, 0.35) * w;
            let dy = adj.adj2(0.125, 0.05, 0.35) * h;
            let path = VectorPath::from_rect(x0, y0, w, h);
            let mut dividers = VectorPath::with_capacity(4);
            dividers
                .move_to(x0 + dx, y0)
                .line_to(x0 + dx, y1)
                .move_to(x0, y0 + dy)
                .line_to(x1, y0 + dy);
            PresetGeometryResult {
                path,
                detail_paths: vec![dividers],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + dx, y0 + dy, x1, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Document => {
            let wave_y = y0 + h * 0.86;
            let mut path = VectorPath::with_capacity(8);
            path.move_to(x0, y0)
                .line_to(x1, y0)
                .line_to(x1, wave_y)
                .cubic_to(
                    x0 + w * 0.75,
                    y0 + h * 0.72,
                    x0 + w * 0.58,
                    y0 + h * 0.90,
                    cx,
                    y0 + h * 0.92,
                )
                .cubic_to(
                    x0 + w * 0.36,
                    y0 + h * 1.04,
                    x0 + w * 0.16,
                    y0 + h * 1.02,
                    x0,
                    y0 + h * 0.90,
                )
                .close();
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.04, 0.04, 0.04, 0.2),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Multidocument => {
            let step_x = w * 0.06;
            let step_y = h * 0.07;
            // Front document occupies (x0, y0 + 2*step_y) to (x1 - 2*step_x, y1)
            let fx1 = x1 - step_x * 2.0;
            let fy0 = y0 + step_y * 2.0;
            let fh = y1 - fy0;
            let fw = fx1 - x0;

            let mut path = VectorPath::with_capacity(14);
            // Unified silhouette including stacked back sheets + front wavy bottom
            path.move_to(x0, fy0)
                .line_to(x0 + step_x, fy0)
                .line_to(x0 + step_x, y0 + step_y)
                .line_to(x0 + step_x * 2.0, y0 + step_y)
                .line_to(x0 + step_x * 2.0, y0)
                .line_to(x1, y0)
                .line_to(x1, y1 - step_y * 2.6)
                .line_to(x1 - step_x, y1 - step_y * 2.6)
                .line_to(x1 - step_x, y1 - step_y * 1.6)
                .line_to(fx1, y1 - step_y * 1.6)
                .line_to(fx1, fy0 + fh * 0.85)
                .cubic_to(
                    x0 + fw * 0.72,
                    fy0 + fh * 0.72,
                    x0 + fw * 0.56,
                    fy0 + fh * 0.90,
                    x0 + fw * 0.48,
                    fy0 + fh * 0.93,
                )
                .cubic_to(
                    x0 + fw * 0.32,
                    y1 + fh * 0.04,
                    x0 + fw * 0.14,
                    y1,
                    x0,
                    fy0 + fh * 0.90,
                )
                .close();

            // Interior borders separating the 3 stacked sheets
            let mut sheets = VectorPath::with_capacity(8);
            sheets
                .move_to(x0 + step_x, fy0)
                .line_to(fx1, fy0)
                .line_to(fx1, y1 - step_y * 1.6)
                .move_to(x0 + step_x * 2.0, y0 + step_y)
                .line_to(x1 - step_x, y0 + step_y)
                .line_to(x1 - step_x, y1 - step_y * 2.6);

            PresetGeometryResult {
                path,
                detail_paths: vec![sheets],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(
                    b,
                    x0 + w * 0.03,
                    fy0 + fh * 0.04,
                    fx1 - w * 0.03,
                    fy0 + fh * 0.8,
                ),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Terminator => {
            let rx = (w * 0.16667).min(h * 0.5);
            let ry = h * 0.5;
            let mut path = VectorPath::with_capacity(12);
            path.move_to(x0 + rx, y0).line_to(x1 - rx, y0);
            append_arc_cubic(&mut path, x1 - rx, cy, rx, ry, -FRAC_PI_2, PI, false, false);
            path.line_to(x0 + rx, y1);
            append_arc_cubic(&mut path, x0 + rx, cy, rx, ry, FRAC_PI_2, PI, false, false);
            path.close();

            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(
                    b,
                    x0 + rx * 0.7,
                    y0 + h * 0.06,
                    x1 - rx * 0.7,
                    y1 - h * 0.06,
                ),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Preparation => {
            let dx = adj.adj(0.2, 0.05, 0.45) * w;
            let mut path = VectorPath::with_capacity(8);
            append_polygon(
                &mut path,
                &[
                    (x0 + dx, y0),
                    (x1 - dx, y0),
                    (x1, cy),
                    (x1 - dx, y1),
                    (x0 + dx, y1),
                    (x0, cy),
                ],
                true,
            );
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + dx, y0, x1 - dx, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::ManualInput => {
            let slope_y = y0 + h * 0.2;
            let mut path = VectorPath::with_capacity(6);
            append_polygon(
                &mut path,
                &[(x0, slope_y), (x1, y0), (x1, y1), (x0, y1)],
                true,
            );
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0, slope_y, x1, y1),
                connection_sites: vec![
                    ConnectionSite::new(cx, (y0 + slope_y) * 0.5, 270.0),
                    ConnectionSite::new(x1, cy, 0.0),
                    ConnectionSite::new(cx, y1, 90.0),
                    ConnectionSite::new(x0, (slope_y + y1) * 0.5, 180.0),
                ],
            }
        }

        PresetShapeKind::ManualOperation => {
            let dx = adj.adj(0.2, 0.05, 0.45) * w;
            let mut path = VectorPath::with_capacity(6);
            append_polygon(
                &mut path,
                &[(x0, y0), (x1, y0), (x1 - dx, y1), (x0 + dx, y1)],
                true,
            );
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + dx, y0, x1 - dx, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Connector => PresetGeometryResult {
            path: VectorPath::from_ellipse(cx, cy, w * 0.5, h * 0.5),
            detail_paths: Vec::new(),
            fillable: true,
            fill_rule: FillRule::NonZero,
            text_rect: inset_rect_frac(b, 0.14645, 0.14645, 0.14645, 0.14645),
            connection_sites: cardinal_sites(b),
        },

        PresetShapeKind::OffpageConnector => {
            let shoulder_y = y0 + h * 0.8;
            let mut path = VectorPath::with_capacity(7);
            append_polygon(
                &mut path,
                &[
                    (x0, y0),
                    (x1, y0),
                    (x1, shoulder_y),
                    (cx, y1),
                    (x0, shoulder_y),
                ],
                true,
            );
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0, y0, x1, shoulder_y),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::PunchedCard => {
            let dx = w * 0.2;
            let dy = h * 0.2;
            let mut path = VectorPath::with_capacity(7);
            append_polygon(
                &mut path,
                &[(x0 + dx, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0 + dy)],
                true,
            );
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0, y0 + dy, x1, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::PunchedTape => {
            let mut path = VectorPath::with_capacity(10);
            // Wavy top edge left -> right
            path.move_to(x0, y0 + h * 0.1)
                .cubic_to(
                    x0 + w * 0.25,
                    y0 + h * 0.24,
                    x0 + w * 0.36,
                    y0 + h * 0.20,
                    cx,
                    y0 + h * 0.1,
                )
                .cubic_to(
                    x0 + w * 0.68,
                    y0 - h * 0.02,
                    x0 + w * 0.84,
                    y0 - h * 0.02,
                    x1,
                    y0 + h * 0.1,
                )
                // Right side down
                .line_to(x1, y0 + h * 0.9)
                // Wavy bottom edge right -> left
                .cubic_to(
                    x0 + w * 0.75,
                    y0 + h * 0.76,
                    x0 + w * 0.64,
                    y0 + h * 0.80,
                    cx,
                    y0 + h * 0.9,
                )
                .cubic_to(
                    x0 + w * 0.32,
                    y0 + h * 1.02,
                    x0 + w * 0.16,
                    y0 + h * 1.02,
                    x0,
                    y0 + h * 0.9,
                )
                .close();
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.04, 0.2, 0.04, 0.2),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::SummingJunction => {
            let rx = w * 0.5;
            let ry = h * 0.5;
            let path = VectorPath::from_ellipse(cx, cy, rx, ry);
            let dx = rx * std::f64::consts::FRAC_1_SQRT_2;
            let dy = ry * std::f64::consts::FRAC_1_SQRT_2;
            let mut cross = VectorPath::with_capacity(4);
            cross
                .move_to(cx - dx, cy - dy)
                .line_to(cx + dx, cy + dy)
                .move_to(cx + dx, cy - dy)
                .line_to(cx - dx, cy + dy);
            PresetGeometryResult {
                path,
                detail_paths: vec![cross],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.15, 0.15, 0.15, 0.15),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Or => {
            let path = VectorPath::from_ellipse(cx, cy, w * 0.5, h * 0.5);
            let mut plus = VectorPath::with_capacity(4);
            plus.move_to(cx, y0)
                .line_to(cx, y1)
                .move_to(x0, cy)
                .line_to(x1, cy);
            PresetGeometryResult {
                path,
                detail_paths: vec![plus],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.15, 0.15, 0.15, 0.15),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Collate => {
            let mut path = VectorPath::with_capacity(10);
            // Upper downward triangle + lower upward triangle touching at center
            append_polygon(&mut path, &[(x0, y0), (x1, y0), (cx, cy)], true);
            append_polygon(&mut path, &[(cx, cy), (x1, y1), (x0, y1)], true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.25, 0.25, 0.25, 0.25),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Sort => {
            let mut path = VectorPath::with_capacity(6);
            append_polygon(&mut path, &[(cx, y0), (x1, cy), (cx, y1), (x0, cy)], true);
            let mut mid = VectorPath::with_capacity(2);
            mid.move_to(x0, cy).line_to(x1, cy);
            PresetGeometryResult {
                path,
                detail_paths: vec![mid],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.25, 0.25, 0.25, 0.25),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Extract => {
            let mut path = VectorPath::with_capacity(5);
            append_polygon(&mut path, &[(cx, y0), (x1, y1), (x0, y1)], true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.25, 0.5, 0.25, 0.04),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Merge => {
            let mut path = VectorPath::with_capacity(5);
            append_polygon(&mut path, &[(x0, y0), (x1, y0), (cx, y1)], true);
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.25, 0.04, 0.25, 0.5),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::StoredData => {
            let rx = w * 0.16667;
            let ry = h * 0.5;
            let mut path = VectorPath::with_capacity(12);
            path.move_to(x0 + rx, y0).line_to(x1, y0);
            // Right concave inward arc
            append_arc_cubic(&mut path, x1, cy, rx, ry, -FRAC_PI_2, -PI, false, false);
            path.line_to(x0 + rx, y1);
            // Left convex outward arc
            append_arc_cubic(&mut path, x0 + rx, cy, rx, ry, FRAC_PI_2, PI, false, false);
            path.close();
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + rx, y0, x1 - rx, y1),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Delay => {
            let rx = w * 0.5;
            let ry = h * 0.5;
            let mut path = VectorPath::with_capacity(10);
            path.move_to(x0, y0).line_to(cx, y0);
            append_arc_cubic(&mut path, cx, cy, rx, ry, -FRAC_PI_2, PI, false, false);
            path.line_to(x0, y1).close();
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.04, 0.14645, 0.15, 0.14645),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::MagneticTape => {
            let rx = w * 0.5;
            let ry = h * 0.5;
            let path = VectorPath::from_ellipse(cx, cy, rx, ry);
            // Tangent tape leader tail at bottom-right
            let mut tail = VectorPath::with_capacity(3);
            tail.move_to(cx, y1)
                .line_to(x1, y1)
                .line_to(x1, y1 - h * 0.15);
            PresetGeometryResult {
                path,
                detail_paths: vec![tail],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: inset_rect_frac(b, 0.15, 0.15, 0.15, 0.15),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::MagneticDisk => {
            let rx = w * 0.5;
            let ry = (h * 0.16667).min(ss * 0.25);
            let top_cy = y0 + ry;
            let bot_cy = y1 - ry;

            let mut path = VectorPath::with_capacity(14);
            append_arc_cubic(&mut path, cx, top_cy, rx, ry, PI, PI, true, false);
            path.line_to(x1, bot_cy);
            append_arc_cubic(&mut path, cx, bot_cy, rx, ry, 0.0, PI, false, false);
            path.close();

            // Front upper rim + platter bands
            let mut rims = VectorPath::with_capacity(12);
            append_arc_cubic(&mut rims, cx, top_cy, rx, ry, 0.0, PI, true, false);
            append_arc_cubic(
                &mut rims,
                cx,
                top_cy + ry * 0.45,
                rx,
                ry,
                0.0,
                PI,
                true,
                false,
            );

            PresetGeometryResult {
                path,
                detail_paths: vec![rims],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + w * 0.05, y0 + ry * 2.3, x1 - w * 0.05, y1 - ry),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::MagneticDrum => {
            let rx = (w * 0.16667).min(ss * 0.25);
            let ry = h * 0.5;
            let left_cx = x0 + rx;
            let right_cx = x1 - rx;

            let mut path = VectorPath::with_capacity(14);
            append_arc_cubic(&mut path, right_cx, cy, rx, ry, -FRAC_PI_2, PI, true, false);
            path.line_to(left_cx, y1);
            append_arc_cubic(&mut path, left_cx, cy, rx, ry, FRAC_PI_2, PI, false, false);
            path.close();

            // Inner front ellipse rim on the right end
            let mut rim = VectorPath::with_capacity(6);
            append_arc_cubic(&mut rim, right_cx, cy, rx, ry, FRAC_PI_2, PI, true, false);

            PresetGeometryResult {
                path,
                detail_paths: vec![rim],
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, left_cx, y0 + h * 0.06, right_cx - rx, y1 - h * 0.06),
                connection_sites: cardinal_sites(b),
            }
        }

        PresetShapeKind::Display => {
            let nose = w * 0.16667;
            let rx = w * 0.16667;
            let ry = h * 0.5;
            let mut path = VectorPath::with_capacity(12);
            path.move_to(x0 + nose, y0).line_to(x1 - rx, y0);
            append_arc_cubic(&mut path, x1 - rx, cy, rx, ry, -FRAC_PI_2, PI, false, false);
            path.line_to(x0 + nose, y1).line_to(x0, cy).close();
            PresetGeometryResult {
                path,
                detail_paths: Vec::new(),
                fillable: true,
                fill_rule: FillRule::NonZero,
                text_rect: clamp_text_rect(b, x0 + nose, y0 + h * 0.06, x1 - rx, y1 - h * 0.06),
                connection_sites: cardinal_sites(b),
            }
        }

        _ => unreachable!("non-flowchart preset routed to flowchart::build_flowchart_preset"),
    }
}
