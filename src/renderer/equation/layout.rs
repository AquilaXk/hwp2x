//! Math-axis box layout engine for Hancom Equation Script v6.0.
//!
//! Preserves exact baseline and sizing metrics for existing constructs while adding full
//! support for binomials, pre-scripts (`LSUB`/`LSUP`), `EQALIGN`, `CMATRIX`, aligned piles,
//! `REL`/`BUILDREL`/`OVERSET`/`UNDERSET`, `LADDER`/`SLADDER`, hexagonal `BENZENE` rings,
//! `COLOR`, `SCALE`, `PHANTOM`, `SPACE`, all 8 font styles, and all 16+ decorations.

use crate::model::BorderLineKind;
use crate::paint::{PaintOp, PathCmd};
use crate::renderer::equation::parser::{is_integral_node, parse_equation};
use crate::renderer::equation::render::{draw_delimiter, draw_horizontal_brace, offset_ops};
use crate::renderer::equation::symbols::apply_math_alphabet;
use crate::renderer::equation::{
    BenzeneStyle, ChemRingStyle, EqDecoration, EqFontStyle, EqLayoutBox, EqNode, ExtArrowDir,
    MatrixColAlign, MatrixKind, PhantomKind, PileAlign,
};
use crate::units::ColorRef;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_3, TAU};

const MATH_FONT_SERIF: &str = "'STIX Two Math', 'Cambria Math', 'Noto Serif KR', serif";
const MATH_FONT_SANS: &str = "'Noto Sans', 'Liberation Sans', 'Noto Sans KR', sans-serif";
const MATH_FONT_MONO: &str = "'DejaVu Sans Mono', 'Noto Sans Mono', monospace";

/// Lay out a parsed Hancom equation into positioned `PaintOp`s relative to `(0, 0)`.
pub fn layout_equation(script: &str, font_size_px: f64, color: ColorRef) -> EqLayoutBox {
    let ast = parse_equation(script);
    layout_node(&ast, font_size_px, color, EqFontStyle::Default)
}

/// Lay out a single [`EqNode`] with explicit font size, color, and active [`EqFontStyle`].
pub fn layout_node(
    node: &EqNode,
    font_size: f64,
    color: ColorRef,
    style: EqFontStyle,
) -> EqLayoutBox {
    layout_node_at_level(node, font_size, color, style, 0)
}

fn script_font_size(font_size: f64, level: u8) -> f64 {
    let factor = if level == 0 { 0.68 } else { 0.55 / 0.68 };
    (font_size * factor).max(7.0)
}

fn is_word_limit_op(node: &EqNode) -> bool {
    match node {
        EqNode::Symbol(s) => matches!(
            s.as_str(),
            "lim" | "Lim" | "lim sup" | "lim inf" | "max" | "min" | "sup" | "inf" | "det" | "gcd"
        ),
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. } => is_word_limit_op(body),
        _ => false,
    }
}

fn font_family_for_style(style: EqFontStyle) -> &'static str {
    match style {
        EqFontStyle::SansSerif => MATH_FONT_SANS,
        EqFontStyle::Monospace => MATH_FONT_MONO,
        _ => MATH_FONT_SERIF,
    }
}

fn layout_node_at_level(
    node: &EqNode,
    font_size: f64,
    color: ColorRef,
    style: EqFontStyle,
    script_level: u8,
) -> EqLayoutBox {
    match node {
        EqNode::Symbol(s) => {
            let rendered = apply_math_alphabet(s, style);
            let w = (rendered.chars().count() as f64 * font_size * 0.62 + 2.0).max(4.0);
            let h = font_size * 1.25;
            let base = font_size * 0.95;
            let bold = style == EqFontStyle::Bold;
            let italic = match style {
                EqFontStyle::Italic => true,
                EqFontStyle::Roman
                | EqFontStyle::Bold
                | EqFontStyle::SansSerif
                | EqFontStyle::Monospace
                | EqFontStyle::Blackboard
                | EqFontStyle::Calligraphic
                | EqFontStyle::Fraktur => false,
                EqFontStyle::Default => {
                    rendered.len() == 1 && rendered.chars().all(|c| c.is_ascii_alphabetic())
                }
            };
            let op = PaintOp::TextRun {
                x: 1.0,
                y: base,
                text: rendered,
                font_family: font_family_for_style(style).to_string(),
                font_size_px: font_size,
                bold,
                italic,
                underline: false,
                strikeout: false,
                color,
                width_px: w,
            };
            EqLayoutBox {
                width: w,
                height: h,
                baseline: base,
                ops: vec![op],
            }
        }
        EqNode::Text(s) => {
            let w = (s.chars().count() as f64 * font_size * 0.58 + 2.0).max(4.0);
            let h = font_size * 1.25;
            let base = font_size * 0.95;
            let op = PaintOp::TextRun {
                x: 1.0,
                y: base,
                text: s.clone(),
                font_family: font_family_for_style(style).to_string(),
                font_size_px: font_size,
                bold: style == EqFontStyle::Bold,
                italic: false,
                underline: false,
                strikeout: false,
                color,
                width_px: w,
            };
            EqLayoutBox {
                width: w,
                height: h,
                baseline: base,
                ops: vec![op],
            }
        }
        EqNode::Space { em } => EqLayoutBox {
            width: (*em * font_size).max(0.0),
            height: font_size * 1.25,
            baseline: font_size * 0.95,
            ops: Vec::new(),
        },
        EqNode::Styled {
            style: next_style,
            body,
        } => layout_node_at_level(body, font_size, color, *next_style, script_level),
        EqNode::Colored {
            color: next_color,
            body,
        } => layout_node_at_level(body, font_size, *next_color, style, script_level),
        EqNode::Scaled { scale, body } => {
            let next_sz = (font_size * *scale).clamp(5.0, 200.0);
            layout_node_at_level(body, next_sz, color, style, script_level)
        }
        EqNode::Phantom { kind, body } => {
            let inner = layout_node_at_level(body, font_size, color, style, script_level);
            match kind {
                PhantomKind::Full => EqLayoutBox {
                    width: inner.width,
                    height: inner.height,
                    baseline: inner.baseline,
                    ops: Vec::new(),
                },
                PhantomKind::Horizontal => EqLayoutBox {
                    width: inner.width,
                    height: 0.0,
                    baseline: 0.0,
                    ops: Vec::new(),
                },
                PhantomKind::Vertical => EqLayoutBox {
                    width: 0.0,
                    height: inner.height,
                    baseline: inner.baseline,
                    ops: Vec::new(),
                },
            }
        }
        EqNode::Row(children) => {
            let boxes: Vec<EqLayoutBox> = children
                .iter()
                .map(|c| layout_node_at_level(c, font_size, color, style, script_level))
                .collect();
            let max_above = boxes
                .iter()
                .map(|b| b.baseline)
                .fold(font_size * 0.95, f64::max);
            let max_below = boxes
                .iter()
                .map(|b| b.height - b.baseline)
                .fold(font_size * 0.3, f64::max);
            let mut ops = Vec::new();
            let mut x = 0.0;
            for b in boxes {
                let dy = max_above - b.baseline;
                offset_ops(&mut ops, &b.ops, x, dy);
                x += b.width + 2.0;
            }
            EqLayoutBox {
                width: x.max(4.0),
                height: max_above + max_below,
                baseline: max_above,
                ops,
            }
        }
        EqNode::Frac(num, den) => {
            let sub_sz = (font_size * 0.85).max(8.0);
            let nb = layout_node_at_level(num, sub_sz, color, style, script_level);
            let db = layout_node_at_level(den, sub_sz, color, style, script_level);
            let w = nb.width.max(db.width) + 8.0;
            let bar_y = nb.height + 3.0;
            let h = bar_y + 3.0 + db.height;
            let mut ops = Vec::new();
            offset_ops(&mut ops, &nb.ops, (w - nb.width) / 2.0, 0.0);
            ops.push(PaintOp::StrokeLine {
                x1: 2.0,
                y1: bar_y,
                x2: w - 2.0,
                y2: bar_y,
                width: 1.0,
                color,
                style: BorderLineKind::Solid,
            });
            offset_ops(&mut ops, &db.ops, (w - db.width) / 2.0, bar_y + 3.0);
            EqLayoutBox {
                width: w,
                height: h,
                baseline: bar_y + font_size * 0.35,
                ops,
            }
        }
        EqNode::Atop(top, bot) => {
            let sub_sz = (font_size * 0.85).max(8.0);
            let tb = layout_node_at_level(top, sub_sz, color, style, script_level);
            let bb = layout_node_at_level(bot, sub_sz, color, style, script_level);
            let w = tb.width.max(bb.width) + 6.0;
            let mid_y = tb.height + 2.0;
            let h = mid_y + 2.0 + bb.height;
            let mut ops = Vec::new();
            offset_ops(&mut ops, &tb.ops, (w - tb.width) / 2.0, 0.0);
            offset_ops(&mut ops, &bb.ops, (w - bb.width) / 2.0, mid_y + 2.0);
            EqLayoutBox {
                width: w,
                height: h,
                baseline: mid_y + font_size * 0.35,
                ops,
            }
        }
        EqNode::Binom(top, bot) => {
            let inner = EqNode::Atop(top.clone(), bot.clone());
            let delim = EqNode::Delimited {
                left: "(".to_string(),
                right: ")".to_string(),
                body: Box::new(inner),
            };
            layout_node_at_level(&delim, font_size, color, style, script_level)
        }
        EqNode::Sqrt(inner) => {
            let ib = layout_node_at_level(inner, font_size, color, style, script_level);
            let rad_w = font_size * 0.65;
            let w = rad_w + ib.width + 4.0;
            let h = ib.height + 4.0;
            let mut ops = Vec::new();
            ops.push(PaintOp::StrokeLine {
                x1: 1.0,
                y1: h * 0.55,
                x2: rad_w * 0.45,
                y2: h - 2.0,
                width: 1.1,
                color,
                style: BorderLineKind::Solid,
            });
            ops.push(PaintOp::StrokeLine {
                x1: rad_w * 0.45,
                y1: h - 2.0,
                x2: rad_w,
                y2: 2.0,
                width: 1.1,
                color,
                style: BorderLineKind::Solid,
            });
            ops.push(PaintOp::StrokeLine {
                x1: rad_w,
                y1: 2.0,
                x2: w - 1.0,
                y2: 2.0,
                width: 1.0,
                color,
                style: BorderLineKind::Solid,
            });
            offset_ops(&mut ops, &ib.ops, rad_w + 2.0, 4.0);
            EqLayoutBox {
                width: w,
                height: h,
                baseline: ib.baseline + 4.0,
                ops,
            }
        }
        EqNode::Root(deg, body) => {
            let db = layout_node_at_level(
                deg,
                (font_size * 0.6).max(7.0),
                color,
                style,
                script_level.saturating_add(1),
            );
            let sb = layout_node_at_level(
                &EqNode::Sqrt(body.clone()),
                font_size,
                color,
                style,
                script_level,
            );
            let mut ops = Vec::new();
            offset_ops(&mut ops, &db.ops, 0.0, 0.0);
            offset_ops(&mut ops, &sb.ops, db.width * 0.6, 0.0);
            EqLayoutBox {
                width: db.width * 0.6 + sb.width,
                height: sb.height,
                baseline: sb.baseline,
                ops,
            }
        }
        EqNode::SubSup { base, sub, sup } => {
            let is_int = is_integral_node(base);
            let base_sz = if is_int { font_size * 1.35 } else { font_size };
            let bb = layout_node_at_level(base, base_sz, color, style, script_level);
            let script_sz = script_font_size(font_size, script_level);
            let next_lvl = script_level.saturating_add(1);
            let sub_b = sub
                .as_ref()
                .map(|n| layout_node_at_level(n, script_sz, color, style, next_lvl));
            let sup_b = sup
                .as_ref()
                .map(|n| layout_node_at_level(n, script_sz, color, style, next_lvl));
            let slant_dx = if is_int { font_size * 0.14 } else { 0.0 };
            let sup_w = sup_b.as_ref().map(|b| b.width + slant_dx).unwrap_or(0.0);
            let sub_w = sub_b.as_ref().map(|b| b.width).unwrap_or(0.0);
            let extra_w = sub_w.max(sup_w);
            let top_pad = sup_b.as_ref().map(|b| b.height * 0.45).unwrap_or(0.0);
            let bot_pad = sub_b.as_ref().map(|b| b.height * 0.45).unwrap_or(0.0);
            let mut ops = Vec::new();
            offset_ops(&mut ops, &bb.ops, 0.0, top_pad);
            if let Some(sb) = sup_b {
                offset_ops(&mut ops, &sb.ops, bb.width + slant_dx, 0.0);
            }
            if let Some(sb) = sub_b {
                offset_ops(
                    &mut ops,
                    &sb.ops,
                    bb.width,
                    top_pad + bb.height - sb.height * 0.55,
                );
            }
            EqLayoutBox {
                width: bb.width + extra_w,
                height: top_pad + bb.height + bot_pad,
                baseline: top_pad + bb.baseline,
                ops,
            }
        }
        EqNode::PreScript { base, lsub, lsup } => {
            let bb = layout_node_at_level(base, font_size, color, style, script_level);
            let script_sz = script_font_size(font_size, script_level);
            let next_lvl = script_level.saturating_add(1);
            let sub_b = lsub
                .as_ref()
                .map(|n| layout_node_at_level(n, script_sz, color, style, next_lvl));
            let sup_b = lsup
                .as_ref()
                .map(|n| layout_node_at_level(n, script_sz, color, style, next_lvl));
            let pre_w = sub_b
                .as_ref()
                .map(|b| b.width)
                .unwrap_or(0.0)
                .max(sup_b.as_ref().map(|b| b.width).unwrap_or(0.0));
            let top_pad = sup_b.as_ref().map(|b| b.height * 0.45).unwrap_or(0.0);
            let bot_pad = sub_b.as_ref().map(|b| b.height * 0.45).unwrap_or(0.0);
            let mut ops = Vec::new();
            // Right-align pre-scripts against the left edge of `base`.
            if let Some(sb) = sup_b {
                offset_ops(&mut ops, &sb.ops, pre_w - sb.width, 0.0);
            }
            if let Some(sb) = sub_b {
                offset_ops(
                    &mut ops,
                    &sb.ops,
                    pre_w - sb.width,
                    top_pad + bb.height - sb.height * 0.55,
                );
            }
            offset_ops(&mut ops, &bb.ops, pre_w, top_pad);
            EqLayoutBox {
                width: pre_w + bb.width,
                height: top_pad + bb.height + bot_pad,
                baseline: top_pad + bb.baseline,
                ops,
            }
        }
        EqNode::Limits { op, from, to } => {
            let is_word = is_word_limit_op(op);
            let op_sz = if is_word { font_size } else { font_size * 1.3 };
            let op_style = if is_word { EqFontStyle::Roman } else { style };
            let op_b = layout_node_at_level(op, op_sz, color, op_style, script_level);
            let lim_sz = (font_size * 0.65).max(7.0);
            let next_lvl = script_level.saturating_add(1);
            let to_b = to
                .as_ref()
                .map(|n| layout_node_at_level(n, lim_sz, color, style, next_lvl));
            let from_b = from
                .as_ref()
                .map(|n| layout_node_at_level(n, lim_sz, color, style, next_lvl));

            let w = op_b
                .width
                .max(to_b.as_ref().map(|b| b.width).unwrap_or(0.0))
                .max(from_b.as_ref().map(|b| b.width).unwrap_or(0.0))
                + 2.0;

            let mut ops = Vec::new();
            let mut y = 0.0;
            if let Some(tb) = &to_b {
                offset_ops(&mut ops, &tb.ops, (w - tb.width) / 2.0, y);
                y += tb.height + 1.5;
            }
            let op_y = y;
            offset_ops(&mut ops, &op_b.ops, (w - op_b.width) / 2.0, op_y);
            y += op_b.height;
            if let Some(fb) = &from_b {
                y += 1.5;
                offset_ops(&mut ops, &fb.ops, (w - fb.width) / 2.0, y);
                y += fb.height;
            }

            EqLayoutBox {
                width: w,
                height: y.max(font_size),
                baseline: op_y + op_b.baseline,
                ops,
            }
        }
        EqNode::Rel { op, over, under } => {
            let op_b = layout_node_at_level(op, font_size, color, style, script_level);
            let ann_sz = (font_size * 0.65).max(7.0);
            let next_lvl = script_level.saturating_add(1);
            let over_b = over
                .as_ref()
                .map(|n| layout_node_at_level(n, ann_sz, color, style, next_lvl));
            let under_b = under
                .as_ref()
                .map(|n| layout_node_at_level(n, ann_sz, color, style, next_lvl));

            let w = op_b
                .width
                .max(over_b.as_ref().map(|b| b.width).unwrap_or(0.0))
                .max(under_b.as_ref().map(|b| b.width).unwrap_or(0.0))
                + 4.0;

            let mut ops = Vec::new();
            let mut y = 0.0;
            if let Some(ob) = &over_b {
                offset_ops(&mut ops, &ob.ops, (w - ob.width) / 2.0, y);
                y += ob.height + 1.5;
            }
            let op_y = y;
            // Extend horizontal arrows dynamically when annotations are wider than the arrow glyph.
            let is_rarrow = matches!(op.as_ref(), EqNode::Symbol(s) if s == "→" || s == "⟶");
            let is_larrow = matches!(op.as_ref(), EqNode::Symbol(s) if s == "←" || s == "⟵");
            let is_lrarrow = matches!(op.as_ref(), EqNode::Symbol(s) if s == "↔" || s == "⟷");
            if (is_rarrow || is_larrow || is_lrarrow) && w > op_b.width + 6.0 {
                let axis_y = op_y + op_b.baseline - font_size * 0.30;
                let sw = (font_size * 0.075).clamp(1.0, 1.8);
                let head = (font_size * 0.25).clamp(3.0, 6.0);
                ops.push(PaintOp::StrokeLine {
                    x1: 2.0,
                    y1: axis_y,
                    x2: w - 2.0,
                    y2: axis_y,
                    width: sw,
                    color,
                    style: BorderLineKind::Solid,
                });
                if is_rarrow || is_lrarrow {
                    ops.push(PaintOp::StrokePath {
                        cmds: vec![
                            PathCmd::MoveTo {
                                x: w - 2.0 - head,
                                y: axis_y - head * 0.65,
                            },
                            PathCmd::LineTo {
                                x: w - 2.0,
                                y: axis_y,
                            },
                            PathCmd::LineTo {
                                x: w - 2.0 - head,
                                y: axis_y + head * 0.65,
                            },
                        ],
                        width: sw,
                        color,
                    });
                }
                if is_larrow || is_lrarrow {
                    ops.push(PaintOp::StrokePath {
                        cmds: vec![
                            PathCmd::MoveTo {
                                x: 2.0 + head,
                                y: axis_y - head * 0.65,
                            },
                            PathCmd::LineTo { x: 2.0, y: axis_y },
                            PathCmd::LineTo {
                                x: 2.0 + head,
                                y: axis_y + head * 0.65,
                            },
                        ],
                        width: sw,
                        color,
                    });
                }
            } else {
                offset_ops(&mut ops, &op_b.ops, (w - op_b.width) / 2.0, op_y);
            }
            y += op_b.height;
            if let Some(ub) = &under_b {
                y += 1.5;
                offset_ops(&mut ops, &ub.ops, (w - ub.width) / 2.0, y);
                y += ub.height;
            }

            EqLayoutBox {
                width: w,
                height: y.max(font_size),
                baseline: op_y + op_b.baseline,
                ops,
            }
        }
        EqNode::BraceAnnotation {
            over,
            body,
            annotation,
        } => layout_brace_annotation(
            *over,
            body,
            annotation.as_deref(),
            font_size,
            color,
            style,
            script_level,
        ),
        EqNode::ExtArrow { dir, over, under } => layout_ext_arrow(
            *dir,
            over.as_deref(),
            under.as_deref(),
            font_size,
            color,
            style,
            script_level,
        ),
        EqNode::Delimited { left, right, body } => {
            let bb = layout_node_at_level(body, font_size, color, style, script_level);
            let h = (bb.height + 4.0).max(font_size * 1.3);
            let (lw, l_ops) = draw_delimiter(left, 0.0, 0.0, h, color);
            let body_x = lw + if lw > 0.0 { 2.0 } else { 0.0 };
            let right_x = body_x
                + bb.width
                + if right != "." && !right.is_empty() {
                    2.0
                } else {
                    0.0
                };
            let (rw, r_ops) = draw_delimiter(right, right_x, 0.0, h, color);
            let mut ops = Vec::new();
            ops.extend(l_ops);
            offset_ops(&mut ops, &bb.ops, body_x, (h - bb.height) / 2.0);
            ops.extend(r_ops);
            EqLayoutBox {
                width: (right_x + rw).max(6.0),
                height: h,
                baseline: (h - bb.height) / 2.0 + bb.baseline,
                ops,
            }
        }
        EqNode::Matrix {
            kind,
            rows,
            col_aligns,
            row_tags,
        } => {
            let cell_boxes: Vec<Vec<EqLayoutBox>> = rows
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|c| {
                            layout_node_at_level(c, font_size * 0.9, color, style, script_level)
                        })
                        .collect()
                })
                .collect();
            let ncols = cell_boxes.iter().map(Vec::len).max().unwrap_or(0);
            let mut col_w = vec![0.0f64; ncols];
            let mut row_h = Vec::with_capacity(cell_boxes.len());
            for r in &cell_boxes {
                let mut mh = font_size;
                for (ci, b) in r.iter().enumerate() {
                    col_w[ci] = col_w[ci].max(b.width);
                    mh = mh.max(b.height);
                }
                row_h.push(mh);
            }

            // Resolve equation numbers / tags for EqAlignNumbered or rows carrying explicit TAG/EQNO.
            let mut resolved_tags: Vec<Option<EqLayoutBox>> = Vec::with_capacity(cell_boxes.len());
            let mut auto_num = 1usize;
            let mut max_tag_w = 0.0f64;
            let tag_sz = (font_size * 0.85).max(8.0);
            for (ri, rh) in row_h.iter_mut().enumerate() {
                let explicit = row_tags.get(ri).and_then(|t| t.as_deref());
                let tag_text: Option<String> = match explicit {
                    Some("") => None, // suppressed via \notag / \nonumber
                    Some(t) => Some(t.to_string()),
                    None if *kind == MatrixKind::EqAlignNumbered => {
                        let s = format!("({auto_num})");
                        auto_num += 1;
                        Some(s)
                    }
                    None => None,
                };
                if let Some(txt) = tag_text {
                    let tb = layout_node_at_level(
                        &EqNode::Text(txt),
                        tag_sz,
                        color,
                        EqFontStyle::Roman,
                        script_level,
                    );
                    max_tag_w = max_tag_w.max(tb.width);
                    *rh = rh.max(tb.height);
                    resolved_tags.push(Some(tb));
                } else {
                    resolved_tags.push(None);
                }
            }

            let col_gap = match kind {
                MatrixKind::Cases => 10.0,
                MatrixKind::EqAlign | MatrixKind::EqAlignNumbered => 4.0,
                _ => 8.0,
            };
            let inner_w: f64 =
                col_w.iter().sum::<f64>() + (ncols.saturating_sub(1) as f64) * col_gap;
            let total_h: f64 = (row_h.iter().sum::<f64>()
                + (row_h.len().saturating_sub(1) as f64) * 4.0)
                .max(font_size * 1.25);

            let (left_sym, right_sym) = match kind {
                MatrixKind::Plain | MatrixKind::EqAlign | MatrixKind::EqAlignNumbered => (".", "."),
                MatrixKind::Paren => ("(", ")"),
                MatrixKind::Bracket => ("[", "]"),
                MatrixKind::Brace => ("{", "}"),
                MatrixKind::Det => ("|", "|"),
                MatrixKind::Cases => ("{", "."),
            };
            let (lw, l_ops) = draw_delimiter(left_sym, 0.0, 0.0, total_h, color);
            let inner_x0 = lw + if lw > 0.0 { 3.0 } else { 0.0 };
            let right_x = inner_x0 + inner_w + if right_sym != "." { 3.0 } else { 0.0 };
            let (rw, r_ops) = draw_delimiter(right_sym, right_x, 0.0, total_h, color);

            let tag_gap = if max_tag_w > 0.0 {
                (font_size * 1.1).max(14.0)
            } else {
                0.0
            };
            let tag_col_x = right_x + rw + tag_gap;

            let mut ops = Vec::new();
            ops.extend(l_ops);
            let mut y = 0.0;
            for (ri, r) in cell_boxes.iter().enumerate() {
                let mut x = inner_x0;
                for (ci, b) in r.iter().enumerate() {
                    let cx = if let Some(&align) = col_aligns.get(ci) {
                        match align {
                            MatrixColAlign::Left => x,
                            MatrixColAlign::Center => x + (col_w[ci] - b.width) / 2.0,
                            MatrixColAlign::Right => x + (col_w[ci] - b.width),
                        }
                    } else {
                        match kind {
                            MatrixKind::Cases => x,
                            // EQALIGN: right-align even columns (LHS), left-align odd columns (RHS)
                            MatrixKind::EqAlign | MatrixKind::EqAlignNumbered => {
                                if ci % 2 == 0 {
                                    x + (col_w[ci] - b.width)
                                } else {
                                    x
                                }
                            }
                            _ => x + (col_w[ci] - b.width) / 2.0,
                        }
                    };
                    let cy = y + (row_h[ri] - b.height) / 2.0;
                    offset_ops(&mut ops, &b.ops, cx, cy);
                    x += col_w[ci] + col_gap;
                }
                if let Some(Some(tb)) = resolved_tags.get(ri) {
                    let tx = tag_col_x + (max_tag_w - tb.width);
                    let ty = y + (row_h[ri] - tb.height) / 2.0;
                    offset_ops(&mut ops, &tb.ops, tx, ty);
                }
                y += row_h[ri] + 4.0;
            }
            ops.extend(r_ops);

            let final_w = if max_tag_w > 0.0 {
                tag_col_x + max_tag_w
            } else {
                right_x + rw
            };

            EqLayoutBox {
                width: final_w.max(12.0),
                height: total_h,
                baseline: total_h / 2.0 + font_size * 0.3,
                ops,
            }
        }
        EqNode::Pile(items) => layout_pile(
            items,
            PileAlign::Center,
            font_size,
            color,
            style,
            script_level,
        ),
        EqNode::AlignedPile { align, items } => {
            layout_pile(items, *align, font_size, color, style, script_level)
        }
        EqNode::LongDiv(divisor, dividend) => {
            let dv = layout_node_at_level(divisor, font_size, color, style, script_level);
            let dd = layout_node_at_level(dividend, font_size, color, style, script_level);
            let top_pad = 4.0;
            let bar_y = 2.0;
            let bracket_w = (font_size * 0.45).clamp(6.0, 10.0);
            let body_h = dv.height.max(dd.height);
            let total_h = top_pad + body_h;
            let bracket_x = dv.width + 2.0;
            let dd_x = bracket_x + bracket_w + 2.0;
            let total_w = dd_x + dd.width + 2.0;

            let mut ops = Vec::new();
            offset_ops(&mut ops, &dv.ops, 0.0, top_pad + (body_h - dv.height) / 2.0);
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: bracket_x + 1.0,
                        y: total_h - 1.0,
                    },
                    PathCmd::QuadTo {
                        x1: bracket_x + bracket_w,
                        y1: top_pad + body_h * 0.5,
                        x: bracket_x + bracket_w * 0.55,
                        y: bar_y,
                    },
                    PathCmd::LineTo {
                        x: total_w - 1.0,
                        y: bar_y,
                    },
                ],
                width: 1.1,
                color,
            });
            offset_ops(
                &mut ops,
                &dd.ops,
                dd_x,
                top_pad + (body_h - dd.height) / 2.0,
            );
            EqLayoutBox {
                width: total_w,
                height: total_h,
                baseline: top_pad + (body_h - dd.height) / 2.0 + dd.baseline,
                ops,
            }
        }
        EqNode::Ladder { synthetic, rows } => {
            layout_ladder(*synthetic, rows, font_size, color, style, script_level)
        }
        EqNode::Benzene {
            style: ring_style,
            substituents,
        } => layout_benzene(
            *ring_style,
            substituents,
            font_size,
            color,
            style,
            script_level,
        ),
        EqNode::ChemRing {
            sides,
            style: ring_style,
            substituents,
        } => layout_chem_ring(
            *sides,
            *ring_style,
            substituents,
            font_size,
            color,
            style,
            script_level,
        ),
        EqNode::Decorated { kind, body } => {
            layout_decorated(*kind, body, font_size, color, style, script_level)
        }
    }
}

fn layout_pile(
    items: &[EqNode],
    align: PileAlign,
    font_size: f64,
    color: ColorRef,
    style: EqFontStyle,
    script_level: u8,
) -> EqLayoutBox {
    let boxes: Vec<EqLayoutBox> = items
        .iter()
        .map(|c| layout_node_at_level(c, font_size * 0.9, color, style, script_level))
        .collect();
    let w = boxes.iter().map(|b| b.width).fold(0.0f64, f64::max);
    let mut y = 0.0;
    let mut ops = Vec::new();
    for b in boxes {
        let dx = match align {
            PileAlign::Left => 0.0,
            PileAlign::Center => (w - b.width) / 2.0,
            PileAlign::Right => w - b.width,
        };
        offset_ops(&mut ops, &b.ops, dx, y);
        y += b.height + 3.0;
    }
    EqLayoutBox {
        width: w.max(8.0),
        height: y.max(font_size),
        baseline: y / 2.0 + font_size * 0.3,
        ops,
    }
}

fn layout_ladder(
    synthetic: bool,
    rows: &[Vec<EqNode>],
    font_size: f64,
    color: ColorRef,
    style: EqFontStyle,
    script_level: u8,
) -> EqLayoutBox {
    let cell_sz = (font_size * 0.9).max(8.0);
    let cell_boxes: Vec<Vec<EqLayoutBox>> = rows
        .iter()
        .map(|r| {
            r.iter()
                .map(|c| layout_node_at_level(c, cell_sz, color, style, script_level))
                .collect()
        })
        .collect();
    let ncols = cell_boxes.iter().map(Vec::len).max().unwrap_or(0);
    if cell_boxes.is_empty() || ncols == 0 {
        return EqLayoutBox {
            width: font_size,
            height: font_size * 1.25,
            baseline: font_size * 0.95,
            ops: Vec::new(),
        };
    }

    let mut col_w = vec![0.0f64; ncols];
    let mut row_h = Vec::with_capacity(cell_boxes.len());
    for r in &cell_boxes {
        let mut mh = cell_sz * 1.1;
        for (ci, b) in r.iter().enumerate() {
            col_w[ci] = col_w[ci].max(b.width);
            mh = mh.max(b.height);
        }
        row_h.push(mh);
    }

    let col_gap = 8.0;
    let row_gap = 5.0;
    let sw = (font_size * 0.07).clamp(1.0, 1.6);
    let total_w = col_w.iter().sum::<f64>() + (ncols.saturating_sub(1) as f64) * col_gap + 6.0;
    let mut ops = Vec::new();
    let mut y = 2.0;

    let bar_x = if ncols >= 2 {
        col_w[0] + col_gap * 0.5
    } else {
        4.0
    };

    for (ri, r) in cell_boxes.iter().enumerate() {
        let mut x = 2.0;
        for (ci, b) in r.iter().enumerate() {
            let cx = x + (col_w[ci] - b.width) / 2.0;
            let cy = y + (row_h[ri] - b.height) / 2.0;
            offset_ops(&mut ops, &b.ops, cx, cy);
            x += col_w[ci] + col_gap;
        }
        let row_bot = y + row_h[ri] + 2.0;
        let is_last = ri + 1 == cell_boxes.len();
        if synthetic {
            // Synthetic division: vertical bar right of divisor on first rows + horizontal rule above last row
            if !is_last && ncols >= 2 {
                ops.push(PaintOp::StrokeLine {
                    x1: bar_x,
                    y1: y - 1.0,
                    x2: bar_x,
                    y2: row_bot,
                    width: sw,
                    color,
                    style: BorderLineKind::Solid,
                });
            }
            if ri + 2 == cell_boxes.len() {
                ops.push(PaintOp::StrokeLine {
                    x1: bar_x,
                    y1: row_bot,
                    x2: total_w - 2.0,
                    y2: row_bot,
                    width: sw,
                    color,
                    style: BorderLineKind::Solid,
                });
            }
        } else if !is_last {
            // Division ladder: L-shaped bracket around each step (vertical divider + bottom horizontal rule)
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: bar_x,
                        y: y - 1.0,
                    },
                    PathCmd::LineTo {
                        x: bar_x,
                        y: row_bot,
                    },
                    PathCmd::LineTo {
                        x: total_w - 2.0,
                        y: row_bot,
                    },
                ],
                width: sw,
                color,
            });
        }
        y += row_h[ri] + row_gap;
    }

    let total_h = (y + 2.0).max(font_size * 1.4);
    EqLayoutBox {
        width: total_w.max(16.0),
        height: total_h,
        baseline: total_h * 0.5 + font_size * 0.3,
        ops,
    }
}

fn layout_benzene(
    ring_style: BenzeneStyle,
    substituents: &[(u8, EqNode)],
    font_size: f64,
    color: ColorRef,
    style: EqFontStyle,
    script_level: u8,
) -> EqLayoutBox {
    let radius = (font_size * 1.15).max(12.0);
    let sw = (font_size * 0.075).clamp(1.0, 1.8);
    let sub_sz = (font_size * 0.72).max(7.5);
    let next_lvl = script_level.saturating_add(1);

    // Pre-layout substituents and measure margin needed around the hexagon.
    let mut laid_subs: Vec<(u8, EqLayoutBox)> = Vec::with_capacity(substituents.len());
    let mut pad_left = 4.0f64;
    let mut pad_right = 4.0f64;
    let mut pad_top = 4.0f64;
    let mut pad_bot = 4.0f64;
    let bond_len = (radius * 0.42).max(5.0);

    for (pos, node) in substituents {
        let bx = layout_node_at_level(node, sub_sz, color, style, next_lvl);
        match pos {
            1 => pad_top = pad_top.max(bond_len + bx.height + 2.0),
            2 | 3 => pad_right = pad_right.max(bond_len + bx.width + 2.0),
            4 => pad_bot = pad_bot.max(bond_len + bx.height + 2.0),
            5 | 6 => pad_left = pad_left.max(bond_len + bx.width + 2.0),
            _ => {}
        }
        laid_subs.push((*pos, bx));
    }

    let hex_half_w = radius * (FRAC_PI_3).sin();
    let cx = pad_left + hex_half_w;
    let cy = pad_top + radius;
    let total_w = pad_left + hex_half_w * 2.0 + pad_right;
    let total_h = pad_top + radius * 2.0 + pad_bot;

    // 6 vertices clockwise starting at top (12 o'clock = -pi/2)
    let mut verts = [(0.0, 0.0); 6];
    for (i, slot) in verts.iter_mut().enumerate() {
        let angle = -std::f64::consts::FRAC_PI_2 + (i as f64) * FRAC_PI_3;
        *slot = (cx + radius * angle.cos(), cy + radius * angle.sin());
    }

    let mut ops = Vec::new();
    // Outer hexagon ring
    let mut hex_cmds = Vec::with_capacity(7);
    hex_cmds.push(PathCmd::MoveTo {
        x: verts[0].0,
        y: verts[0].1,
    });
    for &(vx, vy) in &verts[1..] {
        hex_cmds.push(PathCmd::LineTo { x: vx, y: vy });
    }
    hex_cmds.push(PathCmd::Close);
    ops.push(PaintOp::StrokePath {
        cmds: hex_cmds,
        width: sw,
        color,
    });

    match ring_style {
        BenzeneStyle::AlternatingBonds => {
            // Three alternating inner double bonds along edges (0-1), (2-3), (4-5)
            let inset = 0.78;
            for edge in [0usize, 2, 4] {
                let (x0, y0) = verts[edge];
                let (x1, y1) = verts[(edge + 1) % 6];
                let ix0 = cx + (x0 - cx) * inset;
                let iy0 = cy + (y0 - cy) * inset;
                let ix1 = cx + (x1 - cx) * inset;
                let iy1 = cy + (y1 - cy) * inset;
                ops.push(PaintOp::StrokeLine {
                    x1: ix0,
                    y1: iy0,
                    x2: ix1,
                    y2: iy1,
                    width: sw * 0.9,
                    color,
                    style: BorderLineKind::Solid,
                });
            }
        }
        BenzeneStyle::Circle => {
            let ir = radius * 0.62;
            ops.push(PaintOp::DrawEllipse {
                cx,
                cy,
                rx: ir,
                ry: ir,
                fill: None,
                stroke: Some(color),
                stroke_width: sw * 0.9,
            });
        }
    }

    // Substituent bonds & labels
    for (pos, bx) in laid_subs {
        if !(1..=6).contains(&pos) {
            continue;
        }
        let idx = (pos - 1) as usize;
        let angle = -std::f64::consts::FRAC_PI_2 + (idx as f64) * FRAC_PI_3;
        let (vx, vy) = verts[idx];
        let (dx, dy) = (angle.cos(), angle.sin());
        let ex = vx + dx * bond_len;
        let ey = vy + dy * bond_len;
        ops.push(PaintOp::StrokeLine {
            x1: vx,
            y1: vy,
            x2: ex,
            y2: ey,
            width: sw,
            color,
            style: BorderLineKind::Solid,
        });
        let (lx, ly) = match pos {
            1 => (ex - bx.width * 0.5, ey - bx.height - 1.0),
            2 | 3 => (ex + 2.0, ey - bx.height * 0.5),
            4 => (ex - bx.width * 0.5, ey + 1.0),
            5 | 6 => (ex - bx.width - 2.0, ey - bx.height * 0.5),
            _ => (ex, ey),
        };
        offset_ops(&mut ops, &bx.ops, lx, ly);
    }

    EqLayoutBox {
        width: total_w,
        height: total_h,
        baseline: cy + font_size * 0.30,
        ops,
    }
}

fn layout_decorated(
    kind: EqDecoration,
    body: &EqNode,
    font_size: f64,
    color: ColorRef,
    style: EqFontStyle,
    script_level: u8,
) -> EqLayoutBox {
    let bb = layout_node_at_level(body, font_size, color, style, script_level);
    let sw = (font_size * 0.07).clamp(0.9, 1.8);
    match kind {
        EqDecoration::Box => {
            let pad = 3.0;
            let w = bb.width + pad * 2.0;
            let h = bb.height + pad * 2.0;
            let mut ops = Vec::new();
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo { x: 1.0, y: 1.0 },
                    PathCmd::LineTo { x: w - 1.0, y: 1.0 },
                    PathCmd::LineTo {
                        x: w - 1.0,
                        y: h - 1.0,
                    },
                    PathCmd::LineTo { x: 1.0, y: h - 1.0 },
                    PathCmd::Close,
                ],
                width: sw,
                color,
            });
            offset_ops(&mut ops, &bb.ops, pad, pad);
            EqLayoutBox {
                width: w,
                height: h,
                baseline: pad + bb.baseline,
                ops,
            }
        }
        EqDecoration::Under | EqDecoration::Underline => {
            let bot_pad = 4.0;
            let line_y = bb.height + 2.0;
            let mut ops = bb.ops;
            ops.push(PaintOp::StrokeLine {
                x1: 1.0,
                y1: line_y,
                x2: bb.width - 1.0,
                y2: line_y,
                width: sw,
                color,
                style: BorderLineKind::Solid,
            });
            EqLayoutBox {
                width: bb.width,
                height: bb.height + bot_pad,
                baseline: bb.baseline,
                ops,
            }
        }
        EqDecoration::Cancel => {
            let mut ops = bb.ops;
            ops.push(PaintOp::StrokeLine {
                x1: 1.0,
                y1: bb.height - 1.0,
                x2: bb.width - 1.0,
                y2: 1.0,
                width: sw,
                color,
                style: BorderLineKind::Solid,
            });
            EqLayoutBox {
                width: bb.width,
                height: bb.height,
                baseline: bb.baseline,
                ops,
            }
        }
        EqDecoration::Prime | EqDecoration::Dprime | EqDecoration::Tprime => {
            let glyph = match kind {
                EqDecoration::Prime => "′",
                EqDecoration::Dprime => "″",
                EqDecoration::Tprime => "‴",
                _ => "′",
            };
            let prime_sz = (font_size * 0.72).max(7.0);
            let pb = layout_node_at_level(
                &EqNode::Symbol(glyph.to_string()),
                prime_sz,
                color,
                EqFontStyle::Roman,
                script_level.saturating_add(1),
            );
            let top_pad = pb.height * 0.25;
            let mut ops = Vec::new();
            offset_ops(&mut ops, &bb.ops, 0.0, top_pad);
            offset_ops(&mut ops, &pb.ops, bb.width - 1.0, 0.0);
            EqLayoutBox {
                width: bb.width + pb.width - 1.0,
                height: top_pad + bb.height,
                baseline: top_pad + bb.baseline,
                ops,
            }
        }
        _ => {
            let top_pad = (font_size * 0.38).clamp(5.0, 9.0);
            let w = bb.width.max(8.0);
            let mid = w * 0.5;
            let left = 1.5f64.min(mid - 2.0).max(1.0);
            let right = (w - 1.5).max(mid + 2.0);
            let y_top = 1.5;
            let y_bot = top_pad - 1.0;
            let y_mid = (y_top + y_bot) * 0.5;

            let mut ops = Vec::new();
            match kind {
                EqDecoration::Hat => {
                    ops.push(PaintOp::StrokePath {
                        cmds: vec![
                            PathCmd::MoveTo { x: left, y: y_bot },
                            PathCmd::LineTo { x: mid, y: y_top },
                            PathCmd::LineTo { x: right, y: y_bot },
                        ],
                        width: sw,
                        color,
                    });
                }
                EqDecoration::Check => {
                    ops.push(PaintOp::StrokePath {
                        cmds: vec![
                            PathCmd::MoveTo { x: left, y: y_top },
                            PathCmd::LineTo { x: mid, y: y_bot },
                            PathCmd::LineTo { x: right, y: y_top },
                        ],
                        width: sw,
                        color,
                    });
                }
                EqDecoration::Bar | EqDecoration::Overline => {
                    let (lx, rx) = if kind == EqDecoration::Overline {
                        (0.5, w - 0.5)
                    } else {
                        (left, right)
                    };
                    ops.push(PaintOp::StrokeLine {
                        x1: lx,
                        y1: y_mid,
                        x2: rx,
                        y2: y_mid,
                        width: sw,
                        color,
                        style: BorderLineKind::Solid,
                    });
                }
                EqDecoration::Vec => {
                    let head = 2.8;
                    ops.push(PaintOp::StrokeLine {
                        x1: left,
                        y1: y_mid,
                        x2: right,
                        y2: y_mid,
                        width: sw,
                        color,
                        style: BorderLineKind::Solid,
                    });
                    ops.push(PaintOp::StrokePath {
                        cmds: vec![
                            PathCmd::MoveTo {
                                x: right - head,
                                y: y_mid - 2.0,
                            },
                            PathCmd::LineTo { x: right, y: y_mid },
                            PathCmd::LineTo {
                                x: right - head,
                                y: y_mid + 2.0,
                            },
                        ],
                        width: sw,
                        color,
                    });
                }
                EqDecoration::Dyad => {
                    let head = 2.6;
                    ops.push(PaintOp::StrokeLine {
                        x1: left,
                        y1: y_mid,
                        x2: right,
                        y2: y_mid,
                        width: sw,
                        color,
                        style: BorderLineKind::Solid,
                    });
                    ops.push(PaintOp::StrokePath {
                        cmds: vec![
                            PathCmd::MoveTo {
                                x: left + head,
                                y: y_mid - 2.0,
                            },
                            PathCmd::LineTo { x: left, y: y_mid },
                            PathCmd::LineTo {
                                x: left + head,
                                y: y_mid + 2.0,
                            },
                        ],
                        width: sw,
                        color,
                    });
                    ops.push(PaintOp::StrokePath {
                        cmds: vec![
                            PathCmd::MoveTo {
                                x: right - head,
                                y: y_mid - 2.0,
                            },
                            PathCmd::LineTo { x: right, y: y_mid },
                            PathCmd::LineTo {
                                x: right - head,
                                y: y_mid + 2.0,
                            },
                        ],
                        width: sw,
                        color,
                    });
                }
                EqDecoration::Tilde => {
                    ops.push(PaintOp::StrokePath {
                        cmds: vec![
                            PathCmd::MoveTo { x: left, y: y_mid },
                            PathCmd::CurveTo {
                                x1: left + (right - left) * 0.33,
                                y1: y_top - 1.0,
                                x2: left + (right - left) * 0.66,
                                y2: y_bot + 1.0,
                                x: right,
                                y: y_mid,
                            },
                        ],
                        width: sw,
                        color,
                    });
                }
                EqDecoration::Dot => {
                    let r = (font_size * 0.08).clamp(1.0, 1.8);
                    ops.push(PaintOp::DrawEllipse {
                        cx: mid,
                        cy: y_mid,
                        rx: r,
                        ry: r,
                        fill: Some(color),
                        stroke: None,
                        stroke_width: 0.0,
                    });
                }
                EqDecoration::Ddot => {
                    let r = (font_size * 0.075).clamp(0.9, 1.6);
                    let sep = (r * 2.2).max(2.2);
                    ops.push(PaintOp::DrawEllipse {
                        cx: mid - sep,
                        cy: y_mid,
                        rx: r,
                        ry: r,
                        fill: Some(color),
                        stroke: None,
                        stroke_width: 0.0,
                    });
                    ops.push(PaintOp::DrawEllipse {
                        cx: mid + sep,
                        cy: y_mid,
                        rx: r,
                        ry: r,
                        fill: Some(color),
                        stroke: None,
                        stroke_width: 0.0,
                    });
                }
                EqDecoration::Acute => {
                    ops.push(PaintOp::StrokeLine {
                        x1: mid - 2.2,
                        y1: y_bot,
                        x2: mid + 2.2,
                        y2: y_top,
                        width: sw,
                        color,
                        style: BorderLineKind::Solid,
                    });
                }
                EqDecoration::Grave => {
                    ops.push(PaintOp::StrokeLine {
                        x1: mid - 2.2,
                        y1: y_top,
                        x2: mid + 2.2,
                        y2: y_bot,
                        width: sw,
                        color,
                        style: BorderLineKind::Solid,
                    });
                }
                EqDecoration::Breve => {
                    ops.push(PaintOp::StrokePath {
                        cmds: vec![
                            PathCmd::MoveTo { x: left, y: y_top },
                            PathCmd::QuadTo {
                                x1: mid,
                                y1: y_bot + 1.5,
                                x: right,
                                y: y_top,
                            },
                        ],
                        width: sw,
                        color,
                    });
                }
                EqDecoration::Arch => {
                    ops.push(PaintOp::StrokePath {
                        cmds: vec![
                            PathCmd::MoveTo { x: left, y: y_bot },
                            PathCmd::QuadTo {
                                x1: mid,
                                y1: y_top - 1.5,
                                x: right,
                                y: y_bot,
                            },
                        ],
                        width: sw,
                        color,
                    });
                }
                EqDecoration::Box
                | EqDecoration::Under
                | EqDecoration::Underline
                | EqDecoration::Cancel
                | EqDecoration::Prime
                | EqDecoration::Dprime
                | EqDecoration::Tprime => unreachable!(),
            }
            offset_ops(&mut ops, &bb.ops, (w - bb.width) / 2.0, top_pad);
            EqLayoutBox {
                width: w,
                height: top_pad + bb.height,
                baseline: top_pad + bb.baseline,
                ops,
            }
        }
    }
}

fn layout_brace_annotation(
    over: bool,
    body: &EqNode,
    annotation: Option<&EqNode>,
    font_size: f64,
    color: ColorRef,
    style: EqFontStyle,
    script_level: u8,
) -> EqLayoutBox {
    let bb = layout_node_at_level(body, font_size, color, style, script_level);
    let ann_sz = script_font_size(font_size, script_level);
    let ann_b = annotation
        .map(|n| layout_node_at_level(n, ann_sz, color, style, script_level.saturating_add(1)));
    let brace_h = (font_size * 0.48).clamp(6.0, 12.0);
    let gap = 2.0;
    let brace_w = bb.width.max(14.0);
    let total_w = brace_w.max(ann_b.as_ref().map(|b| b.width).unwrap_or(0.0)) + 2.0;

    let mut ops = Vec::new();
    let mut y = 0.0;
    if over {
        if let Some(ab) = &ann_b {
            offset_ops(&mut ops, &ab.ops, (total_w - ab.width) * 0.5, y);
            y += ab.height + gap;
        }
        ops.extend(draw_horizontal_brace(
            true,
            (total_w - brace_w) * 0.5,
            y,
            brace_w,
            brace_h,
            color,
        ));
        y += brace_h + gap;
        let body_y = y;
        offset_ops(&mut ops, &bb.ops, (total_w - bb.width) * 0.5, body_y);
        let total_h = body_y + bb.height;
        EqLayoutBox {
            width: total_w,
            height: total_h,
            baseline: body_y + bb.baseline,
            ops,
        }
    } else {
        let body_y = 0.0;
        offset_ops(&mut ops, &bb.ops, (total_w - bb.width) * 0.5, body_y);
        y = bb.height + gap;
        ops.extend(draw_horizontal_brace(
            false,
            (total_w - brace_w) * 0.5,
            y,
            brace_w,
            brace_h,
            color,
        ));
        y += brace_h;
        if let Some(ab) = &ann_b {
            y += gap;
            offset_ops(&mut ops, &ab.ops, (total_w - ab.width) * 0.5, y);
            y += ab.height;
        }
        EqLayoutBox {
            width: total_w,
            height: y.max(bb.height),
            baseline: bb.baseline,
            ops,
        }
    }
}

fn layout_ext_arrow(
    dir: ExtArrowDir,
    over: Option<&EqNode>,
    under: Option<&EqNode>,
    font_size: f64,
    color: ColorRef,
    style: EqFontStyle,
    script_level: u8,
) -> EqLayoutBox {
    let ann_sz = (font_size * 0.68).max(7.0);
    let next_lvl = script_level.saturating_add(1);
    let over_b = over.map(|n| layout_node_at_level(n, ann_sz, color, style, next_lvl));
    let under_b = under.map(|n| layout_node_at_level(n, ann_sz, color, style, next_lvl));

    let label_w = over_b
        .as_ref()
        .map(|b| b.width)
        .unwrap_or(0.0)
        .max(under_b.as_ref().map(|b| b.width).unwrap_or(0.0));
    let min_arrow_w = (font_size * 1.6).max(20.0);
    let head = (font_size * 0.28).clamp(3.2, 6.5);
    let side_pad = head + 4.0;
    let total_w = (label_w + side_pad * 2.0).max(min_arrow_w);

    let sw = (font_size * 0.075).clamp(1.0, 1.8);
    let shaft_box_h = font_size * 1.1;
    let mut ops = Vec::new();
    let mut y = 0.0;

    if let Some(ob) = &over_b {
        offset_ops(&mut ops, &ob.ops, (total_w - ob.width) * 0.5, y);
        y += ob.height + 1.5;
    }

    let shaft_y0 = y;
    let axis_y = shaft_y0 + shaft_box_h * 0.5;
    let x0 = 2.0;
    let x1 = total_w - 2.0;

    let is_double = matches!(
        dir,
        ExtArrowDir::DoubleRight | ExtArrowDir::DoubleLeft | ExtArrowDir::DoubleLeftRight
    );
    let has_right = matches!(
        dir,
        ExtArrowDir::Right
            | ExtArrowDir::LeftRight
            | ExtArrowDir::DoubleRight
            | ExtArrowDir::DoubleLeftRight
    );
    let has_left = matches!(
        dir,
        ExtArrowDir::Left
            | ExtArrowDir::LeftRight
            | ExtArrowDir::DoubleLeft
            | ExtArrowDir::DoubleLeftRight
    );

    if is_double {
        let sep = (sw * 1.4).max(1.5);
        let sx0 = if has_left { x0 + head * 0.4 } else { x0 };
        let sx1 = if has_right { x1 - head * 0.4 } else { x1 };
        ops.push(PaintOp::StrokeLine {
            x1: sx0,
            y1: axis_y - sep,
            x2: sx1,
            y2: axis_y - sep,
            width: sw,
            color,
            style: BorderLineKind::Solid,
        });
        ops.push(PaintOp::StrokeLine {
            x1: sx0,
            y1: axis_y + sep,
            x2: sx1,
            y2: axis_y + sep,
            width: sw,
            color,
            style: BorderLineKind::Solid,
        });
    } else {
        ops.push(PaintOp::StrokeLine {
            x1: x0,
            y1: axis_y,
            x2: x1,
            y2: axis_y,
            width: sw,
            color,
            style: BorderLineKind::Solid,
        });
    }

    let head_h = if is_double { head * 0.9 } else { head * 0.65 };
    if has_right {
        ops.push(PaintOp::StrokePath {
            cmds: vec![
                PathCmd::MoveTo {
                    x: x1 - head,
                    y: axis_y - head_h,
                },
                PathCmd::LineTo { x: x1, y: axis_y },
                PathCmd::LineTo {
                    x: x1 - head,
                    y: axis_y + head_h,
                },
            ],
            width: sw,
            color,
        });
    }
    if has_left {
        ops.push(PaintOp::StrokePath {
            cmds: vec![
                PathCmd::MoveTo {
                    x: x0 + head,
                    y: axis_y - head_h,
                },
                PathCmd::LineTo { x: x0, y: axis_y },
                PathCmd::LineTo {
                    x: x0 + head,
                    y: axis_y + head_h,
                },
            ],
            width: sw,
            color,
        });
    }

    y += shaft_box_h;
    if let Some(ub) = &under_b {
        y += 1.5;
        offset_ops(&mut ops, &ub.ops, (total_w - ub.width) * 0.5, y);
        y += ub.height;
    }

    EqLayoutBox {
        width: total_w,
        height: y.max(font_size),
        baseline: axis_y + font_size * 0.30,
        ops,
    }
}

fn layout_chem_ring(
    sides: u8,
    ring_style: ChemRingStyle,
    substituents: &[(u8, EqNode)],
    font_size: f64,
    color: ColorRef,
    style: EqFontStyle,
    script_level: u8,
) -> EqLayoutBox {
    let n = sides.clamp(3, 8) as usize;
    let radius = (font_size * 1.15).max(12.0);
    let sw = (font_size * 0.075).clamp(1.0, 1.8);
    let sub_sz = (font_size * 0.72).max(7.5);
    let next_lvl = script_level.saturating_add(1);
    let bond_len = (radius * 0.42).max(5.0);

    // Precompute unit vertex directions clockwise from 12 o'clock (-pi/2).
    let mut unit_dirs = Vec::with_capacity(n);
    for i in 0..n {
        let angle = -FRAC_PI_2 + (i as f64) * (TAU / n as f64);
        unit_dirs.push((angle.cos(), angle.sin()));
    }

    let mut min_x = -radius;
    let mut max_x = radius;
    let mut min_y = -radius;
    let mut max_y = radius;
    for &(dx, dy) in &unit_dirs {
        min_x = min_x.min(dx * radius);
        max_x = max_x.max(dx * radius);
        min_y = min_y.min(dy * radius);
        max_y = max_y.max(dy * radius);
    }

    let mut laid_subs: Vec<(usize, EqLayoutBox)> = Vec::with_capacity(substituents.len());
    let mut pad_left = 4.0f64;
    let mut pad_right = 4.0f64;
    let mut pad_top = 4.0f64;
    let mut pad_bot = 4.0f64;

    for (pos, node) in substituents {
        let idx = pos.saturating_sub(1) as usize;
        if idx >= n {
            continue;
        }
        let bx = layout_node_at_level(node, sub_sz, color, style, next_lvl);
        let (dx, dy) = unit_dirs[idx];
        let ex = dx * (radius + bond_len);
        let ey = dy * (radius + bond_len);
        if dy < -0.5 {
            pad_top = pad_top.max((min_y - (ey - bx.height - 2.0)).max(0.0));
        } else if dy > 0.5 {
            pad_bot = pad_bot.max(((ey + bx.height + 2.0) - max_y).max(0.0));
        }
        if dx > 0.25 {
            pad_right = pad_right.max(((ex + bx.width + 3.0) - max_x).max(0.0));
        } else if dx < -0.25 {
            pad_left = pad_left.max((min_x - (ex - bx.width - 3.0)).max(0.0));
        }
        laid_subs.push((idx, bx));
    }

    let cx = pad_left - min_x;
    let cy = pad_top - min_y;
    let total_w = (max_x - min_x) + pad_left + pad_right;
    let total_h = (max_y - min_y) + pad_top + pad_bot;

    let verts: Vec<(f64, f64)> = unit_dirs
        .iter()
        .map(|&(dx, dy)| (cx + dx * radius, cy + dy * radius))
        .collect();

    let mut ops = Vec::new();
    let mut poly_cmds = Vec::with_capacity(n + 2);
    poly_cmds.push(PathCmd::MoveTo {
        x: verts[0].0,
        y: verts[0].1,
    });
    for &(vx, vy) in &verts[1..] {
        poly_cmds.push(PathCmd::LineTo { x: vx, y: vy });
    }
    poly_cmds.push(PathCmd::Close);
    ops.push(PaintOp::StrokePath {
        cmds: poly_cmds,
        width: sw,
        color,
    });

    match ring_style {
        ChemRingStyle::Plain => {}
        ChemRingStyle::AlternatingBonds => {
            let inset = 0.76;
            for edge in (0..n).step_by(2) {
                let (x0, y0) = verts[edge];
                let (x1, y1) = verts[(edge + 1) % n];
                ops.push(PaintOp::StrokeLine {
                    x1: cx + (x0 - cx) * inset,
                    y1: cy + (y0 - cy) * inset,
                    x2: cx + (x1 - cx) * inset,
                    y2: cy + (y1 - cy) * inset,
                    width: sw * 0.9,
                    color,
                    style: BorderLineKind::Solid,
                });
            }
        }
        ChemRingStyle::Circle => {
            let ir = radius * (std::f64::consts::PI / n as f64).cos() * 0.68;
            ops.push(PaintOp::DrawEllipse {
                cx,
                cy,
                rx: ir,
                ry: ir,
                fill: None,
                stroke: Some(color),
                stroke_width: sw * 0.9,
            });
        }
    }

    for (idx, bx) in laid_subs {
        let (dx, dy) = unit_dirs[idx];
        let (vx, vy) = verts[idx];
        let ex = vx + dx * bond_len;
        let ey = vy + dy * bond_len;
        ops.push(PaintOp::StrokeLine {
            x1: vx,
            y1: vy,
            x2: ex,
            y2: ey,
            width: sw,
            color,
            style: BorderLineKind::Solid,
        });
        let (lx, ly) = if dy < -0.7 {
            (ex - bx.width * 0.5, ey - bx.height - 1.0)
        } else if dy > 0.7 {
            (ex - bx.width * 0.5, ey + 1.0)
        } else if dx >= 0.0 {
            (ex + 2.0, ey - bx.height * 0.5)
        } else {
            (ex - bx.width - 2.0, ey - bx.height * 0.5)
        };
        offset_ops(&mut ops, &bx.ops, lx, ly);
    }

    EqLayoutBox {
        width: total_w,
        height: total_h,
        baseline: cy + font_size * 0.30,
        ops,
    }
}
