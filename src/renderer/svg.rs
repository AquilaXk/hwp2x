use crate::model::BorderLineKind;
use crate::paint::{HatchStyle, PageLayerTree, PaintOp, ReplayPlane};
use crate::renderer::fast_fmt::{write_f2, write_f3, write_hex_color};
use crate::renderer::font_metrics;
pub use crate::renderer::layout::RenderProfile;
use crate::serializer::hwpx::xml_esc;
use std::fmt::Write as _;

/// Render a `PageLayerTree` to layered SVG following the 4-plane replay contract (`Screen` profile).
pub fn render_page_svg(tree: &PageLayerTree, debug_overlay: bool) -> String {
    render_page_svg_with_profile(tree, debug_overlay, false, RenderProfile::Screen)
}

/// Render a `PageLayerTree` to layered SVG with optional `--text-as-paths` font-free outlines (`Screen` profile).
pub fn render_page_svg_with_options(
    tree: &PageLayerTree,
    debug_overlay: bool,
    text_as_paths: bool,
) -> String {
    render_page_svg_with_profile(tree, debug_overlay, text_as_paths, RenderProfile::Screen)
}

#[derive(Default)]
struct SvgEmitState {
    defs: String,
    grad_seq: usize,
    hatch_seq: usize,
    clip_seq: usize,
    clip_depth: usize,
}

/// Render a `PageLayerTree` to layered SVG under an explicit `RenderProfile` (`Screen` vs `Print`).
/// In `Print` mode, `screen_only` ops (unmodified ClickHere guides, missing-image placeholders)
/// and debug overlays are suppressed.
pub fn render_page_svg_with_profile(
    tree: &PageLayerTree,
    debug_overlay: bool,
    text_as_paths: bool,
    profile: RenderProfile,
) -> String {
    let show_debug = debug_overlay && profile == RenderProfile::Screen;
    let op_count: usize = tree.layers.iter().map(|l| l.ops.len()).sum::<usize>()
        + if show_debug { tree.debug_ops.len() } else { 0 };
    let bytes_per_op = if text_as_paths { 384 } else { 160 };

    let mut body = String::with_capacity(256 + op_count * bytes_per_op);
    let mut state = SvgEmitState::default();

    for layer in &tree.layers {
        let plane_name = match layer.plane {
            ReplayPlane::Background => "background",
            ReplayPlane::BehindText => "behindtext",
            ReplayPlane::Body => "body",
            ReplayPlane::InFrontOfText => "infrontoftext",
        };
        body.push_str("  <g data-plane=\"");
        body.push_str(plane_name);
        body.push_str("\">\n");
        let mut pending_hint: Option<(u16, i16, bool)> = None;
        for op in &layer.ops {
            if let PaintOp::TextStyleHint {
                ratio_percent,
                spacing_percent,
                screen_only,
            } = op
            {
                pending_hint = Some((*ratio_percent, *spacing_percent, *screen_only));
                continue;
            }
            let (ratio_pct, spacing_pct, screen_only) =
                pending_hint.take().unwrap_or((100, 0, false));
            if screen_only && profile == RenderProfile::Print {
                continue;
            }
            emit_svg_op(
                &mut body,
                &mut state,
                op,
                text_as_paths,
                ratio_pct,
                spacing_pct,
            );
        }
        while state.clip_depth > 0 {
            body.push_str("    </g>\n");
            state.clip_depth -= 1;
        }
        body.push_str("  </g>\n");
    }

    if show_debug {
        body.push_str("  <g data-plane=\"debug-overlay\">\n");
        for op in &tree.debug_ops {
            emit_svg_op(&mut body, &mut state, op, false, 100, 0);
        }
        while state.clip_depth > 0 {
            body.push_str("    </g>\n");
            state.clip_depth -= 1;
        }
        body.push_str("  </g>\n");
    }

    let mut svg = String::with_capacity(256 + state.defs.len() + body.len());
    svg.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"");
    write_f2(&mut svg, tree.width_px);
    svg.push_str("\" height=\"");
    write_f2(&mut svg, tree.height_px);
    svg.push_str("\" viewBox=\"0 0 ");
    write_f2(&mut svg, tree.width_px);
    svg.push(' ');
    write_f2(&mut svg, tree.height_px);
    svg.push_str("\">\n  <title>Page ");
    let _ = write!(svg, "{}", tree.page_index + 1);
    svg.push_str("</title>\n");
    if !state.defs.is_empty() {
        svg.push_str("  <defs>\n");
        svg.push_str(&state.defs);
        svg.push_str("  </defs>\n");
    }
    svg.push_str(&body);
    svg.push_str("</svg>\n");
    hoist_common_font_family(&svg).unwrap_or(svg)
}

/// Hoists the most common `font-family="..."` attribute shared across `<text>` elements onto
/// the root `<svg>` element so pages avoid repeating long font stacks on every text run.
///
/// Leaves the page untouched (`None`) if any visible `<text>` lacks a `font-family` attribute
/// (to avoid changing inherited fonts) or fewer than 2 texts share a common list.
pub(crate) fn hoist_common_font_family(svg: &str) -> Option<String> {
    const TEXT_TAG: &str = "<text ";
    const FONT_ATTR: &str = " font-family=\"";
    const INVISIBLE_FILL: &str = " fill-opacity=\"0\"";
    const STROKE_ATTR: &str = " stroke=";

    let mut attrs: Vec<(usize, usize, usize)> = Vec::new();
    let mut at = 0usize;
    while let Some(found) = svg[at..].find(TEXT_TAG) {
        let tag = at + found;
        let tag_end = tag + svg[tag..].find('>')?;
        let tag_slice = &svg[tag..tag_end];
        if let Some(rel) = tag_slice.find(FONT_ATTR) {
            let start = tag + rel;
            let value = start + FONT_ATTR.len();
            let end = value + svg[value..tag_end].find('"')?;
            attrs.push((start, value, end));
        } else if tag_slice.contains(INVISIBLE_FILL) && !tag_slice.contains(STROKE_ATTR) {
            // Invisible search overlay text draws no ink and safely inherits root font-family.
        } else {
            return None;
        }
        at = tag_end;
    }

    let svg_open = svg.find("<svg ")?;
    let root_end = svg_open + svg[svg_open..].find('>')?;
    if attrs.len() < 2 || svg[svg_open..root_end].contains("font-family=") {
        return None;
    }

    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for &(_, value, end) in &attrs {
        *counts.entry(&svg[value..end]).or_insert(0) += 1;
    }
    let mut common = "";
    let mut best = 0usize;
    for &(_, value, end) in &attrs {
        let list = &svg[value..end];
        if counts[list] > best {
            best = counts[list];
            common = list;
        }
    }
    if best < 2 {
        return None;
    }

    let attr_len = FONT_ATTR.len() + common.len() + 1;
    let out_len = svg.len().saturating_sub((best - 1) * attr_len);
    let mut out = String::with_capacity(out_len);
    out.push_str(&svg[..root_end]);
    out.push_str(FONT_ATTR);
    out.push_str(common);
    out.push('"');
    let mut copied = root_end;
    for &(start, value, end) in &attrs {
        if &svg[value..end] == common {
            out.push_str(&svg[copied..start]);
            copied = end + 1;
        }
    }
    out.push_str(&svg[copied..]);
    Some(out)
}

fn emit_svg_op(
    out: &mut String,
    state: &mut SvgEmitState,
    op: &PaintOp,
    text_as_paths: bool,
    ratio_pct: u16,
    spacing_pct: i16,
) {
    match op {
        PaintOp::FillRect {
            x,
            y,
            width,
            height,
            color,
        } => {
            out.push_str("    <rect x=\"");
            write_f2(out, *x);
            out.push_str("\" y=\"");
            write_f2(out, *y);
            out.push_str("\" width=\"");
            write_f2(out, *width);
            out.push_str("\" height=\"");
            write_f2(out, *height);
            out.push_str("\" fill=\"");
            write_hex_color(out, *color);
            out.push_str("\"/>\n");
        }
        PaintOp::FillGradient {
            x,
            y,
            width,
            height,
            angle_deg,
            stops,
        } => {
            if stops.is_empty() {
                return;
            }
            state.grad_seq += 1;
            let gid = state.grad_seq;
            let rad = angle_deg.to_radians();
            let (sin_a, cos_a) = rad.sin_cos();
            let x1 = 50.0 - 50.0 * cos_a;
            let y1 = 50.0 - 50.0 * sin_a;
            let x2 = 50.0 + 50.0 * cos_a;
            let y2 = 50.0 + 50.0 * sin_a;

            let d = &mut state.defs;
            d.push_str("    <linearGradient id=\"grad-");
            let _ = write!(d, "{gid}");
            d.push_str("\" x1=\"");
            write_f2(d, x1);
            d.push_str("%\" y1=\"");
            write_f2(d, y1);
            d.push_str("%\" x2=\"");
            write_f2(d, x2);
            d.push_str("%\" y2=\"");
            write_f2(d, y2);
            d.push_str("%\">\n");
            for &(offset, col) in stops {
                let pct = offset.clamp(0.0, 1.0) * 100.0;
                d.push_str("      <stop offset=\"");
                write_f2(d, pct);
                d.push_str("%\" stop-color=\"");
                write_hex_color(d, col);
                d.push_str("\"/>\n");
            }
            d.push_str("    </linearGradient>\n");

            out.push_str("    <rect x=\"");
            write_f2(out, *x);
            out.push_str("\" y=\"");
            write_f2(out, *y);
            out.push_str("\" width=\"");
            write_f2(out, *width);
            out.push_str("\" height=\"");
            write_f2(out, *height);
            out.push_str("\" fill=\"url(#grad-");
            let _ = write!(out, "{gid}");
            out.push_str(")\"/>\n");
        }
        PaintOp::FillHatch {
            x,
            y,
            width,
            height,
            style,
            fg,
            bg,
        } => {
            state.hatch_seq += 1;
            let hid = state.hatch_seq;
            let d = &mut state.defs;
            d.push_str("    <pattern id=\"hatch-");
            let _ = write!(d, "{hid}");
            d.push_str("\" width=\"6\" height=\"6\" patternUnits=\"userSpaceOnUse\">\n");
            if let Some(bg_col) = bg {
                d.push_str("      <rect width=\"6\" height=\"6\" fill=\"");
                write_hex_color(d, *bg_col);
                d.push_str("\"/>\n");
            }
            let emit_line = |buf: &mut String, x1: &str, y1: &str, x2: &str, y2: &str| {
                buf.push_str("      <line x1=\"");
                buf.push_str(x1);
                buf.push_str("\" y1=\"");
                buf.push_str(y1);
                buf.push_str("\" x2=\"");
                buf.push_str(x2);
                buf.push_str("\" y2=\"");
                buf.push_str(y2);
                buf.push_str("\" stroke=\"");
                write_hex_color(buf, *fg);
                buf.push_str("\" stroke-width=\"0.8\"/>\n");
            };
            match style {
                HatchStyle::Horizontal => emit_line(d, "0", "3", "6", "3"),
                HatchStyle::Vertical => emit_line(d, "3", "0", "3", "6"),
                // Hancom convention: Slash = ＼ (top-left -> bottom-right), BackSlash = ／ (bottom-left -> top-right)
                HatchStyle::Slash => emit_line(d, "0", "0", "6", "6"),
                HatchStyle::BackSlash => emit_line(d, "0", "6", "6", "0"),
                HatchStyle::Cross => {
                    emit_line(d, "0", "3", "6", "3");
                    emit_line(d, "3", "0", "3", "6");
                }
                HatchStyle::CrossDiagonal => {
                    emit_line(d, "0", "0", "6", "6");
                    emit_line(d, "0", "6", "6", "0");
                }
            }
            d.push_str("    </pattern>\n");

            out.push_str("    <rect x=\"");
            write_f2(out, *x);
            out.push_str("\" y=\"");
            write_f2(out, *y);
            out.push_str("\" width=\"");
            write_f2(out, *width);
            out.push_str("\" height=\"");
            write_f2(out, *height);
            out.push_str("\" fill=\"url(#hatch-");
            let _ = write!(out, "{hid}");
            out.push_str(")\"/>\n");
        }
        PaintOp::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            width,
            color,
            style,
        } => {
            let dash = match style {
                BorderLineKind::Dash | BorderLineKind::LongDash => " stroke-dasharray=\"5,3\"",
                BorderLineKind::Dot | BorderLineKind::CircleDot => " stroke-dasharray=\"1.5,2.5\"",
                BorderLineKind::DashDot => " stroke-dasharray=\"6,2,1.5,2\"",
                BorderLineKind::DashDotDot => " stroke-dasharray=\"6,2,1.5,2,1.5,2\"",
                _ => "",
            };
            out.push_str("    <line x1=\"");
            write_f2(out, *x1);
            out.push_str("\" y1=\"");
            write_f2(out, *y1);
            out.push_str("\" x2=\"");
            write_f2(out, *x2);
            out.push_str("\" y2=\"");
            write_f2(out, *y2);
            out.push_str("\" stroke=\"");
            write_hex_color(out, *color);
            out.push_str("\" stroke-width=\"");
            write_f2(out, *width);
            out.push('"');
            out.push_str(dash);
            out.push_str("/>\n");
        }
        PaintOp::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            fill,
            stroke,
            stroke_width,
        } => {
            out.push_str("    <ellipse cx=\"");
            write_f2(out, *cx);
            out.push_str("\" cy=\"");
            write_f2(out, *cy);
            out.push_str("\" rx=\"");
            write_f2(out, *rx);
            out.push_str("\" ry=\"");
            write_f2(out, *ry);
            out.push_str("\" fill=\"");
            if let Some(c) = fill {
                write_hex_color(out, *c);
            } else {
                out.push_str("none");
            }
            out.push_str("\" stroke=\"");
            if let Some(c) = stroke {
                write_hex_color(out, *c);
            } else {
                out.push_str("none");
            }
            out.push_str("\" stroke-width=\"");
            write_f2(out, *stroke_width);
            out.push_str("\"/>\n");
        }
        PaintOp::FillPath { cmds, color } => {
            if !cmds.is_empty() {
                out.push_str("    <path d=\"");
                font_metrics::write_path_cmds_svg_d(out, cmds);
                out.push_str("\" fill=\"");
                write_hex_color(out, *color);
                out.push_str("\"/>\n");
            }
        }
        PaintOp::StrokePath { cmds, width, color } => {
            if !cmds.is_empty() {
                out.push_str("    <path d=\"");
                font_metrics::write_path_cmds_svg_d(out, cmds);
                out.push_str("\" fill=\"none\" stroke=\"");
                write_hex_color(out, *color);
                out.push_str("\" stroke-width=\"");
                write_f2(out, *width);
                out.push_str("\"/>\n");
            }
        }
        PaintOp::DrawImage {
            x,
            y,
            width,
            height,
            mime,
            data_base64,
        } => {
            out.push_str("    <image x=\"");
            write_f2(out, *x);
            out.push_str("\" y=\"");
            write_f2(out, *y);
            out.push_str("\" width=\"");
            write_f2(out, *width);
            out.push_str("\" height=\"");
            write_f2(out, *height);
            out.push_str("\" href=\"data:");
            out.push_str(mime);
            out.push_str(";base64,");
            out.push_str(data_base64);
            out.push_str("\"/>\n");
        }
        PaintOp::TextRun {
            x,
            y,
            text,
            font_family,
            font_size_px,
            bold,
            italic,
            underline,
            strikeout,
            color,
            width_px,
        } => {
            emit_svg_text_run(
                out,
                *x,
                *y,
                text,
                font_family,
                *font_size_px,
                *bold,
                *italic,
                *underline,
                *strikeout,
                *color,
                *width_px,
                None,
                text_as_paths,
                ratio_pct,
                spacing_pct,
            );
        }
        PaintOp::RotatedTextRun {
            x,
            y,
            text,
            font_family,
            font_size_px,
            bold,
            italic,
            underline,
            strikeout,
            color,
            width_px,
            angle_deg,
        } => {
            emit_svg_text_run(
                out,
                *x,
                *y,
                text,
                font_family,
                *font_size_px,
                *bold,
                *italic,
                *underline,
                *strikeout,
                *color,
                *width_px,
                Some(*angle_deg),
                text_as_paths,
                ratio_pct,
                spacing_pct,
            );
        }
        PaintOp::ClipRectPush {
            x,
            y,
            width,
            height,
        } => {
            state.clip_seq += 1;
            let cid = state.clip_seq;
            let d = &mut state.defs;
            d.push_str("    <clipPath id=\"clip-");
            let _ = write!(d, "{cid}");
            d.push_str("\"><rect x=\"");
            write_f2(d, *x);
            d.push_str("\" y=\"");
            write_f2(d, *y);
            d.push_str("\" width=\"");
            write_f2(d, *width);
            d.push_str("\" height=\"");
            write_f2(d, *height);
            d.push_str("\"/></clipPath>\n");

            out.push_str("    <g clip-path=\"url(#clip-");
            let _ = write!(out, "{cid}");
            out.push_str(")\">\n");
            state.clip_depth += 1;
        }
        PaintOp::ClipPop => {
            if state.clip_depth > 0 {
                out.push_str("    </g>\n");
                state.clip_depth -= 1;
            }
        }
        PaintOp::DebugBox {
            x,
            y,
            width,
            height,
            label,
            is_table,
        } => {
            let stroke = if *is_table { "#D93025" } else { "#1A73E8" };
            out.push_str("    <rect x=\"");
            write_f2(out, *x);
            out.push_str("\" y=\"");
            write_f2(out, *y);
            out.push_str("\" width=\"");
            write_f2(out, *width);
            out.push_str("\" height=\"");
            write_f2(out, *height);
            out.push_str("\" fill=\"none\" stroke=\"");
            out.push_str(stroke);
            out.push_str("\" stroke-width=\"0.8\" stroke-dasharray=\"3,2\"/>\n");
            out.push_str("    <text x=\"");
            write_f2(out, x + 2.0);
            out.push_str("\" y=\"");
            write_f2(out, (y - 2.0).max(8.0));
            out.push_str("\" font-family=\"monospace\" font-size=\"8\" fill=\"");
            out.push_str(stroke);
            out.push_str("\">");
            out.push_str(&xml_esc(label));
            out.push_str("</text>\n");
        }
        PaintOp::TextStyleHint { .. } => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_svg_text_run(
    out: &mut String,
    x: f64,
    y: f64,
    text: &str,
    font_family: &str,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    underline: bool,
    strikeout: bool,
    color: crate::units::ColorRef,
    width_px: f64,
    angle_deg: Option<f64>,
    text_as_paths: bool,
    ratio_pct: u16,
    spacing_pct: i16,
) {
    if text_as_paths {
        let has_rot = angle_deg.is_some_and(|a| a.abs() > 1e-6);
        if let Some(ang) = angle_deg
            && has_rot
        {
            out.push_str("    <g transform=\"rotate(");
            write_f2(out, ang);
            out.push(' ');
            write_f2(out, x);
            out.push(' ');
            write_f2(out, y);
            out.push_str(")\">\n");
        }
        let (cmds, _) = font_metrics::outline_text_run_with_font(
            text,
            x,
            y,
            font_family,
            font_size_px,
            bold,
            italic,
            ratio_pct,
            spacing_pct,
        );
        if !cmds.is_empty() {
            out.push_str("    <path d=\"");
            font_metrics::write_path_cmds_svg_d(out, &cmds);
            out.push_str("\" fill=\"");
            write_hex_color(out, color);
            out.push_str("\"/>\n");
        }
        if underline {
            out.push_str("    <line x1=\"");
            write_f2(out, x);
            out.push_str("\" y1=\"");
            write_f2(out, y + 2.0);
            out.push_str("\" x2=\"");
            write_f2(out, x + width_px);
            out.push_str("\" y2=\"");
            write_f2(out, y + 2.0);
            out.push_str("\" stroke=\"");
            write_hex_color(out, color);
            out.push_str("\" stroke-width=\"0.9\"/>\n");
        }
        if strikeout {
            let sy = y - font_size_px * 0.35;
            out.push_str("    <line x1=\"");
            write_f2(out, x);
            out.push_str("\" y1=\"");
            write_f2(out, sy);
            out.push_str("\" x2=\"");
            write_f2(out, x + width_px);
            out.push_str("\" y2=\"");
            write_f2(out, sy);
            out.push_str("\" stroke=\"");
            write_hex_color(out, color);
            out.push_str("\" stroke-width=\"0.9\"/>\n");
        }
        if has_rot {
            out.push_str("    </g>\n");
        }
        return;
    }

    let weight = if bold { " font-weight=\"bold\"" } else { "" };
    let style = if italic { " font-style=\"italic\"" } else { "" };
    let deco = match (underline, strikeout) {
        (true, true) => " text-decoration=\"underline line-through\"",
        (true, false) => " text-decoration=\"underline\"",
        (false, true) => " text-decoration=\"line-through\"",
        (false, false) => "",
    };

    out.push_str("    <text x=\"");
    write_f2(out, x);
    out.push_str("\" y=\"");
    write_f2(out, y);
    out.push_str("\" font-family=\"");
    out.push_str(&xml_esc(font_family));
    out.push_str("\" font-size=\"");
    write_f2(out, font_size_px);
    out.push_str("\" fill=\"");
    write_hex_color(out, color);
    out.push('"');
    out.push_str(weight);
    out.push_str(style);
    out.push_str(deco);

    if spacing_pct != 0 {
        let ls_px = font_size_px * (f64::from(spacing_pct) / 100.0);
        out.push_str(" letter-spacing=\"");
        write_f2(out, ls_px);
        out.push_str("px\"");
    }

    let has_rot = angle_deg.is_some_and(|a| a.abs() > 1e-6);
    let has_scale = ratio_pct != 100;
    if has_rot || has_scale {
        out.push_str(" transform=\"");
        if let Some(ang) = angle_deg
            && has_rot
        {
            out.push_str("rotate(");
            write_f2(out, ang);
            out.push(' ');
            write_f2(out, x);
            out.push(' ');
            write_f2(out, y);
            out.push(')');
            if has_scale {
                out.push(' ');
            }
        }
        if has_scale {
            let ratio = f64::from(ratio_pct.max(10)) / 100.0;
            out.push_str("translate(");
            write_f2(out, x);
            out.push(',');
            write_f2(out, y);
            out.push_str(") scale(");
            write_f3(out, ratio);
            out.push_str(",1) translate(");
            write_f2(out, -x);
            out.push(',');
            write_f2(out, -y);
            out.push(')');
        }
        out.push('"');
    }

    out.push_str(" xml:space=\"preserve\">");
    out.push_str(&xml_esc(text));
    out.push_str("</text>\n");
}

// ============================================================================
// Paint IR v2 Layered SVG Backend
// ============================================================================

use crate::paint::{
    BackendCapabilities, BlendMode, BorderLineStyle, ClipShape, ControlMarkKind, EmbossMode,
    FillRule, FontResourceId, GradientStop, GroupMetadata, ImageEffectKind, ImageEffectSpec,
    ImageFillMode, ImageResourceId, LayerNode, LineCap, LineJoin, LinkAnnotation, LinkTarget,
    LoweringOptions, PaintBrush, PaintColor, PaintCommand, PaintDocument, PaintPlane,
    RenderProfile as PaintProfile, ResourceArena, RubyRun, SceneLayerTree, SemanticRole,
    SpreadMode, StrikeoutStyle, StrokeGeometry, StrokeStyle, SymMarkKind, SymMarkPosition,
    TextDecorations, TextOutlineStyle, TextShadowKind, Transform2D, UnderlinePosition,
    UnderlineStyle, VectorPath, fnv1a_64, lower_scene_tree_for_backend,
};
use crate::renderer::fast_fmt::{
    write_paint_hex_color, write_transform_svg_matrix, write_vector_path_svg_d,
};
use crate::units::RectPx;
use base64::Engine as _;
use std::collections::{BTreeMap, BTreeSet};

/// Configuration options for Paint IR v2 layered SVG output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvgRenderOptions {
    /// Emit glyphs as font-free vector `<path>` outlines instead of `<text>`.
    pub text_as_paths: bool,
    /// Embed fonts stored in `ResourceArena` as `@font-face` CSS rules inside `<style>`.
    pub embed_fonts: bool,
    /// When `true`, subset TrueType fonts in `ResourceArena` to only the codepoints used on the
    /// page via `crate::renderer::font_subset::subset_ttf` and embed compact base64 `@font-face`
    /// rules directly inside `<defs><style>`.
    pub embed_subset_fonts: bool,
    /// Include `DebugBox` overlays when the page profile is `RenderProfile::Screen`.
    pub include_debug: bool,
    /// Automatic lowering tuning for gradients not natively supported by SVG (conical/square).
    pub lowering: LoweringOptions,
}

impl Default for SvgRenderOptions {
    fn default() -> Self {
        Self {
            text_as_paths: false,
            embed_fonts: true,
            embed_subset_fonts: false,
            include_debug: false,
            lowering: LoweringOptions::default(),
        }
    }
}

/// Declare the canonical [`BackendCapabilities`] of the SVG backend.
pub fn svg_capabilities() -> BackendCapabilities {
    BackendCapabilities::svg()
}

/// Render every page of a Paint IR v2 [`PaintDocument`] into deterministic layered SVG strings.
pub fn render_paint_document_to_svg(doc: &PaintDocument) -> Vec<String> {
    render_paint_document_to_svg_with_options(doc, &SvgRenderOptions::default())
}

/// Render every page of a Paint IR v2 [`PaintDocument`] into SVG strings with explicit options.
pub fn render_paint_document_to_svg_with_options(
    doc: &PaintDocument,
    options: &SvgRenderOptions,
) -> Vec<String> {
    doc.pages
        .iter()
        .map(|page| {
            let mut merged_links = page.links.clone();
            if merged_links.is_empty() && !page.tree.links.is_empty() {
                merged_links.extend(page.tree.links.iter().cloned());
            }
            render_scene_tree_to_svg_with_options(
                &page.tree,
                &doc.resources,
                &merged_links,
                options,
            )
        })
        .collect()
}

/// Render a single Paint IR v2 [`SceneLayerTree`] to a standalone layered SVG document.
pub fn render_scene_tree_to_svg(
    tree: &SceneLayerTree,
    arena: &ResourceArena,
    links: &[LinkAnnotation],
) -> String {
    render_scene_tree_to_svg_with_options(tree, arena, links, &SvgRenderOptions::default())
}

/// Render a single Paint IR v2 [`SceneLayerTree`] to a standalone layered SVG document with options.
pub fn render_scene_tree_to_svg_with_options(
    tree: &SceneLayerTree,
    arena: &ResourceArena,
    links: &[LinkAnnotation],
    options: &SvgRenderOptions,
) -> String {
    let caps = BackendCapabilities::svg();
    let (lowered_tree, _) = lower_scene_tree_for_backend(tree, &caps, &options.lowering);

    // Pre-scan path frequencies (for `<defs>`/`<use>` deduplication) and used Unicode chars
    // (for compact TrueType subset `@font-face` embedding).
    let mut prescan = prescan_scene_tree_for_svg(&lowered_tree);

    let mut state = SvgV2State::new(
        arena,
        options,
        lowered_tree.profile,
        std::mem::take(&mut prescan.path_counts),
    );
    let mut body = String::with_capacity(4096);

    // Collect combined hyperlinks (both parameter links and tree-embedded links, deduplicated).
    let mut all_links: Vec<LinkAnnotation> = Vec::new();
    for link in links.iter().chain(lowered_tree.links.iter()) {
        if (!options.lowering.strip_unsafe_links || link.is_safe_target())
            && !all_links.contains(link)
        {
            all_links.push(link.clone());
        }
    }

    // Emit the 4 canonical planes strictly back-to-front.
    for plane in PaintPlane::ALL {
        body.push_str("  <g data-plane=\"");
        body.push_str(plane.svg_name());
        body.push_str("\">\n");
        if let Some(layer) = lowered_tree.plane(plane) {
            emit_v2_nodes_sorted(&mut body, &mut state, &layer.nodes, 4);
        }
        body.push_str("  </g>\n");
    }

    // Merge any Annotation commands encountered during traversal.
    for link in std::mem::take(&mut state.collected_links) {
        if (!options.lowering.strip_unsafe_links || link.is_safe_target())
            && !all_links.contains(&link)
        {
            all_links.push(link);
        }
    }

    if !all_links.is_empty() {
        body.push_str("  <g data-plane=\"annotations\">\n");
        for link in &all_links {
            emit_v2_link_annotation(&mut body, link, 4);
        }
        body.push_str("  </g>\n");
    }

    let mut svg = String::with_capacity(512 + state.defs.len() + body.len());
    svg.push_str(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"",
    );
    write_f2(&mut svg, lowered_tree.width_px);
    svg.push_str("\" height=\"");
    write_f2(&mut svg, lowered_tree.height_px);
    svg.push_str("\" viewBox=\"0 0 ");
    write_f2(&mut svg, lowered_tree.width_px);
    svg.push(' ');
    write_f2(&mut svg, lowered_tree.height_px);
    svg.push_str("\">\n  <title>Page ");
    let _ = write!(svg, "{}", lowered_tree.page_index + 1);
    svg.push_str("</title>\n");

    let font_style =
        if (options.embed_fonts || options.embed_subset_fonts) && !arena.fonts().is_empty() {
            if options.embed_subset_fonts {
                build_embedded_subset_font_css(arena, &prescan)
            } else {
                build_embedded_font_css(arena)
            }
        } else {
            String::new()
        };

    if !state.defs.is_empty() || !font_style.is_empty() {
        svg.push_str("  <defs>\n");
        if !font_style.is_empty() {
            svg.push_str(&font_style);
        }
        svg.push_str(&state.defs);
        svg.push_str("  </defs>\n");
    }

    svg.push_str(&body);
    svg.push_str("</svg>\n");
    hoist_common_font_family(&svg).unwrap_or(svg)
}

struct SvgPrescan {
    path_counts: BTreeMap<u64, usize>,
    chars_by_font_id: BTreeMap<FontResourceId, BTreeSet<char>>,
    chars_by_family: BTreeMap<String, BTreeSet<char>>,
    all_chars: BTreeSet<char>,
}

fn prescan_scene_tree_for_svg(tree: &SceneLayerTree) -> SvgPrescan {
    let mut out = SvgPrescan {
        path_counts: BTreeMap::new(),
        chars_by_font_id: BTreeMap::new(),
        chars_by_family: BTreeMap::new(),
        all_chars: BTreeSet::new(),
    };
    let mut d_buf = String::with_capacity(128);
    for plane in PaintPlane::ALL {
        if let Some(layer) = tree.plane(plane) {
            prescan_nodes(&layer.nodes, &mut out, &mut d_buf);
        }
    }
    out
}

fn prescan_nodes(nodes: &[LayerNode], out: &mut SvgPrescan, d_buf: &mut String) {
    for node in nodes {
        match node {
            LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
                prescan_nodes(children, out, d_buf);
            }
            LayerNode::Transform { child, .. }
            | LayerNode::Clip { child, .. }
            | LayerNode::Opacity { child, .. } => {
                prescan_nodes(std::slice::from_ref(child.as_ref()), out, d_buf);
            }
            LayerNode::Leaf { commands } => {
                for cmd in commands {
                    match cmd {
                        PaintCommand::FillPath { path, .. }
                        | PaintCommand::StrokePath { path, .. }
                        | PaintCommand::DrawGlyphOutline { path, .. } => {
                            if !path.is_empty() {
                                d_buf.clear();
                                write_vector_path_svg_d(d_buf, path);
                                let h = fnv1a_64(d_buf.as_bytes());
                                *out.path_counts.entry(h).or_insert(0) += 1;
                            }
                        }
                        PaintCommand::DrawText {
                            text,
                            font_family,
                            font_resource_id,
                            decorations,
                            ..
                        } => {
                            for ch in text.chars() {
                                out.all_chars.insert(ch);
                                if let Some(fid) = font_resource_id {
                                    out.chars_by_font_id.entry(*fid).or_default().insert(ch);
                                }
                                if !font_family.is_empty() {
                                    out.chars_by_family
                                        .entry(font_family.clone())
                                        .or_default()
                                        .insert(ch);
                                }
                            }
                            if let Some(ruby) = &decorations.ruby {
                                for ch in ruby.sub_text.chars() {
                                    out.all_chars.insert(ch);
                                    if let Some(fid) = font_resource_id {
                                        out.chars_by_font_id.entry(*fid).or_default().insert(ch);
                                    }
                                    if !font_family.is_empty() {
                                        out.chars_by_family
                                            .entry(font_family.clone())
                                            .or_default()
                                            .insert(ch);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

struct SvgV2State<'a> {
    arena: &'a ResourceArena,
    options: &'a SvgRenderOptions,
    profile: PaintProfile,
    defs: String,
    grad_dedup: BTreeMap<String, String>,
    hatch_dedup: BTreeMap<String, String>,
    img_pattern_dedup: BTreeMap<String, String>,
    clip_dedup: BTreeMap<String, String>,
    image_sym_dedup: BTreeMap<ImageResourceId, String>,
    inline_image_sym_dedup: BTreeMap<u64, String>,
    path_counts: BTreeMap<u64, usize>,
    path_def_dedup: BTreeMap<u64, String>,
    filter_dedup: BTreeMap<(u8, i8, i8, u8, bool), String>,
    collected_links: Vec<LinkAnnotation>,
}

impl<'a> SvgV2State<'a> {
    fn new(
        arena: &'a ResourceArena,
        options: &'a SvgRenderOptions,
        profile: PaintProfile,
        path_counts: BTreeMap<u64, usize>,
    ) -> Self {
        Self {
            arena,
            options,
            profile,
            defs: String::new(),
            grad_dedup: BTreeMap::new(),
            hatch_dedup: BTreeMap::new(),
            img_pattern_dedup: BTreeMap::new(),
            clip_dedup: BTreeMap::new(),
            image_sym_dedup: BTreeMap::new(),
            inline_image_sym_dedup: BTreeMap::new(),
            path_counts,
            path_def_dedup: BTreeMap::new(),
            filter_dedup: BTreeMap::new(),
            collected_links: Vec::new(),
        }
    }

    /// Register a repeated vector path (`count >= 2`) inside `<defs>` by content hash, returning
    /// its `<path id="...">` identifier for `<use href="#..."/>` deduplication.
    fn ensure_dedup_path(&mut self, path: &VectorPath) -> Option<String> {
        let mut d = String::with_capacity(64);
        write_vector_path_svg_d(&mut d, path);
        let h = fnv1a_64(d.as_bytes());
        if self.path_counts.get(&h).copied().unwrap_or(0) < 2 {
            return None;
        }
        if let Some(existing) = self.path_def_dedup.get(&h) {
            return Some(existing.clone());
        }
        let pid = format!("path-v2-{}", self.path_def_dedup.len() + 1);
        self.defs.push_str("    <path id=\"");
        self.defs.push_str(&pid);
        self.defs.push_str("\" d=\"");
        self.defs.push_str(&d);
        self.defs.push_str("\"/>\n");
        self.path_def_dedup.insert(h, pid.clone());
        Some(pid)
    }

    fn ensure_inline_image_symbol(&mut self, mime: &str, data_base64: &str) -> String {
        let mut hash_input = Vec::with_capacity(mime.len() + 1 + data_base64.len());
        hash_input.extend_from_slice(mime.as_bytes());
        hash_input.push(0);
        hash_input.extend_from_slice(data_base64.as_bytes());
        let h = fnv1a_64(&hash_input);
        if let Some(existing) = self.inline_image_sym_dedup.get(&h) {
            return existing.clone();
        }
        let sym_id = format!("inl-img-{}", self.inline_image_sym_dedup.len() + 1);
        self.defs.push_str("    <symbol id=\"");
        self.defs.push_str(&sym_id);
        self.defs
            .push_str("\" viewBox=\"0 0 1 1\" preserveAspectRatio=\"none\"><image width=\"1\" height=\"1\" preserveAspectRatio=\"none\" href=\"data:");
        self.defs.push_str(&xml_esc(mime));
        self.defs.push_str(";base64,");
        self.defs.push_str(data_base64);
        self.defs.push_str("\"/></symbol>\n");
        self.inline_image_sym_dedup.insert(h, sym_id.clone());
        sym_id
    }

    fn ensure_image_symbol(&mut self, id: ImageResourceId) -> Option<String> {
        if let Some(existing) = self.image_sym_dedup.get(&id) {
            return Some(existing.clone());
        }
        let img = self.arena.get_image(id)?;
        let sym_id = id.svg_id();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&img.data);
        self.defs.push_str("    <symbol id=\"");
        self.defs.push_str(&sym_id);
        self.defs
            .push_str("\" viewBox=\"0 0 1 1\" preserveAspectRatio=\"none\"><image width=\"1\" height=\"1\" preserveAspectRatio=\"none\" href=\"data:");
        self.defs.push_str(&xml_esc(&img.mime));
        self.defs.push_str(";base64,");
        self.defs.push_str(&b64);
        self.defs.push_str("\"/></symbol>\n");
        self.image_sym_dedup.insert(id, sym_id.clone());
        Some(sym_id)
    }

    fn ensure_clip(&mut self, shape: &ClipShape) -> String {
        let mut key = String::with_capacity(64);
        match shape {
            ClipShape::Rect(r) => {
                key.push_str("R:");
                write_f2(&mut key, r.x);
                key.push(',');
                write_f2(&mut key, r.y);
                key.push(',');
                write_f2(&mut key, r.width);
                key.push(',');
                write_f2(&mut key, r.height);
            }
            ClipShape::RoundedRect { rect, rx, ry } => {
                key.push_str("RR:");
                write_f2(&mut key, rect.x);
                key.push(',');
                write_f2(&mut key, rect.y);
                key.push(',');
                write_f2(&mut key, rect.width);
                key.push(',');
                write_f2(&mut key, rect.height);
                key.push(',');
                write_f2(&mut key, *rx);
                key.push(',');
                write_f2(&mut key, *ry);
            }
            ClipShape::VectorPath { path, fill_rule } => {
                key.push_str(match fill_rule {
                    FillRule::NonZero => "PN:",
                    FillRule::EvenOdd => "PE:",
                });
                write_vector_path_svg_d(&mut key, path);
            }
        }
        if let Some(existing) = self.clip_dedup.get(&key) {
            return existing.clone();
        }
        let cid = format!("clip-v2-{}", self.clip_dedup.len() + 1);
        self.defs.push_str("    <clipPath id=\"");
        self.defs.push_str(&cid);
        self.defs.push_str("\">");
        match shape {
            ClipShape::Rect(r) => {
                self.defs.push_str("<rect x=\"");
                write_f2(&mut self.defs, r.x);
                self.defs.push_str("\" y=\"");
                write_f2(&mut self.defs, r.y);
                self.defs.push_str("\" width=\"");
                write_f2(&mut self.defs, r.width.max(0.0));
                self.defs.push_str("\" height=\"");
                write_f2(&mut self.defs, r.height.max(0.0));
                self.defs.push_str("\"/>");
            }
            ClipShape::RoundedRect { rect, rx, ry } => {
                self.defs.push_str("<rect x=\"");
                write_f2(&mut self.defs, rect.x);
                self.defs.push_str("\" y=\"");
                write_f2(&mut self.defs, rect.y);
                self.defs.push_str("\" width=\"");
                write_f2(&mut self.defs, rect.width.max(0.0));
                self.defs.push_str("\" height=\"");
                write_f2(&mut self.defs, rect.height.max(0.0));
                self.defs.push_str("\" rx=\"");
                write_f2(&mut self.defs, rx.max(0.0));
                self.defs.push_str("\" ry=\"");
                write_f2(&mut self.defs, ry.max(0.0));
                self.defs.push_str("\"/>");
            }
            ClipShape::VectorPath { path, fill_rule } => {
                self.defs.push_str("<path d=\"");
                write_vector_path_svg_d(&mut self.defs, path);
                self.defs.push('"');
                if *fill_rule == FillRule::EvenOdd {
                    self.defs.push_str(" clip-rule=\"evenodd\"");
                }
                self.defs.push_str("/>");
            }
        }
        self.defs.push_str("</clipPath>\n");
        self.clip_dedup.insert(key, cid.clone());
        cid
    }

    fn ensure_linear_gradient(
        &mut self,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        stops: &[GradientStop],
        spread: SpreadMode,
    ) -> String {
        let mut key = String::with_capacity(96);
        key.push_str("LG:");
        write_f2(&mut key, x0);
        key.push(',');
        write_f2(&mut key, y0);
        key.push(',');
        write_f2(&mut key, x1);
        key.push(',');
        write_f2(&mut key, y1);
        key.push(':');
        key.push_str(svg_spread_method(spread));
        append_stops_key(&mut key, stops);

        if let Some(existing) = self.grad_dedup.get(&key) {
            return existing.clone();
        }
        let gid = format!("grad-v2-{}", self.grad_dedup.len() + 1);
        self.defs.push_str("    <linearGradient id=\"");
        self.defs.push_str(&gid);
        self.defs
            .push_str("\" gradientUnits=\"userSpaceOnUse\" x1=\"");
        write_f2(&mut self.defs, x0);
        self.defs.push_str("\" y1=\"");
        write_f2(&mut self.defs, y0);
        self.defs.push_str("\" x2=\"");
        write_f2(&mut self.defs, x1);
        self.defs.push_str("\" y2=\"");
        write_f2(&mut self.defs, y1);
        self.defs.push('"');
        if spread != SpreadMode::Pad {
            self.defs.push_str(" spreadMethod=\"");
            self.defs.push_str(svg_spread_method(spread));
            self.defs.push('"');
        }
        self.defs.push_str(">\n");
        write_svg_gradient_stops(&mut self.defs, stops);
        self.defs.push_str("    </linearGradient>\n");
        self.grad_dedup.insert(key, gid.clone());
        gid
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_radial_gradient(
        &mut self,
        cx: f64,
        cy: f64,
        r: f64,
        fx: f64,
        fy: f64,
        stops: &[GradientStop],
        spread: SpreadMode,
    ) -> String {
        let mut key = String::with_capacity(96);
        key.push_str("RG:");
        write_f2(&mut key, cx);
        key.push(',');
        write_f2(&mut key, cy);
        key.push(',');
        write_f2(&mut key, r);
        key.push(',');
        write_f2(&mut key, fx);
        key.push(',');
        write_f2(&mut key, fy);
        key.push(':');
        key.push_str(svg_spread_method(spread));
        append_stops_key(&mut key, stops);

        if let Some(existing) = self.grad_dedup.get(&key) {
            return existing.clone();
        }
        let gid = format!("grad-v2-{}", self.grad_dedup.len() + 1);
        self.defs.push_str("    <radialGradient id=\"");
        self.defs.push_str(&gid);
        self.defs
            .push_str("\" gradientUnits=\"userSpaceOnUse\" cx=\"");
        write_f2(&mut self.defs, cx);
        self.defs.push_str("\" cy=\"");
        write_f2(&mut self.defs, cy);
        self.defs.push_str("\" r=\"");
        write_f2(&mut self.defs, r.max(0.01));
        self.defs.push_str("\" fx=\"");
        write_f2(&mut self.defs, fx);
        self.defs.push_str("\" fy=\"");
        write_f2(&mut self.defs, fy);
        self.defs.push('"');
        if spread != SpreadMode::Pad {
            self.defs.push_str(" spreadMethod=\"");
            self.defs.push_str(svg_spread_method(spread));
            self.defs.push('"');
        }
        self.defs.push_str(">\n");
        write_svg_gradient_stops(&mut self.defs, stops);
        self.defs.push_str("    </radialGradient>\n");
        self.grad_dedup.insert(key, gid.clone());
        gid
    }

    fn ensure_hatch_pattern(
        &mut self,
        kind: HatchStyle,
        fg: PaintColor,
        bg: Option<PaintColor>,
        spacing_pt: f64,
        line_width_pt: f64,
    ) -> String {
        let pitch = (spacing_pt * (96.0 / 72.0)).clamp(2.0, 256.0);
        let lw = (line_width_pt * (96.0 / 72.0)).clamp(0.25, pitch * 0.5);
        let mut key = String::with_capacity(64);
        let _ = write!(
            key,
            "H:{kind:?}:{:02X}{:02X}{:02X}{:02X}:",
            fg.r, fg.g, fg.b, fg.a
        );
        if let Some(b) = bg {
            let _ = write!(key, "{:02X}{:02X}{:02X}{:02X}:", b.r, b.g, b.b, b.a);
        } else {
            key.push_str("none:");
        }
        write_f2(&mut key, pitch);
        key.push(':');
        write_f2(&mut key, lw);

        if let Some(existing) = self.hatch_dedup.get(&key) {
            return existing.clone();
        }
        let hid = format!("hatch-v2-{}", self.hatch_dedup.len() + 1);
        let half = pitch * 0.5;
        self.defs.push_str("    <pattern id=\"");
        self.defs.push_str(&hid);
        self.defs.push_str("\" width=\"");
        write_f2(&mut self.defs, pitch);
        self.defs.push_str("\" height=\"");
        write_f2(&mut self.defs, pitch);
        self.defs.push_str("\" patternUnits=\"userSpaceOnUse\">\n");
        if let Some(bg_col) = bg {
            self.defs.push_str("      <rect width=\"");
            write_f2(&mut self.defs, pitch);
            self.defs.push_str("\" height=\"");
            write_f2(&mut self.defs, pitch);
            self.defs.push_str("\" fill=\"");
            write_paint_hex_color(&mut self.defs, bg_col);
            self.defs.push('"');
            if bg_col.a < 255 {
                self.defs.push_str(" fill-opacity=\"");
                write_f3(&mut self.defs, f64::from(bg_col.alpha_f32()));
                self.defs.push('"');
            }
            self.defs.push_str("/>\n");
        }
        let emit_tile_line = |defs: &mut String, x1: f64, y1: f64, x2: f64, y2: f64| {
            defs.push_str("      <line x1=\"");
            write_f2(defs, x1);
            defs.push_str("\" y1=\"");
            write_f2(defs, y1);
            defs.push_str("\" x2=\"");
            write_f2(defs, x2);
            defs.push_str("\" y2=\"");
            write_f2(defs, y2);
            defs.push_str("\" stroke=\"");
            write_paint_hex_color(defs, fg);
            defs.push_str("\" stroke-width=\"");
            write_f2(defs, lw);
            defs.push('"');
            if fg.a < 255 {
                defs.push_str(" stroke-opacity=\"");
                write_f3(defs, f64::from(fg.alpha_f32()));
                defs.push('"');
            }
            defs.push_str("/>\n");
        };
        match kind {
            HatchStyle::Horizontal => emit_tile_line(&mut self.defs, 0.0, half, pitch, half),
            HatchStyle::Vertical => emit_tile_line(&mut self.defs, half, 0.0, half, pitch),
            // Hancom convention: Slash = ＼ (top-left -> bottom-right), BackSlash = ／ (bottom-left -> top-right)
            HatchStyle::Slash => emit_tile_line(&mut self.defs, 0.0, 0.0, pitch, pitch),
            HatchStyle::BackSlash => emit_tile_line(&mut self.defs, 0.0, pitch, pitch, 0.0),
            HatchStyle::Cross => {
                emit_tile_line(&mut self.defs, 0.0, half, pitch, half);
                emit_tile_line(&mut self.defs, half, 0.0, half, pitch);
            }
            HatchStyle::CrossDiagonal => {
                emit_tile_line(&mut self.defs, 0.0, 0.0, pitch, pitch);
                emit_tile_line(&mut self.defs, 0.0, pitch, pitch, 0.0);
            }
        }
        self.defs.push_str("    </pattern>\n");
        self.hatch_dedup.insert(key, hid.clone());
        hid
    }

    fn ensure_image_pattern(
        &mut self,
        resource_id: ImageResourceId,
        mode: ImageFillMode,
        opacity: f32,
        transform: Transform2D,
        target_bbox: RectPx,
    ) -> Option<String> {
        let sym_id = self.ensure_image_symbol(resource_id)?;
        let img = self.arena.get_image(resource_id)?;
        let nat_w = f64::from(img.width_px.unwrap_or(64).max(1));
        let nat_h = f64::from(img.height_px.unwrap_or(64).max(1));
        let mut key = String::with_capacity(96);
        let _ = write!(key, "IP:{}:{mode:?}:", resource_id.0);
        write_f3(&mut key, f64::from(opacity));
        key.push(':');
        write_transform_svg_matrix(&mut key, &transform);
        key.push(':');
        write_f2(&mut key, target_bbox.x);
        key.push(',');
        write_f2(&mut key, target_bbox.y);
        key.push(',');
        write_f2(&mut key, target_bbox.width);
        key.push(',');
        write_f2(&mut key, target_bbox.height);

        if let Some(existing) = self.img_pattern_dedup.get(&key) {
            return Some(existing.clone());
        }
        let pid = format!("imgpat-v2-{}", self.img_pattern_dedup.len() + 1);
        let is_tiled = matches!(
            mode,
            ImageFillMode::TileAll
                | ImageFillMode::TileHorzTop
                | ImageFillMode::TileHorzBottom
                | ImageFillMode::TileVertLeft
                | ImageFillMode::TileVertRight
        );
        let (pw, ph, ix, iy, iw, ih) = if is_tiled {
            (nat_w, nat_h, 0.0, 0.0, nat_w, nat_h)
        } else {
            let bw = target_bbox.width.max(1.0);
            let bh = target_bbox.height.max(1.0);
            let (iw, ih) = match mode {
                ImageFillMode::Total => (bw, bh),
                ImageFillMode::Zoom => {
                    let s = (bw / nat_w).min(bh / nat_h);
                    (nat_w * s, nat_h * s)
                }
                _ => (nat_w, nat_h),
            };
            let ix = match mode {
                ImageFillMode::LeftTop | ImageFillMode::LeftCenter | ImageFillMode::LeftBottom => {
                    0.0
                }
                ImageFillMode::RightTop
                | ImageFillMode::RightCenter
                | ImageFillMode::RightBottom => bw - iw,
                _ => (bw - iw) * 0.5,
            };
            let iy = match mode {
                ImageFillMode::LeftTop | ImageFillMode::CenterTop | ImageFillMode::RightTop => 0.0,
                ImageFillMode::LeftBottom
                | ImageFillMode::CenterBottom
                | ImageFillMode::RightBottom => bh - ih,
                _ => (bh - ih) * 0.5,
            };
            (bw, bh, ix, iy, iw, ih)
        };

        self.defs.push_str("    <pattern id=\"");
        self.defs.push_str(&pid);
        self.defs
            .push_str("\" patternUnits=\"userSpaceOnUse\" x=\"");
        write_f2(&mut self.defs, target_bbox.x);
        self.defs.push_str("\" y=\"");
        write_f2(&mut self.defs, target_bbox.y);
        self.defs.push_str("\" width=\"");
        write_f2(&mut self.defs, pw);
        self.defs.push_str("\" height=\"");
        write_f2(&mut self.defs, ph);
        self.defs.push('"');
        if !transform.is_identity() && transform.is_finite() {
            self.defs.push_str(" patternTransform=\"");
            write_transform_svg_matrix(&mut self.defs, &transform);
            self.defs.push('"');
        }
        self.defs.push_str(">\n      <use href=\"#");
        self.defs.push_str(&sym_id);
        self.defs.push_str("\" x=\"");
        write_f2(&mut self.defs, ix);
        self.defs.push_str("\" y=\"");
        write_f2(&mut self.defs, iy);
        self.defs.push_str("\" width=\"");
        write_f2(&mut self.defs, iw);
        self.defs.push_str("\" height=\"");
        write_f2(&mut self.defs, ih);
        self.defs.push('"');
        if (opacity - 1.0).abs() > 1e-4 {
            self.defs.push_str(" opacity=\"");
            write_f3(&mut self.defs, f64::from(opacity.clamp(0.0, 1.0)));
            self.defs.push('"');
        }
        self.defs.push_str("/>\n    </pattern>\n");
        self.img_pattern_dedup.insert(key, pid.clone());
        Some(pid)
    }

    fn ensure_image_effect_filter(&mut self, effect: ImageEffectSpec) -> Option<String> {
        let is_noop = effect.kind == ImageEffectKind::RealPic
            && effect.brightness == 0
            && effect.contrast == 0
            && !effect.watermark;
        if is_noop {
            return None;
        }
        let kind_tag = match effect.kind {
            ImageEffectKind::RealPic => 0u8,
            ImageEffectKind::GrayScale => 1,
            ImageEffectKind::BlackWhite => 2,
            ImageEffectKind::Pattern8x8 => 3,
        };
        let effect_key = (
            kind_tag,
            effect.brightness,
            effect.contrast,
            effect.alpha,
            effect.watermark,
        );
        if let Some(existing) = self.filter_dedup.get(&effect_key) {
            return Some(existing.clone());
        }
        let fid = format!("fx-v2-{}", self.filter_dedup.len() + 1);
        self.defs.push_str("    <filter id=\"");
        self.defs.push_str(&fid);
        self.defs.push_str("\">");
        match effect.kind {
            ImageEffectKind::GrayScale
            | ImageEffectKind::BlackWhite
            | ImageEffectKind::Pattern8x8 => {
                self.defs
                    .push_str("<feColorMatrix type=\"saturate\" values=\"0\"/>");
            }
            ImageEffectKind::RealPic => {}
        }
        let bright = if effect.watermark {
            (f64::from(effect.brightness) + 70.0).clamp(-100.0, 100.0)
        } else {
            f64::from(effect.brightness)
        };
        let contrast = if effect.watermark {
            (f64::from(effect.contrast) - 50.0).clamp(-100.0, 100.0)
        } else {
            f64::from(effect.contrast)
        };
        if bright.abs() > 0.5 || contrast.abs() > 0.5 || effect.kind == ImageEffectKind::BlackWhite
        {
            let slope = if effect.kind == ImageEffectKind::BlackWhite {
                4.0
            } else {
                ((100.0 + contrast) / 100.0).clamp(0.1, 3.0)
            };
            let intercept = if effect.kind == ImageEffectKind::BlackWhite {
                -1.5
            } else {
                0.5 * (1.0 - slope) + bright / 200.0
            };
            self.defs.push_str("<feComponentTransfer>");
            for ch in ["feFuncR", "feFuncG", "feFuncB"] {
                self.defs.push('<');
                self.defs.push_str(ch);
                self.defs.push_str(" type=\"linear\" slope=\"");
                write_f3(&mut self.defs, slope);
                self.defs.push_str("\" intercept=\"");
                write_f3(&mut self.defs, intercept);
                self.defs.push_str("\"/>");
            }
            self.defs.push_str("</feComponentTransfer>");
        }
        self.defs.push_str("</filter>\n");
        self.filter_dedup.insert(effect_key, fid.clone());
        Some(fid)
    }

    /// Resolve a [`PaintBrush`] into an SVG `(fill_attr, optional_fill_opacity)` pair.
    fn resolve_brush_fill(
        &mut self,
        brush: &PaintBrush,
        target_bbox: RectPx,
    ) -> (String, Option<f64>) {
        match brush {
            PaintBrush::Solid(c) => {
                let mut hex = String::with_capacity(8);
                write_paint_hex_color(&mut hex, *c);
                let op = if c.a < 255 {
                    Some(f64::from(c.alpha_f32()))
                } else {
                    None
                };
                (hex, op)
            }
            PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                spread,
            } => {
                if stops.is_empty() {
                    return ("none".to_string(), None);
                }
                let gid = self.ensure_linear_gradient(*x0, *y0, *x1, *y1, stops, *spread);
                (format!("url(#{gid})"), None)
            }
            PaintBrush::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                stops,
                spread,
            } => {
                if stops.is_empty() {
                    return ("none".to_string(), None);
                }
                let gid = self.ensure_radial_gradient(*cx, *cy, *r, *fx, *fy, stops, *spread);
                (format!("url(#{gid})"), None)
            }
            PaintBrush::ConicalGradient { stops, .. }
            | PaintBrush::SquareGradient { stops, .. } => {
                // Fallback if caller bypassed lowering: sample midpoint stop deterministically.
                let mid = crate::paint::sample_gradient_stops(stops, 0.5);
                let mut hex = String::with_capacity(8);
                write_paint_hex_color(&mut hex, mid);
                let op = (mid.a < 255).then(|| f64::from(mid.alpha_f32()));
                (hex, op)
            }
            PaintBrush::HatchPattern {
                kind,
                fg,
                bg,
                spacing_pt,
                line_width_pt,
            } => {
                let hid = self.ensure_hatch_pattern(*kind, *fg, *bg, *spacing_pt, *line_width_pt);
                (format!("url(#{hid})"), None)
            }
            PaintBrush::ImagePattern {
                resource_id,
                mode,
                opacity,
                transform,
            } => {
                if let Some(pid) = self.ensure_image_pattern(
                    *resource_id,
                    *mode,
                    *opacity,
                    *transform,
                    target_bbox,
                ) {
                    (format!("url(#{pid})"), None)
                } else {
                    ("none".to_string(), None)
                }
            }
        }
    }
}

fn build_embedded_font_css(arena: &ResourceArena) -> String {
    let mut css = String::new();
    css.push_str("    <style>\n");
    for font in arena.fonts() {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&font.data);
        let weight = if font.bold { "bold" } else { "normal" };
        let style = if font.italic { "italic" } else { "normal" };
        css.push_str("      @font-face { font-family: \"");
        css.push_str(&xml_esc(&font.family));
        css.push_str("\"; font-weight: ");
        css.push_str(weight);
        css.push_str("; font-style: ");
        css.push_str(style);
        css.push_str("; src: url(\"data:font/ttf;base64,");
        css.push_str(&b64);
        css.push_str("\") format(\"truetype\"); }\n");
    }
    css.push_str("    </style>\n");
    css
}

fn build_embedded_subset_font_css(arena: &ResourceArena, prescan: &SvgPrescan) -> String {
    let mut css = String::new();
    css.push_str("    <style>\n");
    for font in arena.fonts() {
        let mut chars: Vec<char> = if let Some(set) = prescan.chars_by_font_id.get(&font.id) {
            set.iter().copied().collect()
        } else if let Some(set) = prescan.chars_by_family.get(&font.family) {
            set.iter().copied().collect()
        } else {
            prescan.all_chars.iter().copied().collect()
        };
        if chars.is_empty() {
            chars.push(' ');
        }

        let embedded_bytes: std::borrow::Cow<'_, [u8]> =
            match crate::renderer::font_subset::subset_ttf(&font.data, 0, &chars) {
                Ok(subset) => std::borrow::Cow::Owned(subset.ttf_bytes),
                Err(_) => std::borrow::Cow::Borrowed(&font.data),
            };
        let b64 = base64::engine::general_purpose::STANDARD.encode(embedded_bytes.as_ref());
        let weight = if font.bold { "bold" } else { "normal" };
        let style = if font.italic { "italic" } else { "normal" };
        css.push_str("      @font-face { font-family: \"");
        css.push_str(&xml_esc(&font.family));
        css.push_str("\"; font-weight: ");
        css.push_str(weight);
        css.push_str("; font-style: ");
        css.push_str(style);
        css.push_str("; src: url(\"data:font/ttf;base64,");
        css.push_str(&b64);
        css.push_str("\") format(\"truetype\"); }\n");
    }
    css.push_str("    </style>\n");
    css
}

fn svg_spread_method(spread: SpreadMode) -> &'static str {
    match spread {
        SpreadMode::Pad => "pad",
        SpreadMode::Reflect => "reflect",
        SpreadMode::Repeat => "repeat",
    }
}

fn append_stops_key(key: &mut String, stops: &[GradientStop]) {
    let mut ordered = stops.to_vec();
    ordered.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    for s in ordered {
        key.push('|');
        write_f3(key, s.offset.clamp(0.0, 1.0));
        let _ = write!(
            key,
            "={:02X}{:02X}{:02X}{:02X}",
            s.color.r, s.color.g, s.color.b, s.color.a
        );
    }
}

fn write_svg_gradient_stops(defs: &mut String, stops: &[GradientStop]) {
    let mut ordered = stops.to_vec();
    ordered.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    for stop in ordered {
        let pct = stop.offset.clamp(0.0, 1.0) * 100.0;
        defs.push_str("      <stop offset=\"");
        write_f2(defs, pct);
        defs.push_str("%\" stop-color=\"");
        write_paint_hex_color(defs, stop.color);
        defs.push('"');
        if stop.color.a < 255 {
            defs.push_str(" stop-opacity=\"");
            write_f3(defs, f64::from(stop.color.alpha_f32()));
            defs.push('"');
        }
        defs.push_str("/>\n");
    }
}

fn push_indent(out: &mut String, spaces: usize) {
    for _ in 0..spaces {
        out.push(' ');
    }
}

fn semantic_role_name(role: SemanticRole) -> &'static str {
    match role {
        SemanticRole::Table => "table",
        SemanticRole::Cell => "cell",
        SemanticRole::Paragraph => "paragraph",
        SemanticRole::Shape => "shape",
        SemanticRole::Equation => "equation",
        SemanticRole::Chart => "chart",
        SemanticRole::Header => "header",
        SemanticRole::Footer => "footer",
        SemanticRole::Footnote => "footnote",
        SemanticRole::Watermark => "watermark",
        SemanticRole::TrackChange => "track-change",
        SemanticRole::FormControl => "form-control",
    }
}

fn write_group_metadata_attrs(out: &mut String, meta: &GroupMetadata) {
    if let Some(id) = &meta.id {
        out.push_str(" id=\"");
        out.push_str(&xml_esc(id));
        out.push('"');
    }
    if let Some(role) = meta.role {
        out.push_str(" data-role=\"");
        out.push_str(semantic_role_name(role));
        out.push('"');
    }
    if let Some(label) = &meta.label {
        out.push_str(" aria-label=\"");
        out.push_str(&xml_esc(label));
        out.push('"');
    }
}

fn emit_v2_nodes_sorted(
    out: &mut String,
    state: &mut SvgV2State<'_>,
    nodes: &[LayerNode],
    indent: usize,
) {
    let needs_sort = nodes.windows(2).any(|w| w[0].z_order() > w[1].z_order());
    if !needs_sort {
        for node in nodes {
            emit_v2_layer_node(out, state, node, indent);
        }
    } else {
        let mut indexed: Vec<(usize, &LayerNode)> = nodes.iter().enumerate().collect();
        indexed.sort_by_key(|(idx, node)| (node.z_order(), *idx));
        for (_, node) in indexed {
            emit_v2_layer_node(out, state, node, indent);
        }
    }
}

fn emit_v2_layer_node(
    out: &mut String,
    state: &mut SvgV2State<'_>,
    node: &LayerNode,
    indent: usize,
) {
    if state.profile == PaintProfile::Print && node.is_editor_only() {
        return;
    }
    match node {
        LayerNode::Group {
            transform,
            clip,
            opacity,
            blend_mode,
            isolation,
            metadata,
            children,
        } => {
            let has_tf = transform.is_some_and(|m| !m.is_identity() && m.is_finite());
            let clip_id = clip.as_ref().map(|c| state.ensure_clip(c));
            let has_op = (*opacity - 1.0).abs() > 1e-4;
            let has_bm = *blend_mode != BlendMode::Normal;
            let has_meta = metadata
                .as_ref()
                .is_some_and(|m| m.id.is_some() || m.role.is_some() || m.label.is_some());

            if !has_tf && clip_id.is_none() && !has_op && !has_bm && !*isolation && !has_meta {
                emit_v2_nodes_sorted(out, state, children, indent);
                return;
            }

            push_indent(out, indent);
            out.push_str("<g");
            if let Some(meta) = metadata {
                write_group_metadata_attrs(out, meta);
            }
            if let Some(tf) = transform
                && has_tf
            {
                out.push_str(" transform=\"");
                write_transform_svg_matrix(out, tf);
                out.push('"');
            }
            if let Some(cid) = clip_id {
                out.push_str(" clip-path=\"url(#");
                out.push_str(&cid);
                out.push_str(")\"");
            }
            if has_op {
                out.push_str(" opacity=\"");
                write_f3(out, f64::from(opacity.clamp(0.0, 1.0)));
                out.push('"');
            }
            if has_bm || *isolation {
                out.push_str(" style=\"");
                if has_bm {
                    out.push_str("mix-blend-mode:");
                    out.push_str(blend_mode.css_name());
                    out.push(';');
                }
                if *isolation {
                    out.push_str("isolation:isolate;");
                }
                out.push('"');
            }
            out.push_str(">\n");
            emit_v2_nodes_sorted(out, state, children, indent + 2);
            push_indent(out, indent);
            out.push_str("</g>\n");
        }
        LayerNode::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
            children,
        } => {
            push_indent(out, indent);
            out.push_str("<g");
            if let Some(meta) = metadata {
                write_group_metadata_attrs(out, meta);
            }
            if (*opacity - 1.0).abs() > 1e-4 {
                out.push_str(" opacity=\"");
                write_f3(out, f64::from(opacity.clamp(0.0, 1.0)));
                out.push('"');
            }
            out.push_str(" style=\"isolation:isolate;");
            if *blend_mode != BlendMode::Normal {
                out.push_str("mix-blend-mode:");
                out.push_str(blend_mode.css_name());
                out.push(';');
            }
            out.push_str("\">\n");
            emit_v2_nodes_sorted(out, state, children, indent + 2);
            push_indent(out, indent);
            out.push_str("</g>\n");
        }
        LayerNode::Transform { matrix, child } => {
            if matrix.is_identity() || !matrix.is_finite() {
                emit_v2_layer_node(out, state, child, indent);
            } else {
                push_indent(out, indent);
                out.push_str("<g transform=\"");
                write_transform_svg_matrix(out, matrix);
                out.push_str("\">\n");
                emit_v2_layer_node(out, state, child, indent + 2);
                push_indent(out, indent);
                out.push_str("</g>\n");
            }
        }
        LayerNode::Clip { shape, child } => {
            let cid = state.ensure_clip(shape);
            push_indent(out, indent);
            out.push_str("<g clip-path=\"url(#");
            out.push_str(&cid);
            out.push_str(")\">\n");
            emit_v2_layer_node(out, state, child, indent + 2);
            push_indent(out, indent);
            out.push_str("</g>\n");
        }
        LayerNode::Opacity {
            opacity,
            blend_mode,
            child,
        } => {
            push_indent(out, indent);
            out.push_str("<g");
            if (*opacity - 1.0).abs() > 1e-4 {
                out.push_str(" opacity=\"");
                write_f3(out, f64::from(opacity.clamp(0.0, 1.0)));
                out.push('"');
            }
            if *blend_mode != BlendMode::Normal {
                out.push_str(" style=\"mix-blend-mode:");
                out.push_str(blend_mode.css_name());
                out.push_str(";\"");
            }
            out.push_str(">\n");
            emit_v2_layer_node(out, state, child, indent + 2);
            push_indent(out, indent);
            out.push_str("</g>\n");
        }
        LayerNode::Leaf { commands } => {
            emit_v2_leaf_commands(out, state, commands, indent);
        }
    }
}

/// Track nested `<g>` wrappers opened by flat state commands inside a single `LayerNode::Leaf`.
#[derive(Clone, Copy)]
enum LeafGroupKind {
    Save,
    Clip,
    Opacity,
}

fn emit_v2_leaf_commands(
    out: &mut String,
    state: &mut SvgV2State<'_>,
    commands: &[PaintCommand],
    base_indent: usize,
) {
    let mut open_groups: Vec<LeafGroupKind> = Vec::new();
    let mut save_markers: Vec<usize> = Vec::new();

    for cmd in commands {
        let indent = base_indent + open_groups.len() * 2;
        match cmd {
            PaintCommand::Save => {
                save_markers.push(open_groups.len());
            }
            PaintCommand::Restore => {
                if let Some(target_len) = save_markers.pop() {
                    while open_groups.len() > target_len {
                        open_groups.pop();
                        push_indent(out, base_indent + open_groups.len() * 2);
                        out.push_str("</g>\n");
                    }
                }
            }
            PaintCommand::ConcatTransform(m) => {
                if !m.is_identity() && m.is_finite() {
                    push_indent(out, indent);
                    out.push_str("<g transform=\"");
                    write_transform_svg_matrix(out, m);
                    out.push_str("\">\n");
                    open_groups.push(LeafGroupKind::Save);
                }
            }
            PaintCommand::PushClip { shape } => {
                let cid = state.ensure_clip(shape);
                push_indent(out, indent);
                out.push_str("<g clip-path=\"url(#");
                out.push_str(&cid);
                out.push_str(")\">\n");
                open_groups.push(LeafGroupKind::Clip);
            }
            PaintCommand::PopClip => {
                if matches!(open_groups.last(), Some(LeafGroupKind::Clip)) {
                    open_groups.pop();
                    push_indent(out, base_indent + open_groups.len() * 2);
                    out.push_str("</g>\n");
                }
            }
            PaintCommand::PushOpacity {
                opacity,
                blend_mode,
                isolated,
            } => {
                push_indent(out, indent);
                out.push_str("<g");
                if (*opacity - 1.0).abs() > 1e-4 {
                    out.push_str(" opacity=\"");
                    write_f3(out, f64::from(opacity.clamp(0.0, 1.0)));
                    out.push('"');
                }
                if *blend_mode != BlendMode::Normal || *isolated {
                    out.push_str(" style=\"");
                    if *blend_mode != BlendMode::Normal {
                        out.push_str("mix-blend-mode:");
                        out.push_str(blend_mode.css_name());
                        out.push(';');
                    }
                    if *isolated {
                        out.push_str("isolation:isolate;");
                    }
                    out.push('"');
                }
                out.push_str(">\n");
                open_groups.push(LeafGroupKind::Opacity);
            }
            PaintCommand::PopOpacity => {
                if matches!(open_groups.last(), Some(LeafGroupKind::Opacity)) {
                    open_groups.pop();
                    push_indent(out, base_indent + open_groups.len() * 2);
                    out.push_str("</g>\n");
                }
            }
            _ => {
                emit_v2_draw_command(out, state, cmd, indent);
            }
        }
    }

    while open_groups.pop().is_some() {
        push_indent(out, base_indent + open_groups.len() * 2);
        out.push_str("</g>\n");
    }
}

fn write_svg_stroke_attrs(out: &mut String, stroke: &StrokeStyle, color: PaintColor) {
    out.push_str(" stroke=\"");
    write_paint_hex_color(out, color);
    out.push_str("\" stroke-width=\"");
    write_f2(out, stroke.width.max(0.0));
    out.push('"');
    if color.a < 255 {
        out.push_str(" stroke-opacity=\"");
        write_f3(out, f64::from(color.alpha_f32()));
        out.push('"');
    }
    if !stroke.dash_array.is_empty() {
        out.push_str(" stroke-dasharray=\"");
        for (i, &d) in stroke.dash_array.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_f2(out, d.max(0.0));
        }
        out.push('"');
        if stroke.dash_offset.abs() > 1e-6 {
            out.push_str(" stroke-dashoffset=\"");
            write_f2(out, stroke.dash_offset);
            out.push('"');
        }
    }
    match stroke.cap {
        LineCap::Butt => {}
        LineCap::Round => out.push_str(" stroke-linecap=\"round\""),
        LineCap::Square => out.push_str(" stroke-linecap=\"square\""),
    }
    match stroke.join {
        LineJoin::Miter => {
            if (stroke.miter_limit - 4.0).abs() > 1e-3 {
                out.push_str(" stroke-miterlimit=\"");
                write_f2(out, stroke.miter_limit.max(1.0));
                out.push('"');
            }
        }
        LineJoin::Round => out.push_str(" stroke-linejoin=\"round\""),
        LineJoin::Bevel => out.push_str(" stroke-linejoin=\"bevel\""),
    }
}

fn emit_v2_draw_command(
    out: &mut String,
    state: &mut SvgV2State<'_>,
    cmd: &PaintCommand,
    indent: usize,
) {
    match cmd {
        PaintCommand::FillRect { rect, brush } => {
            let (fill_attr, fill_op) = state.resolve_brush_fill(brush, *rect);
            push_indent(out, indent);
            out.push_str("<rect x=\"");
            write_f2(out, rect.x);
            out.push_str("\" y=\"");
            write_f2(out, rect.y);
            out.push_str("\" width=\"");
            write_f2(out, rect.width.max(0.0));
            out.push_str("\" height=\"");
            write_f2(out, rect.height.max(0.0));
            out.push_str("\" fill=\"");
            out.push_str(&fill_attr);
            out.push('"');
            if let Some(op) = fill_op {
                out.push_str(" fill-opacity=\"");
                write_f3(out, op);
                out.push('"');
            }
            out.push_str("/>\n");
        }
        PaintCommand::StrokeRect {
            rect,
            stroke,
            color,
        } => {
            push_indent(out, indent);
            out.push_str("<rect x=\"");
            write_f2(out, rect.x);
            out.push_str("\" y=\"");
            write_f2(out, rect.y);
            out.push_str("\" width=\"");
            write_f2(out, rect.width.max(0.0));
            out.push_str("\" height=\"");
            write_f2(out, rect.height.max(0.0));
            out.push_str("\" fill=\"none\"");
            write_svg_stroke_attrs(out, stroke, *color);
            out.push_str("/>\n");
        }
        PaintCommand::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            stroke,
            color,
            border_style,
        } => {
            if matches!(border_style, BorderLineStyle::None | BorderLineStyle::Solid) {
                if *border_style == BorderLineStyle::None && stroke.width <= 0.0 {
                    return;
                }
                push_indent(out, indent);
                out.push_str("<line x1=\"");
                write_f2(out, *x1);
                out.push_str("\" y1=\"");
                write_f2(out, *y1);
                out.push_str("\" x2=\"");
                write_f2(out, *x2);
                out.push_str("\" y2=\"");
                write_f2(out, *y2);
                out.push('"');
                write_svg_stroke_attrs(out, stroke, *color);
                out.push_str("/>\n");
            } else {
                let plan =
                    border_style.resolve_stroke_plan(*x1, *y1, *x2, *y2, stroke.width, *color);
                for pass in &plan.strokes {
                    match &pass.geometry {
                        StrokeGeometry::Line { x1, y1, x2, y2 } => {
                            push_indent(out, indent);
                            out.push_str("<line x1=\"");
                            write_f2(out, *x1);
                            out.push_str("\" y1=\"");
                            write_f2(out, *y1);
                            out.push_str("\" x2=\"");
                            write_f2(out, *x2);
                            out.push_str("\" y2=\"");
                            write_f2(out, *y2);
                            out.push('"');
                            write_svg_stroke_attrs(out, &pass.style, pass.color);
                            out.push_str("/>\n");
                        }
                        StrokeGeometry::Path(path) => {
                            if !path.is_empty() {
                                push_indent(out, indent);
                                out.push_str("<path d=\"");
                                write_vector_path_svg_d(out, path);
                                out.push_str("\" fill=\"none\"");
                                write_svg_stroke_attrs(out, &pass.style, pass.color);
                                out.push_str("/>\n");
                            }
                        }
                    }
                }
            }
        }
        PaintCommand::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            fill,
            stroke,
        } => {
            let bbox = RectPx {
                x: cx - rx,
                y: cy - ry,
                width: rx * 2.0,
                height: ry * 2.0,
            };
            let (fill_attr, fill_op) = match fill {
                Some(brush) => state.resolve_brush_fill(brush, bbox),
                None => ("none".to_string(), None),
            };
            push_indent(out, indent);
            out.push_str("<ellipse cx=\"");
            write_f2(out, *cx);
            out.push_str("\" cy=\"");
            write_f2(out, *cy);
            out.push_str("\" rx=\"");
            write_f2(out, rx.max(0.0));
            out.push_str("\" ry=\"");
            write_f2(out, ry.max(0.0));
            out.push_str("\" fill=\"");
            out.push_str(&fill_attr);
            out.push('"');
            if let Some(op) = fill_op {
                out.push_str(" fill-opacity=\"");
                write_f3(out, op);
                out.push('"');
            }
            if let Some((st, col)) = stroke {
                write_svg_stroke_attrs(out, st, *col);
            }
            out.push_str("/>\n");
        }
        PaintCommand::FillPath {
            path,
            fill_rule,
            brush,
        } => {
            if path.is_empty() {
                return;
            }
            let bbox = path.bounding_box().unwrap_or(RectPx {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            });
            let (fill_attr, fill_op) = state.resolve_brush_fill(brush, bbox);
            let dedup_id = state.ensure_dedup_path(path);
            push_indent(out, indent);
            if let Some(pid) = dedup_id {
                out.push_str("<use href=\"#");
                out.push_str(&pid);
                out.push_str("\" fill=\"");
            } else {
                out.push_str("<path d=\"");
                write_vector_path_svg_d(out, path);
                out.push_str("\" fill=\"");
            }
            out.push_str(&fill_attr);
            out.push('"');
            if *fill_rule == FillRule::EvenOdd {
                out.push_str(" fill-rule=\"evenodd\"");
            }
            if let Some(op) = fill_op {
                out.push_str(" fill-opacity=\"");
                write_f3(out, op);
                out.push('"');
            }
            out.push_str("/>\n");
        }
        PaintCommand::StrokePath {
            path,
            stroke,
            color,
        } => {
            if path.is_empty() {
                return;
            }
            let dedup_id = state.ensure_dedup_path(path);
            push_indent(out, indent);
            if let Some(pid) = dedup_id {
                out.push_str("<use href=\"#");
                out.push_str(&pid);
                out.push_str("\" fill=\"none\"");
            } else {
                out.push_str("<path d=\"");
                write_vector_path_svg_d(out, path);
                out.push_str("\" fill=\"none\"");
            }
            write_svg_stroke_attrs(out, stroke, *color);
            out.push_str("/>\n");
        }
        PaintCommand::DrawImage {
            rect,
            resource_id,
            source_crop,
            opacity,
            effect,
        } => {
            let Some(sym_id) = state.ensure_image_symbol(*resource_id) else {
                return;
            };
            let filter_id = state.ensure_image_effect_filter(*effect);
            let combined_opacity =
                (f64::from(*opacity) * f64::from(effect.alpha) / 255.0).clamp(0.0, 1.0);

            if let Some(crop) = source_crop
                && crop.width > 1e-6
                && crop.height > 1e-6
            {
                let cid = state.ensure_clip(&ClipShape::Rect(*rect));
                let scale_x = rect.width / crop.width;
                let scale_y = rect.height / crop.height;
                let img_w = state
                    .arena
                    .get_image(*resource_id)
                    .and_then(|i| i.width_px)
                    .map(f64::from)
                    .unwrap_or(crop.x + crop.width);
                let img_h = state
                    .arena
                    .get_image(*resource_id)
                    .and_then(|i| i.height_px)
                    .map(f64::from)
                    .unwrap_or(crop.y + crop.height);
                push_indent(out, indent);
                out.push_str("<g clip-path=\"url(#");
                out.push_str(&cid);
                out.push_str(")\">\n");
                push_indent(out, indent + 2);
                out.push_str("<use href=\"#");
                out.push_str(&sym_id);
                out.push_str("\" x=\"");
                write_f2(out, rect.x - crop.x * scale_x);
                out.push_str("\" y=\"");
                write_f2(out, rect.y - crop.y * scale_y);
                out.push_str("\" width=\"");
                write_f2(out, img_w * scale_x);
                out.push_str("\" height=\"");
                write_f2(out, img_h * scale_y);
                out.push('"');
                if (combined_opacity - 1.0).abs() > 1e-4 {
                    out.push_str(" opacity=\"");
                    write_f3(out, combined_opacity);
                    out.push('"');
                }
                if let Some(fid) = &filter_id {
                    out.push_str(" filter=\"url(#");
                    out.push_str(fid);
                    out.push_str(")\"");
                }
                out.push_str("/>\n");
                push_indent(out, indent);
                out.push_str("</g>\n");
            } else {
                push_indent(out, indent);
                out.push_str("<use href=\"#");
                out.push_str(&sym_id);
                out.push_str("\" x=\"");
                write_f2(out, rect.x);
                out.push_str("\" y=\"");
                write_f2(out, rect.y);
                out.push_str("\" width=\"");
                write_f2(out, rect.width.max(0.0));
                out.push_str("\" height=\"");
                write_f2(out, rect.height.max(0.0));
                out.push('"');
                if (combined_opacity - 1.0).abs() > 1e-4 {
                    out.push_str(" opacity=\"");
                    write_f3(out, combined_opacity);
                    out.push('"');
                }
                if let Some(fid) = &filter_id {
                    out.push_str(" filter=\"url(#");
                    out.push_str(fid);
                    out.push_str(")\"");
                }
                out.push_str("/>\n");
            }
        }
        PaintCommand::DrawInlineImage {
            rect,
            mime,
            data_base64,
            opacity,
        } => {
            let sym_id = state.ensure_inline_image_symbol(mime, data_base64);
            push_indent(out, indent);
            out.push_str("<use href=\"#");
            out.push_str(&sym_id);
            out.push_str("\" x=\"");
            write_f2(out, rect.x);
            out.push_str("\" y=\"");
            write_f2(out, rect.y);
            out.push_str("\" width=\"");
            write_f2(out, rect.width.max(0.0));
            out.push_str("\" height=\"");
            write_f2(out, rect.height.max(0.0));
            out.push('"');
            if (*opacity - 1.0).abs() > 1e-4 {
                out.push_str(" opacity=\"");
                write_f3(out, f64::from(opacity.clamp(0.0, 1.0)));
                out.push('"');
            }
            out.push_str("/>\n");
        }
        PaintCommand::DrawText {
            x,
            y,
            text,
            font_family,
            font_size_px,
            bold,
            italic,
            color,
            width_px,
            ratio_percent,
            spacing_percent,
            decorations,
            source_id,
            editor_only,
            ..
        } => {
            if *editor_only && state.profile == PaintProfile::Print {
                return;
            }
            emit_v2_draw_text(
                out,
                state.options.text_as_paths,
                *x,
                *y,
                text,
                font_family,
                *font_size_px,
                *bold,
                *italic,
                *color,
                *width_px,
                *ratio_percent,
                *spacing_percent,
                decorations,
                *source_id,
                indent,
            );
        }
        PaintCommand::DrawGlyphOutline {
            x,
            y,
            path,
            fill,
            stroke,
        } => {
            if path.is_empty() {
                return;
            }
            let dedup_id = state.ensure_dedup_path(path);
            push_indent(out, indent);
            if let Some(ref pid) = dedup_id {
                out.push_str("<use href=\"#");
                out.push_str(pid);
                out.push('"');
            } else {
                out.push_str("<path");
            }
            if x.abs() > 1e-6 || y.abs() > 1e-6 {
                out.push_str(" transform=\"translate(");
                write_f2(out, *x);
                out.push(' ');
                write_f2(out, *y);
                out.push_str(")\"");
            }
            if dedup_id.is_none() {
                out.push_str(" d=\"");
                write_vector_path_svg_d(out, path);
                out.push('"');
            }
            out.push_str(" fill=\"");
            if let Some(fc) = fill {
                write_paint_hex_color(out, *fc);
                out.push('"');
                if fc.a < 255 {
                    out.push_str(" fill-opacity=\"");
                    write_f3(out, f64::from(fc.alpha_f32()));
                    out.push('"');
                }
            } else {
                out.push_str("none\"");
            }
            if let Some((st, sc)) = stroke {
                write_svg_stroke_attrs(out, st, *sc);
            }
            out.push_str("/>\n");
        }
        PaintCommand::TabLeader {
            x1,
            x2,
            baseline_y,
            style,
            color,
            font_size_px,
        } => {
            if *style == BorderLineStyle::None || (x2 - x1).abs() <= 0.1 {
                return;
            }
            let leader_y = baseline_y - font_size_px * 0.12;
            let lw = (font_size_px * 0.06).clamp(0.5, 1.8);
            emit_v2_draw_command(
                out,
                state,
                &PaintCommand::StrokeLine {
                    x1: *x1,
                    y1: leader_y,
                    x2: *x2,
                    y2: leader_y,
                    stroke: StrokeStyle::solid(lw),
                    color: *color,
                    border_style: *style,
                },
                indent,
            );
        }
        PaintCommand::TextControlMark { rect, kind, color } => {
            if state.profile == PaintProfile::Print {
                return;
            }
            let glyph = match kind {
                ControlMarkKind::ParaEnd => "¶",
                ControlMarkKind::LineBreak => "↵",
                ControlMarkKind::Space => "·",
                ControlMarkKind::Tab => "→",
                ControlMarkKind::Field => "▾",
            };
            push_indent(out, indent);
            out.push_str("<text class=\"hwp-ctrl-mark\" x=\"");
            write_f2(out, rect.x);
            out.push_str("\" y=\"");
            write_f2(out, rect.y + rect.height * 0.8);
            out.push_str("\" font-family=\"sans-serif\" font-size=\"");
            write_f2(out, rect.height.clamp(6.0, 14.0));
            out.push_str("\" fill=\"");
            write_paint_hex_color(out, *color);
            out.push('"');
            if color.a < 255 {
                out.push_str(" fill-opacity=\"");
                write_f3(out, f64::from(color.alpha_f32()));
                out.push('"');
            }
            out.push('>');
            out.push_str(glyph);
            out.push_str("</text>\n");
        }
        PaintCommand::Annotation(link) => {
            state.collected_links.push(link.clone());
        }
        PaintCommand::DebugBox {
            rect,
            label,
            is_table,
        } => {
            if state.profile == PaintProfile::Print || !state.options.include_debug {
                return;
            }
            let stroke = if *is_table { "#D93025" } else { "#1A73E8" };
            push_indent(out, indent);
            out.push_str("<rect x=\"");
            write_f2(out, rect.x);
            out.push_str("\" y=\"");
            write_f2(out, rect.y);
            out.push_str("\" width=\"");
            write_f2(out, rect.width.max(0.0));
            out.push_str("\" height=\"");
            write_f2(out, rect.height.max(0.0));
            out.push_str("\" fill=\"none\" stroke=\"");
            out.push_str(stroke);
            out.push_str("\" stroke-width=\"0.8\" stroke-dasharray=\"3,2\"/>\n");
            push_indent(out, indent);
            out.push_str("<text x=\"");
            write_f2(out, rect.x + 2.0);
            out.push_str("\" y=\"");
            write_f2(out, (rect.y - 2.0).max(8.0));
            out.push_str("\" font-family=\"monospace\" font-size=\"8\" fill=\"");
            out.push_str(stroke);
            out.push_str("\">");
            out.push_str(&xml_esc(label));
            out.push_str("</text>\n");
        }
        PaintCommand::Save
        | PaintCommand::Restore
        | PaintCommand::ConcatTransform(_)
        | PaintCommand::PushClip { .. }
        | PaintCommand::PopClip
        | PaintCommand::PushOpacity { .. }
        | PaintCommand::PopOpacity => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_v2_draw_text(
    out: &mut String,
    text_as_paths: bool,
    x: f64,
    y: f64,
    text: &str,
    font_family: &str,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    color: PaintColor,
    width_px: f64,
    ratio_percent: u16,
    spacing_percent: i16,
    decorations: &TextDecorations,
    source_id: Option<crate::paint::TextSourceId>,
    indent: usize,
) {
    let has_rot = decorations
        .rotated
        .is_some_and(|r| r.angle_deg.abs() > 1e-6 && r.angle_deg.is_finite());
    let inner_indent = if has_rot {
        if let Some(rot) = decorations.rotated {
            push_indent(out, indent);
            out.push_str("<g transform=\"rotate(");
            write_f2(out, rot.angle_deg);
            out.push(' ');
            write_f2(out, rot.pivot_x);
            out.push(' ');
            write_f2(out, rot.pivot_y);
            out.push_str(")\">\n");
        }
        indent + 2
    } else {
        indent
    };

    // 1. Character background shade rectangle.
    if let Some(shade) = decorations.shade_color {
        let ascent = font_size_px * 0.85;
        let descent = font_size_px * 0.22;
        push_indent(out, inner_indent);
        out.push_str("<rect x=\"");
        write_f2(out, x);
        out.push_str("\" y=\"");
        write_f2(out, y - ascent);
        out.push_str("\" width=\"");
        write_f2(out, width_px.max(0.0));
        out.push_str("\" height=\"");
        write_f2(out, ascent + descent);
        out.push_str("\" fill=\"");
        write_paint_hex_color(out, shade);
        out.push('"');
        if shade.a < 255 {
            out.push_str(" fill-opacity=\"");
            write_f3(out, f64::from(shade.alpha_f32()));
            out.push('"');
        }
        out.push_str("/>\n");
    }

    // 2. Shadow pass (`Drop` or `Continuous` extruded shadow).
    if let Some(shadow) = decorations.shadow {
        match shadow.kind {
            TextShadowKind::None => {}
            TextShadowKind::Drop => {
                emit_v2_text_glyphs(
                    out,
                    text_as_paths,
                    x + shadow.offset_x_px,
                    y + shadow.offset_y_px,
                    text,
                    font_family,
                    font_size_px,
                    bold,
                    italic,
                    Some(shadow.color),
                    None,
                    ratio_percent,
                    spacing_percent,
                    None,
                    inner_indent,
                );
            }
            TextShadowKind::Continuous => {
                let steps =
                    ((shadow.offset_x_px.hypot(shadow.offset_y_px)).ceil() as usize).clamp(2, 8);
                for s in (1..=steps).rev() {
                    let t = (s as f64) / (steps as f64);
                    emit_v2_text_glyphs(
                        out,
                        text_as_paths,
                        x + shadow.offset_x_px * t,
                        y + shadow.offset_y_px * t,
                        text,
                        font_family,
                        font_size_px,
                        bold,
                        italic,
                        Some(shadow.color),
                        None,
                        ratio_percent,
                        spacing_percent,
                        None,
                        inner_indent,
                    );
                }
            }
        }
    }

    // 3. Emboss / Engrave dual highlight-shadow bevel passes.
    match decorations.emboss {
        EmbossMode::None => {}
        EmbossMode::Emboss => {
            let off = (font_size_px * 0.045).clamp(0.4, 1.2);
            emit_v2_text_glyphs(
                out,
                text_as_paths,
                x - off,
                y - off,
                text,
                font_family,
                font_size_px,
                bold,
                italic,
                Some(color.lighten(0.75)),
                None,
                ratio_percent,
                spacing_percent,
                None,
                inner_indent,
            );
            emit_v2_text_glyphs(
                out,
                text_as_paths,
                x + off,
                y + off,
                text,
                font_family,
                font_size_px,
                bold,
                italic,
                Some(color.darken(0.55)),
                None,
                ratio_percent,
                spacing_percent,
                None,
                inner_indent,
            );
        }
        EmbossMode::Engrave => {
            let off = (font_size_px * 0.045).clamp(0.4, 1.2);
            emit_v2_text_glyphs(
                out,
                text_as_paths,
                x - off,
                y - off,
                text,
                font_family,
                font_size_px,
                bold,
                italic,
                Some(color.darken(0.55)),
                None,
                ratio_percent,
                spacing_percent,
                None,
                inner_indent,
            );
            emit_v2_text_glyphs(
                out,
                text_as_paths,
                x + off,
                y + off,
                text,
                font_family,
                font_size_px,
                bold,
                italic,
                Some(color.lighten(0.75)),
                None,
                ratio_percent,
                spacing_percent,
                None,
                inner_indent,
            );
        }
    }

    // 4. Primary text or Outline text pass.
    let outline_spec = text_outline_to_stroke(
        decorations.outline,
        decorations.outline_color.unwrap_or(color),
        font_size_px,
    );
    let primary_fill = if decorations.outline != TextOutlineStyle::None {
        None
    } else {
        Some(color)
    };
    emit_v2_text_glyphs(
        out,
        text_as_paths,
        x,
        y,
        text,
        font_family,
        font_size_px,
        bold,
        italic,
        primary_fill,
        outline_spec.as_ref(),
        ratio_percent,
        spacing_percent,
        source_id,
        inner_indent,
    );

    // 5. Underline, Overline, Strikeout vector lines (preserving Wave/DoubleWave/Double/Dash styles).
    let deco_lw = (font_size_px * 0.065).clamp(0.6, 2.2);
    if let Some(ul) = decorations.underline
        && ul.style != UnderlineStyle::None
    {
        let u_y = match ul.position {
            UnderlinePosition::Bottom => y + (font_size_px * 0.14).max(1.8),
            UnderlinePosition::Top => y - font_size_px * 0.88,
            UnderlinePosition::Center => y - font_size_px * 0.34,
        };
        let u_col = ul.color.unwrap_or(color);
        let (bs, w_mul) = underline_style_to_border(ul.style);
        emit_v2_border_line_raw(
            out,
            x,
            u_y,
            x + width_px,
            u_y,
            deco_lw * w_mul,
            u_col,
            bs,
            inner_indent,
        );
    }
    if let Some(ol) = decorations.overline
        && ol.style != UnderlineStyle::None
    {
        let o_y = y - font_size_px * 0.90;
        let o_col = ol.color.unwrap_or(color);
        let (bs, w_mul) = underline_style_to_border(ol.style);
        emit_v2_border_line_raw(
            out,
            x,
            o_y,
            x + width_px,
            o_y,
            deco_lw * w_mul,
            o_col,
            bs,
            inner_indent,
        );
    }
    if let Some(st) = decorations.strikeout
        && st.style != StrikeoutStyle::None
    {
        let s_y = y - font_size_px * 0.34;
        let s_col = st.color.unwrap_or(color);
        let bs = match st.style {
            StrikeoutStyle::None => BorderLineStyle::None,
            StrikeoutStyle::Single => BorderLineStyle::Solid,
            StrikeoutStyle::Double => BorderLineStyle::DoubleSlim,
            StrikeoutStyle::Dashed => BorderLineStyle::Dash,
            StrikeoutStyle::Dotted => BorderLineStyle::Dot,
        };
        emit_v2_border_line_raw(
            out,
            x,
            s_y,
            x + width_px,
            s_y,
            deco_lw,
            s_col,
            bs,
            inner_indent,
        );
    }

    // 6. Emphasis marks (`SymMark`).
    for mark in &decorations.sym_marks {
        emit_v2_sym_mark(out, *mark, color, inner_indent);
    }

    // 7. Ruby / Dutmal annotation text.
    if let Some(ruby) = &decorations.ruby {
        emit_v2_ruby_run(out, text_as_paths, ruby, font_family, color, inner_indent);
    }

    if has_rot {
        push_indent(out, indent);
        out.push_str("</g>\n");
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_v2_text_glyphs(
    out: &mut String,
    text_as_paths: bool,
    x: f64,
    y: f64,
    text: &str,
    font_family: &str,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    fill: Option<PaintColor>,
    stroke: Option<&(StrokeStyle, PaintColor)>,
    ratio_percent: u16,
    spacing_percent: i16,
    source_id: Option<crate::paint::TextSourceId>,
    indent: usize,
) {
    if text_as_paths {
        let (cmds, _) = font_metrics::outline_text_run_with_font(
            text,
            x,
            y,
            font_family,
            font_size_px,
            bold,
            italic,
            ratio_percent,
            spacing_percent,
        );
        if !cmds.is_empty() {
            push_indent(out, indent);
            out.push_str("<path d=\"");
            font_metrics::write_path_cmds_svg_d(out, &cmds);
            out.push_str("\" fill=\"");
            if let Some(fc) = fill {
                write_paint_hex_color(out, fc);
                out.push('"');
                if fc.a < 255 {
                    out.push_str(" fill-opacity=\"");
                    write_f3(out, f64::from(fc.alpha_f32()));
                    out.push('"');
                }
            } else {
                out.push_str("none\"");
            }
            if let Some((st, sc)) = stroke {
                write_svg_stroke_attrs(out, st, *sc);
            }
            out.push_str("/>\n");
        }
        return;
    }

    push_indent(out, indent);
    out.push_str("<text x=\"");
    write_f2(out, x);
    out.push_str("\" y=\"");
    write_f2(out, y);
    out.push_str("\" font-family=\"");
    out.push_str(&xml_esc(font_family));
    out.push_str("\" font-size=\"");
    write_f2(out, font_size_px);
    out.push_str("\" fill=\"");
    if let Some(fc) = fill {
        write_paint_hex_color(out, fc);
        out.push('"');
        if fc.a < 255 {
            out.push_str(" fill-opacity=\"");
            write_f3(out, f64::from(fc.alpha_f32()));
            out.push('"');
        }
    } else {
        out.push_str("none\"");
    }
    if let Some((st, sc)) = stroke {
        write_svg_stroke_attrs(out, st, *sc);
    }
    if bold {
        out.push_str(" font-weight=\"bold\"");
    }
    if italic {
        out.push_str(" font-style=\"italic\"");
    }
    if spacing_percent != 0 {
        let ls_px = font_size_px * (f64::from(spacing_percent) / 100.0);
        out.push_str(" letter-spacing=\"");
        write_f2(out, ls_px);
        out.push_str("px\"");
    }
    if ratio_percent != 100 {
        let ratio = f64::from(ratio_percent.max(10)) / 100.0;
        out.push_str(" transform=\"translate(");
        write_f2(out, x);
        out.push(',');
        write_f2(out, y);
        out.push_str(") scale(");
        write_f3(out, ratio);
        out.push_str(",1) translate(");
        write_f2(out, -x);
        out.push(',');
        write_f2(out, -y);
        out.push_str(")\"");
    }
    if let Some(sid) = source_id {
        let _ = write!(out, " data-source-id=\"{}\"", sid.0);
    }
    out.push_str(" xml:space=\"preserve\">");
    out.push_str(&xml_esc(text));
    out.push_str("</text>\n");
}

fn text_outline_to_stroke(
    style: TextOutlineStyle,
    color: PaintColor,
    font_size_px: f64,
) -> Option<(StrokeStyle, PaintColor)> {
    let q = (font_size_px * 0.045).clamp(0.4, 1.5);
    let st = match style {
        TextOutlineStyle::None => return None,
        TextOutlineStyle::Solid => StrokeStyle {
            width: q,
            cap: LineCap::Round,
            join: LineJoin::Round,
            ..StrokeStyle::solid(q)
        },
        TextOutlineStyle::ThickSolid => StrokeStyle {
            width: q * 1.9,
            cap: LineCap::Round,
            join: LineJoin::Round,
            ..StrokeStyle::solid(q * 1.9)
        },
        TextOutlineStyle::Dotted => StrokeStyle {
            width: q,
            dash_array: vec![q, q * 1.5],
            cap: LineCap::Round,
            join: LineJoin::Round,
            ..StrokeStyle::solid(q)
        },
        TextOutlineStyle::Dashed => StrokeStyle {
            width: q,
            dash_array: vec![q * 3.0, q * 2.0],
            cap: LineCap::Round,
            join: LineJoin::Round,
            ..StrokeStyle::solid(q)
        },
        TextOutlineStyle::DashDot => StrokeStyle {
            width: q,
            dash_array: vec![q * 3.5, q * 1.5, q, q * 1.5],
            cap: LineCap::Round,
            join: LineJoin::Round,
            ..StrokeStyle::solid(q)
        },
        TextOutlineStyle::DashDotDot => StrokeStyle {
            width: q,
            dash_array: vec![q * 3.5, q * 1.2, q, q * 1.2, q, q * 1.2],
            cap: LineCap::Round,
            join: LineJoin::Round,
            ..StrokeStyle::solid(q)
        },
    };
    Some((st, color))
}

fn underline_style_to_border(style: UnderlineStyle) -> (BorderLineStyle, f64) {
    match style {
        UnderlineStyle::None => (BorderLineStyle::None, 1.0),
        UnderlineStyle::Single => (BorderLineStyle::Solid, 1.0),
        UnderlineStyle::Double => (BorderLineStyle::DoubleSlim, 2.2),
        UnderlineStyle::Dotted => (BorderLineStyle::Dot, 1.0),
        UnderlineStyle::Dashed => (BorderLineStyle::Dash, 1.0),
        UnderlineStyle::DashDot => (BorderLineStyle::DashDot, 1.0),
        UnderlineStyle::DashDotDot => (BorderLineStyle::DashDotDot, 1.0),
        UnderlineStyle::Wave => (BorderLineStyle::Wave, 1.0),
        UnderlineStyle::DoubleWave => (BorderLineStyle::DoubleWave, 1.0),
        UnderlineStyle::Thick => (BorderLineStyle::Solid, 2.0),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_v2_border_line_raw(
    out: &mut String,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    width: f64,
    color: PaintColor,
    style: BorderLineStyle,
    indent: usize,
) {
    let plan = style.resolve_stroke_plan(x1, y1, x2, y2, width, color);
    for pass in &plan.strokes {
        match &pass.geometry {
            StrokeGeometry::Line { x1, y1, x2, y2 } => {
                push_indent(out, indent);
                out.push_str("<line x1=\"");
                write_f2(out, *x1);
                out.push_str("\" y1=\"");
                write_f2(out, *y1);
                out.push_str("\" x2=\"");
                write_f2(out, *x2);
                out.push_str("\" y2=\"");
                write_f2(out, *y2);
                out.push('"');
                write_svg_stroke_attrs(out, &pass.style, pass.color);
                out.push_str("/>\n");
            }
            StrokeGeometry::Path(path) => {
                if !path.is_empty() {
                    push_indent(out, indent);
                    out.push_str("<path d=\"");
                    write_vector_path_svg_d(out, path);
                    out.push_str("\" fill=\"none\"");
                    write_svg_stroke_attrs(out, &pass.style, pass.color);
                    out.push_str("/>\n");
                }
            }
        }
    }
}

fn emit_v2_sym_mark(
    out: &mut String,
    mark: SymMarkPosition,
    fallback_color: PaintColor,
    indent: usize,
) {
    if mark.kind == SymMarkKind::None {
        return;
    }
    let col = mark.color.unwrap_or(fallback_color);
    let r = (mark.size_px * 0.45).clamp(0.8, 6.0);
    match mark.kind {
        SymMarkKind::None => {}
        SymMarkKind::DotAbove | SymMarkKind::DotMiddle => {
            push_indent(out, indent);
            out.push_str("<circle cx=\"");
            write_f2(out, mark.x);
            out.push_str("\" cy=\"");
            write_f2(out, mark.y);
            out.push_str("\" r=\"");
            write_f2(out, r);
            out.push_str("\" fill=\"");
            write_paint_hex_color(out, col);
            out.push_str("\"/>\n");
        }
        SymMarkKind::RingAbove => {
            push_indent(out, indent);
            out.push_str("<circle cx=\"");
            write_f2(out, mark.x);
            out.push_str("\" cy=\"");
            write_f2(out, mark.y);
            out.push_str("\" r=\"");
            write_f2(out, r);
            out.push_str("\" fill=\"none\" stroke=\"");
            write_paint_hex_color(out, col);
            out.push_str("\" stroke-width=\"");
            write_f2(out, (r * 0.45).max(0.5));
            out.push_str("\"/>\n");
        }
        SymMarkKind::Caron => {
            let mut p = VectorPath::new();
            p.move_to(mark.x - r * 1.1, mark.y - r * 0.6)
                .line_to(mark.x, mark.y + r * 0.7)
                .line_to(mark.x + r * 1.1, mark.y - r * 0.6);
            push_indent(out, indent);
            out.push_str("<path d=\"");
            write_vector_path_svg_d(out, &p);
            out.push_str("\" fill=\"none\" stroke=\"");
            write_paint_hex_color(out, col);
            out.push_str("\" stroke-width=\"");
            write_f2(out, (r * 0.45).max(0.5));
            out.push_str("\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>\n");
        }
        SymMarkKind::Tilde => {
            let mut p = VectorPath::new();
            p.move_to(mark.x - r * 1.3, mark.y + r * 0.2).cubic_to(
                mark.x - r * 0.5,
                mark.y - r * 1.1,
                mark.x + r * 0.5,
                mark.y + r * 1.1,
                mark.x + r * 1.3,
                mark.y - r * 0.2,
            );
            push_indent(out, indent);
            out.push_str("<path d=\"");
            write_vector_path_svg_d(out, &p);
            out.push_str("\" fill=\"none\" stroke=\"");
            write_paint_hex_color(out, col);
            out.push_str("\" stroke-width=\"");
            write_f2(out, (r * 0.45).max(0.5));
            out.push_str("\" stroke-linecap=\"round\"/>\n");
        }
        SymMarkKind::Colon => {
            for dy in [-r * 0.85, r * 0.85] {
                push_indent(out, indent);
                out.push_str("<circle cx=\"");
                write_f2(out, mark.x);
                out.push_str("\" cy=\"");
                write_f2(out, mark.y + dy);
                out.push_str("\" r=\"");
                write_f2(out, (r * 0.65).max(0.6));
                out.push_str("\" fill=\"");
                write_paint_hex_color(out, col);
                out.push_str("\"/>\n");
            }
        }
        SymMarkKind::Comma => {
            let mut p = VectorPath::new();
            p.move_to(mark.x + r * 0.2, mark.y - r * 0.4).quad_to(
                mark.x + r * 0.4,
                mark.y + r * 0.4,
                mark.x - r * 0.4,
                mark.y + r * 0.9,
            );
            push_indent(out, indent);
            out.push_str("<path d=\"");
            write_vector_path_svg_d(out, &p);
            out.push_str("\" fill=\"none\" stroke=\"");
            write_paint_hex_color(out, col);
            out.push_str("\" stroke-width=\"");
            write_f2(out, (r * 0.55).max(0.6));
            out.push_str("\" stroke-linecap=\"round\"/>\n");
        }
        SymMarkKind::SesameFilled | SymMarkKind::SesameOpen => {
            let filled = mark.kind == SymMarkKind::SesameFilled;
            push_indent(out, indent);
            out.push_str("<ellipse cx=\"");
            write_f2(out, mark.x);
            out.push_str("\" cy=\"");
            write_f2(out, mark.y);
            out.push_str("\" rx=\"");
            write_f2(out, r * 0.55);
            out.push_str("\" ry=\"");
            write_f2(out, r * 1.15);
            out.push_str("\" transform=\"rotate(28 ");
            write_f2(out, mark.x);
            out.push(' ');
            write_f2(out, mark.y);
            out.push_str(")\" fill=\"");
            if filled {
                write_paint_hex_color(out, col);
                out.push_str("\"/>\n");
            } else {
                out.push_str("none\" stroke=\"");
                write_paint_hex_color(out, col);
                out.push_str("\" stroke-width=\"");
                write_f2(out, (r * 0.4).max(0.5));
                out.push_str("\"/>\n");
            }
        }
    }
}

fn emit_v2_ruby_run(
    out: &mut String,
    text_as_paths: bool,
    ruby: &RubyRun,
    font_family: &str,
    color: PaintColor,
    indent: usize,
) {
    if ruby.sub_text.is_empty() {
        return;
    }
    emit_v2_text_glyphs(
        out,
        text_as_paths,
        ruby.sub_x,
        ruby.sub_y,
        &ruby.sub_text,
        font_family,
        ruby.sub_font_size_px.max(4.0),
        false,
        false,
        Some(color),
        None,
        100,
        0,
        None,
        indent,
    );
}

fn emit_v2_link_annotation(out: &mut String, link: &LinkAnnotation, indent: usize) {
    if !link.is_safe_target() {
        return;
    }
    push_indent(out, indent);
    match &link.target {
        LinkTarget::Uri(url) => {
            out.push_str("<a href=\"");
            out.push_str(&xml_esc(url));
            out.push_str("\" target=\"_blank\" rel=\"noopener\">");
        }
        LinkTarget::InternalDest { page, .. } => {
            let _ = write!(out, "<a href=\"#page-{}\">", page + 1);
        }
    }
    if let Some(title) = &link.title {
        out.push_str("<title>");
        out.push_str(&xml_esc(title));
        out.push_str("</title>");
    }
    out.push_str("<rect x=\"");
    write_f2(out, link.rect.x);
    out.push_str("\" y=\"");
    write_f2(out, link.rect.y);
    out.push_str("\" width=\"");
    write_f2(out, link.rect.width.max(0.0));
    out.push_str("\" height=\"");
    write_f2(out, link.rect.height.max(0.0));
    out.push_str("\" fill=\"transparent\" pointer-events=\"all\"/></a>\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        CharShape, Document, FieldControl, FieldKind, InlineControl, Paragraph, Run,
    };
    use crate::paint::{PAINT_IR_SCHEMA_VERSION, PaintLayer, build_page_layer_tree};
    use crate::renderer::pagination;
    use crate::units::ColorRef;

    #[test]
    fn svg_print_profile_suppresses_clickhere_guide_and_renders_ratio_spacing() {
        let mut doc = Document::new_blank();
        doc.sections[0].paragraphs.clear();

        let cs_id = doc.doc_info.push_char_shape(CharShape {
            ratio_percent: 80,
            spacing_percent: 15,
            ..CharShape::default()
        });
        let para = Paragraph {
            runs: vec![
                Run::text(cs_id, "Condensed"),
                Run::text(0, " "),
                Run::control(
                    0,
                    InlineControl::Field(FieldControl {
                        kind: FieldKind::ClickHere,
                        name: "guide".to_string(),
                        command: "GuideHint;".to_string(),
                        instruction: "GuideHint".to_string(),
                        text: "GuideHint".to_string(),
                    }),
                ),
                Run::control(
                    0,
                    InlineControl::Field(FieldControl {
                        kind: FieldKind::ClickHere,
                        name: "filled".to_string(),
                        command: "GuideHint;".to_string(),
                        instruction: "GuideHint".to_string(),
                        text: "FilledValue".to_string(),
                    }),
                ),
            ],
            ..Paragraph::default()
        };
        doc.sections[0].paragraphs.push(para);

        let pages = pagination::paginate_document(&doc);
        let tree = build_page_layer_tree(&pages[0], 1);

        let screen_svg = render_page_svg_with_profile(&tree, false, false, RenderProfile::Screen);
        let print_svg = render_page_svg_with_profile(&tree, false, false, RenderProfile::Print);

        assert!(screen_svg.contains("GuideHint"));
        assert!(screen_svg.contains("FilledValue"));
        assert!(!print_svg.contains("GuideHint"));
        assert!(print_svg.contains("FilledValue"));
        assert!(print_svg.contains("scale(0.800,1)"));
        assert!(print_svg.contains("letter-spacing="));
    }

    #[test]
    fn svg_renders_gradient_hatch_rotated_text_and_clip_ops() {
        let tree = PageLayerTree {
            schema_version: PAINT_IR_SCHEMA_VERSION,
            revision: 1,
            page_index: 0,
            width_px: 300.0,
            height_px: 200.0,
            layers: vec![PaintLayer {
                plane: ReplayPlane::Body,
                ops: vec![
                    PaintOp::FillGradient {
                        x: 10.0,
                        y: 10.0,
                        width: 120.0,
                        height: 60.0,
                        angle_deg: 45.0,
                        stops: vec![
                            (0.0, ColorRef::rgb(255, 0, 0)),
                            (1.0, ColorRef::rgb(0, 0, 255)),
                        ],
                    },
                    PaintOp::FillHatch {
                        x: 140.0,
                        y: 10.0,
                        width: 120.0,
                        height: 60.0,
                        style: HatchStyle::CrossDiagonal,
                        fg: ColorRef::rgb(30, 41, 59),
                        bg: Some(ColorRef::rgb(241, 245, 249)),
                    },
                    PaintOp::ClipRectPush {
                        x: 10.0,
                        y: 80.0,
                        width: 100.0,
                        height: 80.0,
                    },
                    PaintOp::RotatedTextRun {
                        x: 50.0,
                        y: 100.0,
                        text: "ABC".to_string(),
                        font_family: "sans-serif".to_string(),
                        font_size_px: 14.0,
                        bold: false,
                        italic: false,
                        underline: false,
                        strikeout: false,
                        color: ColorRef::BLACK,
                        width_px: 30.0,
                        angle_deg: 90.0,
                    },
                    PaintOp::ClipPop,
                ],
            }],
            debug_ops: Vec::new(),
            text_ir_v2: Vec::new(),
        };

        let svg = render_page_svg(&tree, false);
        assert!(svg.contains("<defs>"));
        assert!(svg.contains("<linearGradient id=\"grad-1\""));
        assert!(svg.contains("fill=\"url(#grad-1)\""));
        assert!(svg.contains("<pattern id=\"hatch-1\""));
        assert!(svg.contains("fill=\"url(#hatch-1)\""));
        assert!(svg.contains("<clipPath id=\"clip-1\">"));
        assert!(svg.contains("clip-path=\"url(#clip-1)\""));
        assert!(svg.contains("transform=\"rotate(90.00 50.00 100.00)\""));
        assert!(svg.contains(">ABC</text>"));

        let svg_paths = render_page_svg_with_options(&tree, false, true);
        assert!(svg_paths.contains("<g transform=\"rotate(90.00 50.00 100.00)\">"));
        assert!(svg_paths.contains("<path d=\""));
    }

    #[test]
    fn svg_v2_renders_layered_planes_dedup_defs_gradients_hatches_and_clips() {
        let mut doc = PaintDocument::new(7, PaintProfile::Screen);
        let img_id = doc.resources.insert_image(
            "image/png",
            vec![137, 80, 78, 71, 13, 10, 26, 10],
            Some(2),
            Some(2),
        );
        let mut page = crate::paint::PaintPage::new(0, 400.0, 300.0);

        let lin_grad = PaintBrush::LinearGradient {
            x0: 10.0,
            y0: 10.0,
            x1: 110.0,
            y1: 10.0,
            stops: vec![
                GradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
                GradientStop::new(1.0, PaintColor::rgba(0, 0, 255, 128)),
            ],
            spread: SpreadMode::Reflect,
        };
        let rad_grad = PaintBrush::RadialGradient {
            cx: 180.0,
            cy: 40.0,
            r: 30.0,
            fx: 170.0,
            fy: 35.0,
            stops: vec![
                GradientStop::new(0.0, PaintColor::WHITE),
                GradientStop::new(1.0, PaintColor::rgb(37, 99, 235)),
            ],
            spread: SpreadMode::Pad,
        };

        // Repeat identical linear gradient twice to verify <defs> deduplication!
        page.tree.push_command(
            PaintPlane::MasterBackground,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 10.0,
                    y: 10.0,
                    width: 100.0,
                    height: 40.0,
                },
                brush: lin_grad.clone(),
            },
        );
        page.tree.push_command(
            PaintPlane::MasterBackground,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 10.0,
                    y: 60.0,
                    width: 100.0,
                    height: 20.0,
                },
                brush: lin_grad,
            },
        );
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::DrawEllipse {
                cx: 180.0,
                cy: 40.0,
                rx: 30.0,
                ry: 25.0,
                fill: Some(rad_grad),
                stroke: Some((
                    StrokeStyle {
                        width: 2.0,
                        dash_array: vec![4.0, 2.0],
                        dash_offset: 1.0,
                        cap: LineCap::Round,
                        join: LineJoin::Bevel,
                        miter_limit: 4.0,
                    },
                    PaintColor::BLACK,
                )),
            },
        );

        // Exercise all 6 Hancom hatch styles
        for (i, kind) in [
            HatchStyle::Horizontal,
            HatchStyle::Vertical,
            HatchStyle::Slash,
            HatchStyle::BackSlash,
            HatchStyle::Cross,
            HatchStyle::CrossDiagonal,
        ]
        .into_iter()
        .enumerate()
        {
            page.tree.push_command(
                PaintPlane::FlowContent,
                PaintCommand::FillRect {
                    rect: RectPx {
                        x: 10.0 + (i as f64) * 30.0,
                        y: 90.0,
                        width: 24.0,
                        height: 24.0,
                    },
                    brush: PaintBrush::HatchPattern {
                        kind,
                        fg: PaintColor::rgb(15, 23, 42),
                        bg: Some(PaintColor::rgb(241, 245, 249)),
                        spacing_pt: 4.5,
                        line_width_pt: 0.6,
                    },
                },
            );
        }

        // Vector even-odd clip path + affine transform + blend mode + opacity + reused arena image
        let mut star = VectorPath::new();
        star.move_to(250.0, 100.0)
            .line_to(290.0, 180.0)
            .line_to(210.0, 130.0)
            .line_to(290.0, 130.0)
            .line_to(210.0, 180.0)
            .close();
        page.tree.push_node(
            PaintPlane::FloatOverlay,
            LayerNode::Group {
                transform: Some(Transform2D::translate(5.0, 10.0)),
                clip: Some(ClipShape::VectorPath {
                    path: star.clone(),
                    fill_rule: FillRule::EvenOdd,
                }),
                opacity: 0.75,
                blend_mode: BlendMode::Multiply,
                isolation: true,
                metadata: Some(GroupMetadata::with_role(SemanticRole::Shape)),
                children: vec![LayerNode::leaf(vec![
                    PaintCommand::FillPath {
                        path: star,
                        fill_rule: FillRule::EvenOdd,
                        brush: PaintBrush::Solid(PaintColor::rgb(16, 185, 129)),
                    },
                    PaintCommand::DrawImage {
                        rect: RectPx {
                            x: 220.0,
                            y: 110.0,
                            width: 40.0,
                            height: 40.0,
                        },
                        resource_id: img_id,
                        source_crop: None,
                        opacity: 0.9,
                        effect: ImageEffectSpec::default(),
                    },
                    PaintCommand::DrawImage {
                        rect: RectPx {
                            x: 265.0,
                            y: 110.0,
                            width: 20.0,
                            height: 20.0,
                        },
                        resource_id: img_id,
                        source_crop: None,
                        opacity: 1.0,
                        effect: ImageEffectSpec::default(),
                    },
                ])],
            },
        );

        doc.add_page(page);
        let svgs = render_paint_document_to_svg(&doc);
        assert_eq!(svgs.len(), 1);
        let svg = &svgs[0];

        assert!(svg.contains("data-plane=\"master-background\""));
        assert!(svg.contains("data-plane=\"flow-content\""));
        assert!(svg.contains("data-plane=\"float-overlay\""));
        assert!(svg.contains("data-plane=\"page-foreground\""));
        assert_eq!(
            svg.matches("<linearGradient ").count(),
            1,
            "Identical linear gradient must deduplicate in <defs>"
        );
        assert!(svg.contains("spreadMethod=\"reflect\""));
        assert!(svg.contains("<radialGradient "));
        assert_eq!(
            svg.matches("<pattern id=\"hatch-v2-").count(),
            6,
            "All 6 hatch patterns must be emitted"
        );
        assert!(svg.contains("clip-rule=\"evenodd\""));
        assert!(svg.contains("fill-rule=\"evenodd\""));
        assert!(svg.contains("mix-blend-mode:multiply;"));
        assert!(svg.contains("isolation:isolate;"));
        assert!(svg.contains("transform=\"matrix(1.0000 0.0000 0.0000 1.0000 5.00 10.00)\""));
        assert!(svg.contains("stroke-dasharray=\"4.00,2.00\""));
        assert!(svg.contains("stroke-dashoffset=\"1.00\""));
        assert!(svg.contains("stroke-linecap=\"round\""));
        assert!(svg.contains("stroke-linejoin=\"bevel\""));
        assert_eq!(
            svg.matches("<symbol id=\"img-0\"").count(),
            1,
            "Arena image must deduplicate into one <symbol>"
        );
        assert_eq!(svg.matches("<use href=\"#img-0\"").count(), 2);

        // Byte-determinism check
        let svgs2 = render_paint_document_to_svg(&doc);
        assert_eq!(svgs, svgs2);
        assert!(svg_capabilities().is_self_consistent());
    }

    #[test]
    fn svg_v2_renders_wave_3d_borders_text_decorations_and_safe_links() {
        let mut tree = SceneLayerTree::new(0, 400.0, 250.0);
        let arena = ResourceArena::new();

        let decos = TextDecorations {
            underline: Some(crate::paint::UnderlineSpec {
                style: UnderlineStyle::Wave,
                color: Some(PaintColor::rgb(220, 38, 38)),
                position: UnderlinePosition::Bottom,
            }),
            strikeout: Some(crate::paint::StrikeoutSpec {
                style: StrikeoutStyle::Double,
                color: None,
            }),
            sym_marks: vec![
                SymMarkPosition {
                    x: 40.0,
                    y: 42.0,
                    kind: SymMarkKind::DotAbove,
                    size_px: 4.0,
                    color: None,
                },
                SymMarkPosition {
                    x: 52.0,
                    y: 42.0,
                    kind: SymMarkKind::SesameOpen,
                    size_px: 4.0,
                    color: None,
                },
            ],
            outline: TextOutlineStyle::Solid,
            outline_color: Some(PaintColor::rgb(30, 58, 138)),
            shadow: Some(crate::paint::TextShadow {
                kind: TextShadowKind::Drop,
                offset_x_px: 2.0,
                offset_y_px: 2.0,
                color: PaintColor::rgba(0, 0, 0, 96),
            }),
            emboss: EmbossMode::Emboss,
            rotated: Some(crate::paint::RotatedText {
                angle_deg: 15.0,
                pivot_x: 30.0,
                pivot_y: 60.0,
            }),
            ruby: Some(RubyRun {
                main_text: "漢字".to_string(),
                sub_text: "한자".to_string(),
                position: crate::paint::RubyPosition::Top,
                align: crate::paint::RubyAlign::Center,
                sub_font_size_px: 8.0,
                sub_x: 32.0,
                sub_y: 44.0,
                sub_width_px: 20.0,
            }),
            shade_color: Some(PaintColor::rgb(254, 249, 195)),
            ..TextDecorations::default()
        };

        tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::leaf(vec![
                PaintCommand::StrokeLine {
                    x1: 20.0,
                    y1: 20.0,
                    x2: 200.0,
                    y2: 20.0,
                    stroke: StrokeStyle::solid(2.0),
                    color: PaintColor::rgb(30, 64, 175),
                    border_style: BorderLineStyle::Wave,
                },
                PaintCommand::StrokeLine {
                    x1: 20.0,
                    y1: 32.0,
                    x2: 200.0,
                    y2: 32.0,
                    stroke: StrokeStyle::solid(2.5),
                    color: PaintColor::rgb(71, 85, 105),
                    border_style: BorderLineStyle::DoubleWave,
                },
                PaintCommand::StrokeLine {
                    x1: 20.0,
                    y1: 44.0,
                    x2: 200.0,
                    y2: 44.0,
                    stroke: StrokeStyle::solid(3.0),
                    color: PaintColor::rgb(100, 116, 139),
                    border_style: BorderLineStyle::Thick3D,
                },
                PaintCommand::DrawText {
                    x: 30.0,
                    y: 60.0,
                    text: "Decorated".to_string(),
                    font_family: "Noto Sans KR".to_string(),
                    font_resource_id: None,
                    font_size_px: 16.0,
                    bold: true,
                    italic: false,
                    color: PaintColor::BLACK,
                    width_px: 90.0,
                    ratio_percent: 100,
                    spacing_percent: 0,
                    decorations: Box::new(decos),
                    source_id: None,
                    editor_only: false,
                },
            ]),
        );

        let links = vec![
            LinkAnnotation::uri(
                RectPx {
                    x: 30.0,
                    y: 46.0,
                    width: 90.0,
                    height: 18.0,
                },
                "https://example.org",
            ),
            LinkAnnotation::internal(
                RectPx {
                    x: 130.0,
                    y: 46.0,
                    width: 60.0,
                    height: 18.0,
                },
                2,
                0.0,
                10.0,
            ),
            LinkAnnotation::uri(
                RectPx {
                    x: 200.0,
                    y: 46.0,
                    width: 40.0,
                    height: 18.0,
                },
                "javascript:alert(1)",
            ),
        ];

        let svg = render_scene_tree_to_svg(&tree, &arena, &links);
        assert!(
            svg.contains("<path d=\"M20.00 20.00 C"),
            "Wave border must emit cubic Bezier path"
        );
        assert!(svg.contains("transform=\"rotate(15.00 30.00 60.00)\""));
        assert!(svg.contains("<circle cx=\"40.00\" cy=\"42.00\""));
        assert!(svg.contains(">한자</text>"));
        assert!(
            svg.contains("<a href=\"https://example.org\" target=\"_blank\" rel=\"noopener\">")
        );
        assert!(svg.contains("<a href=\"#page-3\">"));
        assert!(!svg.contains("javascript:alert(1)"));
    }

    #[test]
    fn svg_v2_embeds_subsetted_font_face_and_deduplicates_paths_and_inline_images() {
        let mut arena = ResourceArena::new();
        let font_candidates = [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
            "/usr/share/fonts/opentype/ipafont-gothic/ipag.ttf",
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/System/Library/Fonts/Geneva.ttf",
            "/System/Library/Fonts/Monaco.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
        ];
        let font_bytes = font_candidates
            .iter()
            .find_map(|p| std::fs::read(p).ok())
            .expect("Expected at least one system TrueType font for subset embedding test");
        let full_len = font_bytes.len();
        let font_id = arena.insert_font("TestSubsetFont", false, false, font_bytes);

        let mut tree = SceneLayerTree::new(0, 300.0, 200.0);
        let mut glyph = VectorPath::new();
        glyph
            .move_to(0.0, 0.0)
            .line_to(10.0, 0.0)
            .line_to(5.0, 10.0)
            .close();

        // Repeated glyph outline (3x), repeated FillPath (2x), repeated DrawInlineImage (2x)
        tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::leaf(vec![
                PaintCommand::DrawText {
                    x: 10.0,
                    y: 30.0,
                    text: "Hello SVG!".to_string(),
                    font_family: "TestSubsetFont".to_string(),
                    font_resource_id: Some(font_id),
                    font_size_px: 16.0,
                    bold: false,
                    italic: false,
                    color: PaintColor::BLACK,
                    width_px: 80.0,
                    ratio_percent: 100,
                    spacing_percent: 0,
                    decorations: Box::default(),
                    source_id: None,
                    editor_only: false,
                },
                PaintCommand::DrawGlyphOutline {
                    x: 10.0,
                    y: 60.0,
                    path: glyph.clone(),
                    fill: Some(PaintColor::BLACK),
                    stroke: None,
                },
                PaintCommand::DrawGlyphOutline {
                    x: 30.0,
                    y: 60.0,
                    path: glyph.clone(),
                    fill: Some(PaintColor::rgb(200, 20, 20)),
                    stroke: None,
                },
                PaintCommand::DrawGlyphOutline {
                    x: 50.0,
                    y: 60.0,
                    path: glyph.clone(),
                    fill: Some(PaintColor::rgb(20, 20, 200)),
                    stroke: None,
                },
                PaintCommand::FillPath {
                    path: glyph.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(PaintColor::rgb(10, 120, 10)),
                },
                PaintCommand::DrawInlineImage {
                    rect: RectPx {
                        x: 10.0,
                        y: 90.0,
                        width: 24.0,
                        height: 24.0,
                    },
                    mime: "image/png".to_string(),
                    data_base64: "iVBORw0KGgo=".to_string(),
                    opacity: 1.0,
                },
                PaintCommand::DrawInlineImage {
                    rect: RectPx {
                        x: 50.0,
                        y: 90.0,
                        width: 24.0,
                        height: 24.0,
                    },
                    mime: "image/png".to_string(),
                    data_base64: "iVBORw0KGgo=".to_string(),
                    opacity: 1.0,
                },
            ]),
        );

        let opts = SvgRenderOptions {
            embed_fonts: true,
            embed_subset_fonts: true,
            ..SvgRenderOptions::default()
        };
        let svg_a = render_scene_tree_to_svg_with_options(&tree, &arena, &[], &opts);
        let svg_b = render_scene_tree_to_svg_with_options(&tree, &arena, &[], &opts);
        assert_eq!(
            svg_a, svg_b,
            "Subsetted SVG output must be byte-deterministic"
        );

        // 1. Verify subsetted @font-face embedded inside <defs><style>
        assert!(svg_a.contains("<style>"));
        assert!(svg_a.contains("@font-face { font-family: \"TestSubsetFont\""));
        let marker = "data:font/ttf;base64,";
        let start = svg_a.find(marker).expect("missing base64 subset TTF") + marker.len();
        let end = svg_a[start..].find('"').expect("missing closing quote") + start;
        let decoded_ttf = base64::engine::general_purpose::STANDARD
            .decode(&svg_a[start..end])
            .expect("valid base64 subset TTF");
        assert!(
            decoded_ttf.len() < full_len / 4,
            "Subsetted TTF ({} bytes) must be far smaller than full font ({} bytes)",
            decoded_ttf.len(),
            full_len
        );
        let face = ttf_parser::Face::parse(&decoded_ttf, 0)
            .expect("Embedded subset TTF must parse cleanly with ttf_parser");
        for ch in ['H', 'e', 'l', 'o', 'S', 'V', 'G', '!'] {
            assert!(
                face.glyph_index(ch).is_some(),
                "Subsetted SVG font must map used character `{ch}`"
            );
        }

        // 2. Verify repeated path deduplicated into ONE <path id="path-v2-1"> + 4 <use href="#path-v2-1">
        assert_eq!(svg_a.matches("<path id=\"path-v2-1\"").count(), 1);
        assert_eq!(svg_a.matches("<use href=\"#path-v2-1\"").count(), 4);

        // 3. Verify repeated DrawInlineImage deduplicated into ONE <symbol id="inl-img-1"> + 2 <use>
        assert_eq!(svg_a.matches("<symbol id=\"inl-img-1\"").count(), 1);
        assert_eq!(svg_a.matches("<use href=\"#inl-img-1\"").count(), 2);
    }
}
