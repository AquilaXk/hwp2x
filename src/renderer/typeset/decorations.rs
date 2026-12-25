//! Hancom Text Decorations & Character Effects Emitter (Spec §1.8).
//!
//! Supports:
//! - Underline (`Bottom` anchored to line baseline even under vertical `char_offset`, `Top`, `Center`),
//!   Strikeout, and Overline across all 12+ Hancom `BorderLineStyle` shapes.
//! - Emphasis marks (`SymMark` / `강조점`) centered above every visible grapheme cluster (or to the
//!   right in vertical writing).
//! - 6-style character `Outline` using Hancom's 1/600-inch print pen quantum with round caps & joins.
//! - `Drop` (`Discontinuous`) and `Continuous` extruded text shadows.
//! - `Emboss` / `Engrave` dual-offset highlight/shadow passes.
//! - `ShadeColor` run highlight backdrop.
//! - `CharOverlap` (`글자 겹침`) compositing with all 8 `CharOverlapBorder` enclosure shapes.

use crate::model::{
    BorderLineStyle as ModelBorderStyle, CharOverlap, CharOverlapBorder, CharShape, OutlineType,
    ShadowType, SymMark, UnderlineKind,
};
use crate::paint::{
    BorderLineStyle as PaintBorderStyle, EmbossMode, FillRule, LineCap, LineJoin, OverlineSpec,
    PaintBrush, PaintColor, PaintCommand, PathVerb, StrikeoutSpec, StrikeoutStyle, StrokeGeometry,
    StrokeStyle, SymMarkKind, SymMarkPosition, TextDecorations, TextOutlineStyle, TextShadow,
    TextShadowKind, UnderlinePosition, UnderlineSpec, UnderlineStyle, VectorPath,
};
use crate::renderer::font_env::FontCategory;
use crate::renderer::font_metrics::{
    measure_glyph_advance_for_category_px, outline_text_run_styled,
};
use crate::renderer::typeset::tabs::model_to_paint_border_style;
use crate::units::RectPx;
use std::f64::consts::{FRAC_PI_2, TAU};

/// Hancom 1/600-inch print pen quantum converted to 96-DPI CSS pixels (`96 / 600 = 0.16 px`).
pub const HANCOM_PRINT_QUANTUM_PX: f64 = 96.0 / 600.0;

/// Map `model::BorderLineStyle` to `paint::UnderlineStyle`.
pub const fn map_underline_style(style: ModelBorderStyle) -> UnderlineStyle {
    match style {
        ModelBorderStyle::None => UnderlineStyle::None,
        ModelBorderStyle::Solid => UnderlineStyle::Single,
        ModelBorderStyle::Dash | ModelBorderStyle::LongDash => UnderlineStyle::Dashed,
        ModelBorderStyle::Dot | ModelBorderStyle::CircleDot => UnderlineStyle::Dotted,
        ModelBorderStyle::DashDot => UnderlineStyle::DashDot,
        ModelBorderStyle::DashDotDot => UnderlineStyle::DashDotDot,
        ModelBorderStyle::DoubleSlim
        | ModelBorderStyle::SlimThick
        | ModelBorderStyle::ThickSlim
        | ModelBorderStyle::SlimThickSlim => UnderlineStyle::Double,
        ModelBorderStyle::Wave => UnderlineStyle::Wave,
        ModelBorderStyle::DoubleWave => UnderlineStyle::DoubleWave,
        ModelBorderStyle::Thick3D
        | ModelBorderStyle::Thick3DReverse
        | ModelBorderStyle::Slim3D
        | ModelBorderStyle::Slim3DReverse => UnderlineStyle::Thick,
    }
}

/// Map `model::BorderLineStyle` to `paint::StrikeoutStyle`.
pub const fn map_strikeout_style(style: ModelBorderStyle) -> StrikeoutStyle {
    match style {
        ModelBorderStyle::None => StrikeoutStyle::None,
        ModelBorderStyle::DoubleSlim
        | ModelBorderStyle::SlimThick
        | ModelBorderStyle::ThickSlim
        | ModelBorderStyle::SlimThickSlim
        | ModelBorderStyle::DoubleWave => StrikeoutStyle::Double,
        ModelBorderStyle::Dash
        | ModelBorderStyle::LongDash
        | ModelBorderStyle::DashDot
        | ModelBorderStyle::DashDotDot => StrikeoutStyle::Dashed,
        ModelBorderStyle::Dot | ModelBorderStyle::CircleDot => StrikeoutStyle::Dotted,
        _ => StrikeoutStyle::Single,
    }
}

/// Map `model::OutlineType` (6 styles) to `paint::TextOutlineStyle`.
pub const fn map_outline_style(outline: OutlineType, legacy_flag: bool) -> TextOutlineStyle {
    match outline {
        OutlineType::Solid => TextOutlineStyle::Solid,
        OutlineType::Dot => TextOutlineStyle::Dotted,
        OutlineType::Thick => TextOutlineStyle::ThickSolid,
        OutlineType::Dash => TextOutlineStyle::Dashed,
        OutlineType::DashDot => TextOutlineStyle::DashDot,
        OutlineType::DashDotDot => TextOutlineStyle::DashDotDot,
        OutlineType::None if legacy_flag => TextOutlineStyle::Solid,
        OutlineType::None => TextOutlineStyle::None,
    }
}

/// Map `model::SymMark` to `paint::SymMarkKind`.
pub const fn map_sym_mark(mark: SymMark) -> SymMarkKind {
    match mark {
        SymMark::None => SymMarkKind::None,
        SymMark::DotAbove | SymMark::DotAbove2 => SymMarkKind::DotAbove,
        SymMark::RingAbove => SymMarkKind::RingAbove,
        SymMark::Caron => SymMarkKind::Caron,
        SymMark::Tilde => SymMarkKind::Tilde,
        SymMark::Colon => SymMarkKind::Colon,
        SymMark::DotMiddle => SymMarkKind::DotMiddle,
        SymMark::Comma => SymMarkKind::Comma,
        SymMark::SesameFilled => SymMarkKind::SesameFilled,
        SymMark::SesameOpen => SymMarkKind::SesameOpen,
    }
}

/// Geometry input describing a positioned run for decoration emission.
#[derive(Debug, Clone, PartialEq)]
pub struct DecoratedRunGeometry<'a> {
    pub text: &'a str,
    pub x: f64,
    /// Line baseline Y (unshifted by `char_offset`; `Bottom` underline anchors here per Spec §1.8).
    pub line_baseline_y: f64,
    /// Effective glyph baseline Y (shifted by `char_offset` / super / subscript).
    pub glyph_baseline_y: f64,
    /// Visual ink width excluding trailing soft-wrap whitespace (so underline never bleeds).
    pub ink_width_px: f64,
    pub font_size_px: f64,
    pub ascent_px: f64,
    pub descent_px: f64,
    pub bold: bool,
    pub ratio_percent: u16,
    pub spacing_percent: i16,
    /// Optional per-cluster `(center_x, glyph_top_y, is_visible)` coordinates for `SymMark` placement.
    pub cluster_anchors: &'a [(f64, f64, bool)],
    /// If `true`, places emphasis marks to the right of each glyph rather than above (vertical mode).
    pub vertical_mode: bool,
}

/// Build Paint IR v2 [`TextDecorations`] metadata from a `CharShape` and run geometry.
pub fn build_text_decorations(cs: &CharShape, geom: &DecoratedRunGeometry<'_>) -> TextDecorations {
    let mut dec = TextDecorations::default();

    // ShadeColor
    if let Some(sc) = cs.shade_color {
        dec.shade_color = Some(PaintColor::from(sc));
    }

    // Underline / Overline
    match cs.underline {
        UnderlineKind::None => {}
        UnderlineKind::Bottom => {
            let st = if cs.underline_shape == ModelBorderStyle::None {
                UnderlineStyle::Single
            } else {
                map_underline_style(cs.underline_shape)
            };
            dec.underline = Some(UnderlineSpec {
                style: st,
                color: Some(PaintColor::from(cs.underline_color)),
                position: UnderlinePosition::Bottom,
            });
        }
        UnderlineKind::Center => {
            let st = if cs.underline_shape == ModelBorderStyle::None {
                UnderlineStyle::Single
            } else {
                map_underline_style(cs.underline_shape)
            };
            dec.underline = Some(UnderlineSpec {
                style: st,
                color: Some(PaintColor::from(cs.underline_color)),
                position: UnderlinePosition::Center,
            });
        }
        UnderlineKind::Top => {
            let raw = if cs.overline_shape != ModelBorderStyle::None {
                cs.overline_shape
            } else if cs.underline_shape != ModelBorderStyle::None {
                cs.underline_shape
            } else {
                ModelBorderStyle::Solid
            };
            dec.overline = Some(OverlineSpec {
                style: map_underline_style(raw),
                color: Some(PaintColor::from(cs.overline_color)),
            });
        }
    }
    if dec.overline.is_none() && cs.overline_shape != ModelBorderStyle::None {
        dec.overline = Some(OverlineSpec {
            style: map_underline_style(cs.overline_shape),
            color: Some(PaintColor::from(cs.overline_color)),
        });
    }

    // Strikeout
    if cs.strikeout {
        let st = if cs.strikeout_shape == ModelBorderStyle::None {
            StrikeoutStyle::Single
        } else {
            map_strikeout_style(cs.strikeout_shape)
        };
        dec.strikeout = Some(StrikeoutSpec {
            style: st,
            color: Some(PaintColor::from(cs.strikeout_color)),
        });
    }

    // Outline (6 styles)
    dec.outline = map_outline_style(cs.outline_type, cs.outline);
    if dec.outline != TextOutlineStyle::None {
        dec.outline_color = Some(PaintColor::from(cs.text_color));
    }

    // Shadow (Drop / Continuous)
    let shadow_kind = match cs.shadow_type {
        ShadowType::Discontinuous => TextShadowKind::Drop,
        ShadowType::Continuous => TextShadowKind::Continuous,
        ShadowType::None if cs.shadow => TextShadowKind::Drop,
        ShadowType::None => TextShadowKind::None,
    };
    if shadow_kind != TextShadowKind::None {
        dec.shadow = Some(TextShadow {
            kind: shadow_kind,
            offset_x_px: geom.font_size_px * (f64::from(cs.shadow_offset_x) / 100.0),
            offset_y_px: geom.font_size_px * (f64::from(cs.shadow_offset_y) / 100.0),
            color: PaintColor::from(cs.shadow_color),
        });
    }

    // Emboss / Engrave
    dec.emboss = if cs.emboss {
        EmbossMode::Emboss
    } else if cs.engrave {
        EmbossMode::Engrave
    } else {
        EmbossMode::None
    };

    // SymMark emphasis marks (centered above each non-whitespace cluster, or right in vertical mode)
    let sym_kind = map_sym_mark(cs.sym_mark);
    if sym_kind != SymMarkKind::None {
        let mark_size = (geom.font_size_px * 0.15).clamp(1.2, 6.0);
        let mark_color = Some(PaintColor::from(cs.text_color));
        for &(cx, top_y, visible) in geom.cluster_anchors {
            if !visible {
                continue;
            }
            let (mx, my) = if geom.vertical_mode {
                (
                    cx + geom.font_size_px * 0.62,
                    top_y + geom.font_size_px * 0.5,
                )
            } else {
                (cx, top_y - mark_size * 1.1)
            };
            dec.sym_marks.push(SymMarkPosition {
                x: mx,
                y: my,
                kind: sym_kind,
                size_px: mark_size,
                color: mark_color,
            });
        }
    }

    dec
}

/// Emit concrete `PaintCommand`s for all active decorations and character effects on a run:
/// - Background `ShadeColor` rect
/// - `Shadow` (`Drop` / `Continuous` extruded trail)
/// - `Emboss` / `Engrave` dual-offset highlight/shadow glyph outlines
/// - 6-style `Outline` stroked glyph outlines (1 or 2 Hancom print quanta with round caps/joins)
/// - `Underline`, `Strikeout`, `Overline` (matching all 12+ Hancom shapes)
/// - `SymMark` emphasis marks (vector dot/ring/caron/tilde/comma/colon/sesame primitives).
pub fn emit_decoration_commands(
    cs: &CharShape,
    geom: &DecoratedRunGeometry<'_>,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::new();
    let text_color = PaintColor::from(cs.text_color);

    // 1. Background highlight (`ShadeColor`)
    if let Some(sc) = cs.shade_color
        && geom.ink_width_px > 0.0
    {
        cmds.push(PaintCommand::FillRect {
            rect: RectPx {
                x: geom.x,
                y: geom.glyph_baseline_y - geom.ascent_px,
                width: geom.ink_width_px,
                height: (geom.ascent_px + geom.descent_px).max(1.0),
            },
            brush: PaintBrush::Solid(PaintColor::from(sc)),
        });
    }

    let need_outline_path = !geom.text.is_empty()
        && (cs.outline
            || cs.outline_type != OutlineType::None
            || cs.shadow
            || cs.shadow_type != ShadowType::None
            || cs.emboss
            || cs.engrave);

    if need_outline_path {
        let (path_cmds, _) = outline_text_run_styled(
            geom.text,
            geom.x,
            geom.glyph_baseline_y,
            geom.font_size_px,
            geom.bold,
            geom.ratio_percent,
            geom.spacing_percent,
        );
        let base_path = VectorPath::from_path_cmds(&path_cmds);

        // 2. Shadow (`Discontinuous` Drop vs `Continuous` extruded trail)
        let shadow_type = if cs.shadow_type != ShadowType::None {
            cs.shadow_type
        } else if cs.shadow {
            ShadowType::Discontinuous
        } else {
            ShadowType::None
        };
        if shadow_type != ShadowType::None && !base_path.is_empty() {
            let dx = geom.font_size_px * (f64::from(cs.shadow_offset_x) / 100.0);
            let dy = geom.font_size_px * (f64::from(cs.shadow_offset_y) / 100.0);
            let shadow_col = PaintColor::from(cs.shadow_color);
            match shadow_type {
                ShadowType::Discontinuous => {
                    cmds.push(PaintCommand::DrawGlyphOutline {
                        x: geom.x + dx,
                        y: geom.glyph_baseline_y + dy,
                        path: translate_vector_path(&base_path, dx, dy),
                        fill: Some(shadow_col),
                        stroke: None,
                    });
                }
                ShadowType::Continuous => {
                    let dist = dx.hypot(dy);
                    let steps = (dist / 0.75).ceil().clamp(2.0, 24.0) as usize;
                    for step in (1..=steps).rev() {
                        let t = step as f64 / steps as f64;
                        let sx = dx * t;
                        let sy = dy * t;
                        cmds.push(PaintCommand::DrawGlyphOutline {
                            x: geom.x + sx,
                            y: geom.glyph_baseline_y + sy,
                            path: translate_vector_path(&base_path, sx, sy),
                            fill: Some(shadow_col),
                            stroke: None,
                        });
                    }
                }
                ShadowType::None => {}
            }
        }

        // 3. Emboss / Engrave dual-offset highlight/shadow passes
        if (cs.emboss || cs.engrave) && !base_path.is_empty() {
            let off = (geom.font_size_px * 0.045).clamp(0.45, 1.5);
            let hi = PaintColor::WHITE;
            let lo = text_color.darken(0.55);
            let (tl_col, br_col) = if cs.emboss { (hi, lo) } else { (lo, hi) };
            cmds.push(PaintCommand::DrawGlyphOutline {
                x: geom.x - off,
                y: geom.glyph_baseline_y - off,
                path: translate_vector_path(&base_path, -off, -off),
                fill: Some(tl_col),
                stroke: None,
            });
            cmds.push(PaintCommand::DrawGlyphOutline {
                x: geom.x + off,
                y: geom.glyph_baseline_y + off,
                path: translate_vector_path(&base_path, off, off),
                fill: Some(br_col),
                stroke: None,
            });
            // Neutral body face fill
            let body_col = text_color.lighten(0.35);
            cmds.push(PaintCommand::DrawGlyphOutline {
                x: geom.x,
                y: geom.glyph_baseline_y,
                path: base_path.clone(),
                fill: Some(body_col),
                stroke: None,
            });
        }

        // 4. 6-Style Hancom Outline (1 or 2 print quanta, round cap & join, transparent interior)
        let outline_style = map_outline_style(cs.outline_type, cs.outline);
        if outline_style != TextOutlineStyle::None && !base_path.is_empty() {
            let stroke = build_outline_stroke_style(outline_style, geom.font_size_px);
            cmds.push(PaintCommand::DrawGlyphOutline {
                x: geom.x,
                y: geom.glyph_baseline_y,
                path: base_path,
                fill: None,
                stroke: Some((stroke, text_color)),
            });
        }
    }

    // 5. Underline (Bottom anchored to `line_baseline_y`, Center, Top/Overline)
    if geom.ink_width_px > 0.0 {
        let stroke_w = (geom.font_size_px * 0.065).clamp(0.65, 2.5);
        match cs.underline {
            UnderlineKind::Bottom => {
                let model_st = if cs.underline_shape == ModelBorderStyle::None {
                    ModelBorderStyle::Solid
                } else {
                    cs.underline_shape
                };
                let y = geom.line_baseline_y + (geom.font_size_px * 0.14).max(1.2);
                emit_styled_rule(
                    &mut cmds,
                    geom.x,
                    y,
                    geom.x + geom.ink_width_px,
                    y,
                    stroke_w,
                    model_to_paint_border_style(model_st),
                    PaintColor::from(cs.underline_color),
                );
            }
            UnderlineKind::Center => {
                let model_st = if cs.underline_shape == ModelBorderStyle::None {
                    ModelBorderStyle::Solid
                } else {
                    cs.underline_shape
                };
                let y = geom.glyph_baseline_y - geom.font_size_px * 0.34;
                emit_styled_rule(
                    &mut cmds,
                    geom.x,
                    y,
                    geom.x + geom.ink_width_px,
                    y,
                    stroke_w,
                    model_to_paint_border_style(model_st),
                    PaintColor::from(cs.underline_color),
                );
            }
            UnderlineKind::Top => {
                let model_st = if cs.overline_shape != ModelBorderStyle::None {
                    cs.overline_shape
                } else if cs.underline_shape != ModelBorderStyle::None {
                    cs.underline_shape
                } else {
                    ModelBorderStyle::Solid
                };
                let y = geom.glyph_baseline_y - geom.ascent_px - 1.0;
                emit_styled_rule(
                    &mut cmds,
                    geom.x,
                    y,
                    geom.x + geom.ink_width_px,
                    y,
                    stroke_w,
                    model_to_paint_border_style(model_st),
                    PaintColor::from(cs.overline_color),
                );
            }
            UnderlineKind::None => {}
        }

        // Independent Overline (when set separately from UnderlineKind::Top)
        if cs.underline != UnderlineKind::Top && cs.overline_shape != ModelBorderStyle::None {
            let y = geom.glyph_baseline_y - geom.ascent_px - 1.0;
            emit_styled_rule(
                &mut cmds,
                geom.x,
                y,
                geom.x + geom.ink_width_px,
                y,
                stroke_w,
                model_to_paint_border_style(cs.overline_shape),
                PaintColor::from(cs.overline_color),
            );
        }

        // 6. Strikeout (~0.35 em above baseline)
        if cs.strikeout {
            let model_st = if cs.strikeout_shape == ModelBorderStyle::None {
                ModelBorderStyle::Solid
            } else {
                cs.strikeout_shape
            };
            let y = geom.glyph_baseline_y - geom.font_size_px * 0.35;
            emit_styled_rule(
                &mut cmds,
                geom.x,
                y,
                geom.x + geom.ink_width_px,
                y,
                stroke_w,
                model_to_paint_border_style(model_st),
                PaintColor::from(cs.strikeout_color),
            );
        }
    }

    // 7. SymMark emphasis marks vector primitives
    if cs.sym_mark != SymMark::None {
        let dec = build_text_decorations(cs, geom);
        for pos in &dec.sym_marks {
            emit_sym_mark_primitives(&mut cmds, *pos, cs.sym_mark, text_color);
        }
    }

    cmds
}

/// Build the Hancom 6-style outline `StrokeStyle` using 1/600-inch print pen quanta
/// (1 quantum normal, 2 quanta thick, scaled slightly at large display sizes) with round caps/joins.
pub fn build_outline_stroke_style(style: TextOutlineStyle, font_size_px: f64) -> StrokeStyle {
    let scale = (font_size_px / 13.333).clamp(1.0, 4.0);
    let q = HANCOM_PRINT_QUANTUM_PX * scale;
    let (width, dash_array) = match style {
        TextOutlineStyle::None => (0.0, Vec::new()),
        TextOutlineStyle::Solid => (q, Vec::new()),
        TextOutlineStyle::ThickSolid => (q * 2.0, Vec::new()),
        TextOutlineStyle::Dotted => (q, vec![q * 1.2, q * 1.8]),
        TextOutlineStyle::Dashed => (q, vec![q * 4.0, q * 2.2]),
        TextOutlineStyle::DashDot => (q, vec![q * 4.5, q * 1.8, q * 1.2, q * 1.8]),
        TextOutlineStyle::DashDotDot => (
            q,
            vec![q * 4.5, q * 1.5, q * 1.1, q * 1.5, q * 1.1, q * 1.5],
        ),
    };
    StrokeStyle {
        width,
        dash_array,
        dash_offset: 0.0,
        cap: LineCap::Round,
        join: LineJoin::Round,
        miter_limit: 4.0,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_styled_rule(
    cmds: &mut Vec<PaintCommand>,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    width: f64,
    style: PaintBorderStyle,
    color: PaintColor,
) {
    let plan = style.resolve_stroke_plan(x1, y1, x2, y2, width, color);
    for stroke in plan.strokes {
        match stroke.geometry {
            StrokeGeometry::Line { x1, y1, x2, y2 } => cmds.push(PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke: stroke.style,
                color: stroke.color,
                border_style: style,
            }),
            StrokeGeometry::Path(path) => cmds.push(PaintCommand::StrokePath {
                path,
                stroke: stroke.style,
                color: stroke.color,
            }),
        }
    }
}

fn emit_sym_mark_primitives(
    cmds: &mut Vec<PaintCommand>,
    pos: SymMarkPosition,
    raw_mark: SymMark,
    default_color: PaintColor,
) {
    let col = pos.color.unwrap_or(default_color);
    let r = (pos.size_px * 0.5).max(0.6);
    let stroke_w = (r * 0.55).clamp(0.45, 1.5);
    match raw_mark {
        SymMark::None => {}
        SymMark::DotAbove | SymMark::DotMiddle => {
            cmds.push(PaintCommand::DrawEllipse {
                cx: pos.x,
                cy: pos.y,
                rx: r,
                ry: r,
                fill: Some(PaintBrush::Solid(col)),
                stroke: None,
            });
        }
        SymMark::DotAbove2 => {
            let dx = r * 1.5;
            for sign in [-1.0, 1.0] {
                cmds.push(PaintCommand::DrawEllipse {
                    cx: pos.x + sign * dx,
                    cy: pos.y,
                    rx: r * 0.85,
                    ry: r * 0.85,
                    fill: Some(PaintBrush::Solid(col)),
                    stroke: None,
                });
            }
        }
        SymMark::RingAbove => {
            cmds.push(PaintCommand::DrawEllipse {
                cx: pos.x,
                cy: pos.y,
                rx: r * 1.15,
                ry: r * 1.15,
                fill: None,
                stroke: Some((StrokeStyle::solid(stroke_w), col)),
            });
        }
        SymMark::Caron => {
            let mut p = VectorPath::with_capacity(3);
            p.move_to(pos.x - r * 1.4, pos.y - r * 0.7)
                .line_to(pos.x, pos.y + r * 0.8)
                .line_to(pos.x + r * 1.4, pos.y - r * 0.7);
            cmds.push(PaintCommand::StrokePath {
                path: p,
                stroke: StrokeStyle {
                    width: stroke_w,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    ..StrokeStyle::solid(stroke_w)
                },
                color: col,
            });
        }
        SymMark::Tilde => {
            let mut p = VectorPath::with_capacity(2);
            p.move_to(pos.x - r * 1.6, pos.y + r * 0.3).cubic_to(
                pos.x - r * 0.6,
                pos.y - r * 1.2,
                pos.x + r * 0.6,
                pos.y + r * 1.2,
                pos.x + r * 1.6,
                pos.y - r * 0.3,
            );
            cmds.push(PaintCommand::StrokePath {
                path: p,
                stroke: StrokeStyle {
                    width: stroke_w,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    ..StrokeStyle::solid(stroke_w)
                },
                color: col,
            });
        }
        SymMark::Colon => {
            let dy = r * 1.2;
            for sign in [-1.0, 1.0] {
                cmds.push(PaintCommand::DrawEllipse {
                    cx: pos.x,
                    cy: pos.y + sign * dy,
                    rx: r * 0.7,
                    ry: r * 0.7,
                    fill: Some(PaintBrush::Solid(col)),
                    stroke: None,
                });
            }
        }
        SymMark::Comma => {
            let mut p = VectorPath::with_capacity(2);
            p.move_to(pos.x + r * 0.5, pos.y - r * 0.7).quad_to(
                pos.x,
                pos.y + r * 0.3,
                pos.x - r * 0.6,
                pos.y + r * 1.1,
            );
            cmds.push(PaintCommand::StrokePath {
                path: p,
                stroke: StrokeStyle {
                    width: stroke_w * 1.1,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    ..StrokeStyle::solid(stroke_w)
                },
                color: col,
            });
        }
        SymMark::SesameFilled | SymMark::SesameOpen => {
            let mut p = VectorPath::with_capacity(5);
            p.move_to(pos.x, pos.y - r * 1.3)
                .quad_to(pos.x + r * 0.9, pos.y, pos.x, pos.y + r * 1.3)
                .quad_to(pos.x - r * 0.9, pos.y, pos.x, pos.y - r * 1.3)
                .close();
            if raw_mark == SymMark::SesameFilled {
                cmds.push(PaintCommand::FillPath {
                    path: p,
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(col),
                });
            } else {
                cmds.push(PaintCommand::StrokePath {
                    path: p,
                    stroke: StrokeStyle::solid(stroke_w),
                    color: col,
                });
            }
        }
    }
}

fn translate_vector_path(path: &VectorPath, dx: f64, dy: f64) -> VectorPath {
    let verbs = path
        .verbs
        .iter()
        .map(|&v| match v {
            PathVerb::MoveTo { x, y } => PathVerb::MoveTo {
                x: x + dx,
                y: y + dy,
            },
            PathVerb::LineTo { x, y } => PathVerb::LineTo {
                x: x + dx,
                y: y + dy,
            },
            PathVerb::QuadTo { x1, y1, x, y } => PathVerb::QuadTo {
                x1: x1 + dx,
                y1: y1 + dy,
                x: x + dx,
                y: y + dy,
            },
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => PathVerb::CubicTo {
                x1: x1 + dx,
                y1: y1 + dy,
                x2: x2 + dx,
                y2: y2 + dy,
                x: x + dx,
                y: y + dy,
            },
            PathVerb::Close => PathVerb::Close,
        })
        .collect();
    VectorPath::from_verbs(verbs)
}

// ── CharOverlap (`글자 겹침` / `tcps` / `<hp:compose>`) Compositor ───────────

/// Solved composite box for `CharOverlap` (`글자 겹침`).
#[derive(Debug, Clone, PartialEq)]
pub struct CharOverlapLayout {
    pub box_size_px: f64,
    pub inner_font_size_px: f64,
    pub border_type: CharOverlapBorder,
    /// Positioned overlapped characters `(char, draw_x, baseline_y, glyph_width_px)`.
    pub glyphs: Vec<(char, f64, f64, f64)>,
}

/// Solve `CharOverlap` (`글자 겹침`) layout anchored at `(origin_x, baseline_y)`.
pub fn solve_char_overlap(
    overlap: &CharOverlap,
    origin_x: f64,
    baseline_y: f64,
    base_font_size_px: f64,
    category: FontCategory,
    bold: bool,
) -> CharOverlapLayout {
    let base_fs = base_font_size_px.max(2.0);
    let expansion_scale = if overlap.expansion == 0 {
        1.0
    } else {
        (1.0 + f64::from(overlap.expansion.clamp(-50, 100)) / 100.0).clamp(0.5, 2.0)
    };
    let box_size_px = base_fs * expansion_scale;

    let inner_pct = if overlap.inner_char_size <= 0 {
        if overlap.border_type == CharOverlapBorder::None {
            100.0
        } else {
            70.0
        }
    } else {
        f64::from(overlap.inner_char_size.clamp(20, 150))
    };
    let inner_font_size_px = (base_fs * inner_pct / 100.0).max(1.0);

    let cx = origin_x + box_size_px * 0.5;
    let box_top = baseline_y - base_fs * 0.85;
    let cy = box_top + box_size_px * 0.5;
    let inner_baseline = cy + inner_font_size_px * 0.35;

    let glyphs = overlap
        .chars
        .chars()
        .map(|ch| {
            let gw = measure_glyph_advance_for_category_px(ch, category, inner_font_size_px, bold);
            (ch, cx - gw * 0.5, inner_baseline, gw)
        })
        .collect();

    CharOverlapLayout {
        box_size_px,
        inner_font_size_px,
        border_type: overlap.border_type,
        glyphs,
    }
}

/// Emit concrete `PaintCommand`s for `CharOverlap` (optional enclosing border shape + centered
/// overlapped character runs).
#[allow(clippy::too_many_arguments)]
pub fn emit_char_overlap_commands(
    layout: &CharOverlapLayout,
    origin_x: f64,
    baseline_y: f64,
    base_font_size_px: f64,
    font_family: &str,
    bold: bool,
    italic: bool,
    color: PaintColor,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::with_capacity(layout.glyphs.len() + 1);
    let s = layout.box_size_px;
    let cx = origin_x + s * 0.5;
    let box_top = baseline_y - base_font_size_px * 0.85;
    let cy = box_top + s * 0.5;
    let r = s * 0.48;
    let stroke = StrokeStyle::solid((base_font_size_px * 0.06).clamp(0.6, 2.0));

    match layout.border_type {
        CharOverlapBorder::None => {}
        CharOverlapBorder::Circle => {
            cmds.push(PaintCommand::DrawEllipse {
                cx,
                cy,
                rx: r,
                ry: r,
                fill: None,
                stroke: Some((stroke, color)),
            });
        }
        CharOverlapBorder::Square => {
            cmds.push(PaintCommand::StrokeRect {
                rect: RectPx {
                    x: cx - r,
                    y: cy - r,
                    width: r * 2.0,
                    height: r * 2.0,
                },
                stroke,
                color,
            });
        }
        CharOverlapBorder::Triangle => {
            let pts = regular_polygon_points(cx, cy, r, 3, -FRAC_PI_2);
            cmds.push(PaintCommand::StrokePath {
                path: VectorPath::from_polygon(&pts, true),
                stroke,
                color,
            });
        }
        CharOverlapBorder::InverseTriangle => {
            let pts = regular_polygon_points(cx, cy, r, 3, FRAC_PI_2);
            cmds.push(PaintCommand::StrokePath {
                path: VectorPath::from_polygon(&pts, true),
                stroke,
                color,
            });
        }
        CharOverlapBorder::Diamond => {
            let pts = [(cx, cy - r), (cx + r, cy), (cx, cy + r), (cx - r, cy)];
            cmds.push(PaintCommand::StrokePath {
                path: VectorPath::from_polygon(&pts, true),
                stroke,
                color,
            });
        }
        CharOverlapBorder::Pentagon => {
            let pts = regular_polygon_points(cx, cy, r, 5, -FRAC_PI_2);
            cmds.push(PaintCommand::StrokePath {
                path: VectorPath::from_polygon(&pts, true),
                stroke,
                color,
            });
        }
        CharOverlapBorder::Hexagon => {
            let pts = regular_polygon_points(cx, cy, r, 6, -FRAC_PI_2);
            cmds.push(PaintCommand::StrokePath {
                path: VectorPath::from_polygon(&pts, true),
                stroke,
                color,
            });
        }
    }

    for &(ch, gx, gy, gw) in &layout.glyphs {
        cmds.push(PaintCommand::DrawText {
            x: gx,
            y: gy,
            text: ch.to_string(),
            font_family: font_family.to_string(),
            font_resource_id: None,
            font_size_px: layout.inner_font_size_px,
            bold,
            italic,
            color,
            width_px: gw,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        });
    }

    cmds
}

fn regular_polygon_points(
    cx: f64,
    cy: f64,
    radius: f64,
    sides: usize,
    start_angle: f64,
) -> Vec<(f64, f64)> {
    (0..sides)
        .map(|i| {
            let a = start_angle + TAU * (i as f64) / (sides as f64);
            (cx + radius * a.cos(), cy + radius * a.sin())
        })
        .collect()
}
