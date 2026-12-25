//! Auto-sizing vector math delimiters, `offset_ops`, and Paint IR v2 (`PaintCommand` / `LayerNode`)
//! rendering helpers for Hancom Equation Script v6.0.

use crate::model::BorderLineKind;
use crate::paint::{
    LayerNode, PaintCommand, PaintOp, PathCmd, SemanticRole, paint_ops_to_commands,
};
use crate::renderer::equation::{EqLayoutBox, layout_equation};
use crate::units::ColorRef;

/// Draw an auto-sizing vector math delimiter at `(x, y)` spanning `height` px.
///
/// Supports `(`, `)`, `[`, `]`, `{`/`lbrace`, `}`/`rbrace`, `|`/`vert`, `||`/`dvert`,
/// `<`/`langle`, `>`/`rangle`, `lfloor`, `rfloor`, `lceil`, `rceil`, `/`, and `.` (invisible).
/// Returns `(width_px, ops)`.
pub fn draw_delimiter(
    delim: &str,
    x: f64,
    y: f64,
    height: f64,
    color: ColorRef,
) -> (f64, Vec<PaintOp>) {
    let h = height.max(10.0);
    let sw = (h * 0.045).clamp(1.0, 2.0);
    let mut ops = Vec::new();

    match delim.trim_start_matches('\\').to_ascii_lowercase().as_str() {
        "." | "" => (0.0, ops),
        "(" => {
            let w = (h * 0.24).clamp(6.0, 14.0);
            let x_outer = x + 1.5;
            let x_inner = x + w - 1.0;
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x_inner,
                        y: y + 1.0,
                    },
                    PathCmd::CurveTo {
                        x1: x_outer,
                        y1: y + h * 0.28,
                        x2: x_outer,
                        y2: y + h * 0.72,
                        x: x_inner,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        ")" => {
            let w = (h * 0.24).clamp(6.0, 14.0);
            let x_inner = x + 1.0;
            let x_outer = x + w - 1.5;
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x_inner,
                        y: y + 1.0,
                    },
                    PathCmd::CurveTo {
                        x1: x_outer,
                        y1: y + h * 0.28,
                        x2: x_outer,
                        y2: y + h * 0.72,
                        x: x_inner,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        "[" => {
            let w = (h * 0.22).clamp(6.0, 12.0);
            let x_bar = x + 2.0;
            let x_tip = x + w - 1.0;
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x_tip,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_bar,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_bar,
                        y: y + h - 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_tip,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        "]" => {
            let w = (h * 0.22).clamp(6.0, 12.0);
            let x_tip = x + 1.0;
            let x_bar = x + w - 2.0;
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x_tip,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_bar,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_bar,
                        y: y + h - 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_tip,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        "lfloor" | "⌊" => {
            let w = (h * 0.22).clamp(6.0, 12.0);
            let x_bar = x + 2.0;
            let x_tip = x + w - 1.0;
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x_bar,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_bar,
                        y: y + h - 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_tip,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        "rfloor" | "⌋" => {
            let w = (h * 0.22).clamp(6.0, 12.0);
            let x_tip = x + 1.0;
            let x_bar = x + w - 2.0;
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x_bar,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_bar,
                        y: y + h - 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_tip,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        "lceil" | "⌈" => {
            let w = (h * 0.22).clamp(6.0, 12.0);
            let x_bar = x + 2.0;
            let x_tip = x + w - 1.0;
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x_tip,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_bar,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_bar,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        "rceil" | "⌉" => {
            let w = (h * 0.22).clamp(6.0, 12.0);
            let x_tip = x + 1.0;
            let x_bar = x + w - 2.0;
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x_tip,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_bar,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x_bar,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        "{" | "lbrace" => {
            let w = (h * 0.28).clamp(8.0, 16.0);
            let x_tip = x + 1.0;
            let x_mid = x + w * 0.52;
            let x_end = x + w - 1.0;
            let y_mid = y + h * 0.5;
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x_end,
                        y: y + 1.0,
                    },
                    PathCmd::CurveTo {
                        x1: x_mid,
                        y1: y + 1.0,
                        x2: x_mid,
                        y2: y + h * 0.22,
                        x: x_mid,
                        y: y + h * 0.32,
                    },
                    PathCmd::CurveTo {
                        x1: x_mid,
                        y1: y + h * 0.44,
                        x2: x_mid,
                        y2: y_mid,
                        x: x_tip,
                        y: y_mid,
                    },
                    PathCmd::CurveTo {
                        x1: x_mid,
                        y1: y_mid,
                        x2: x_mid,
                        y2: y + h * 0.56,
                        x: x_mid,
                        y: y + h * 0.68,
                    },
                    PathCmd::CurveTo {
                        x1: x_mid,
                        y1: y + h * 0.78,
                        x2: x_mid,
                        y2: y + h - 1.0,
                        x: x_end,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        "}" | "rbrace" => {
            let w = (h * 0.28).clamp(8.0, 16.0);
            let x_end = x + 1.0;
            let x_mid = x + w * 0.48;
            let x_tip = x + w - 1.0;
            let y_mid = y + h * 0.5;
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x_end,
                        y: y + 1.0,
                    },
                    PathCmd::CurveTo {
                        x1: x_mid,
                        y1: y + 1.0,
                        x2: x_mid,
                        y2: y + h * 0.22,
                        x: x_mid,
                        y: y + h * 0.32,
                    },
                    PathCmd::CurveTo {
                        x1: x_mid,
                        y1: y + h * 0.44,
                        x2: x_mid,
                        y2: y_mid,
                        x: x_tip,
                        y: y_mid,
                    },
                    PathCmd::CurveTo {
                        x1: x_mid,
                        y1: y_mid,
                        x2: x_mid,
                        y2: y + h * 0.56,
                        x: x_mid,
                        y: y + h * 0.68,
                    },
                    PathCmd::CurveTo {
                        x1: x_mid,
                        y1: y + h * 0.78,
                        x2: x_mid,
                        y2: y + h - 1.0,
                        x: x_end,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        "|" | "vert" => {
            let w = 6.0;
            let cx = x + w * 0.5;
            ops.push(PaintOp::StrokeLine {
                x1: cx,
                y1: y + 1.0,
                x2: cx,
                y2: y + h - 1.0,
                width: sw,
                color,
                style: BorderLineKind::Solid,
            });
            (w, ops)
        }
        "||" | "dvert" | "‖" => {
            let w = 9.0;
            ops.push(PaintOp::StrokeLine {
                x1: x + 3.0,
                y1: y + 1.0,
                x2: x + 3.0,
                y2: y + h - 1.0,
                width: sw,
                color,
                style: BorderLineKind::Solid,
            });
            ops.push(PaintOp::StrokeLine {
                x1: x + 6.0,
                y1: y + 1.0,
                x2: x + 6.0,
                y2: y + h - 1.0,
                width: sw,
                color,
                style: BorderLineKind::Solid,
            });
            (w, ops)
        }
        "<" | "langle" | "⟨" => {
            let w = (h * 0.25).clamp(6.0, 14.0);
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x + w - 1.0,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x + 1.5,
                        y: y + h * 0.5,
                    },
                    PathCmd::LineTo {
                        x: x + w - 1.0,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        ">" | "rangle" | "⟩" => {
            let w = (h * 0.25).clamp(6.0, 14.0);
            ops.push(PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: x + 1.0,
                        y: y + 1.0,
                    },
                    PathCmd::LineTo {
                        x: x + w - 1.5,
                        y: y + h * 0.5,
                    },
                    PathCmd::LineTo {
                        x: x + 1.0,
                        y: y + h - 1.0,
                    },
                ],
                width: sw,
                color,
            });
            (w, ops)
        }
        other => {
            let w = 6.0;
            let cx = x + w * 0.5;
            if other == "/" {
                ops.push(PaintOp::StrokeLine {
                    x1: x + w - 1.0,
                    y1: y + 1.0,
                    x2: x + 1.0,
                    y2: y + h - 1.0,
                    width: sw,
                    color,
                    style: BorderLineKind::Solid,
                });
            } else {
                ops.push(PaintOp::StrokeLine {
                    x1: cx,
                    y1: y + 1.0,
                    x2: cx,
                    y2: y + h - 1.0,
                    width: sw,
                    color,
                    style: BorderLineKind::Solid,
                });
            }
            (w, ops)
        }
    }
}

/// Draw a stretchable horizontal curly brace (`OVERBRACE` when `over == true`,
/// `UNDERBRACE` when `over == false`) at `(x, y)` spanning `width` × `height` px.
pub fn draw_horizontal_brace(
    over: bool,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    color: ColorRef,
) -> Vec<PaintOp> {
    let w = width.max(12.0);
    let h = height.max(6.0);
    let sw = (h * 0.14).clamp(1.0, 1.8);
    let x_left = x + 1.0;
    let x_right = x + w - 1.0;
    let x_mid = x + w * 0.5;
    let shoulder = ((w * 0.16).clamp(3.5, 10.0)).min((x_right - x_left) * 0.35);

    // For OVERBRACE, ends curl DOWN toward the body (y_end = y + h - 1) and the central cusp points UP (y_tip = y + 1).
    // For UNDERBRACE, ends curl UP toward the body (y_end = y + 1) and the central cusp points DOWN (y_tip = y + h - 1).
    let (y_tip, y_end) = if over {
        (y + 1.0, y + h - 1.0)
    } else {
        (y + h - 1.0, y + 1.0)
    };
    let y_mid = y + h * 0.5;

    let cmds = vec![
        PathCmd::MoveTo {
            x: x_left,
            y: y_end,
        },
        // Left upward/downward curl into horizontal bar
        PathCmd::CurveTo {
            x1: x_left,
            y1: y_mid,
            x2: x_left + shoulder * 0.45,
            y2: y_mid,
            x: x_left + shoulder,
            y: y_mid,
        },
        // Left straight shoulder segment to central cusp approach
        PathCmd::LineTo {
            x: x_mid - shoulder,
            y: y_mid,
        },
        // Left cusp curve into center tip
        PathCmd::CurveTo {
            x1: x_mid - shoulder * 0.35,
            y1: y_mid,
            x2: x_mid,
            y2: y_mid,
            x: x_mid,
            y: y_tip,
        },
        // Right cusp curve out of center tip
        PathCmd::CurveTo {
            x1: x_mid,
            y1: y_mid,
            x2: x_mid + shoulder * 0.35,
            y2: y_mid,
            x: x_mid + shoulder,
            y: y_mid,
        },
        // Right straight shoulder segment
        PathCmd::LineTo {
            x: x_right - shoulder,
            y: y_mid,
        },
        // Right terminal curl toward body
        PathCmd::CurveTo {
            x1: x_right - shoulder * 0.45,
            y1: y_mid,
            x2: x_right,
            y2: y_mid,
            x: x_right,
            y: y_end,
        },
    ];

    vec![PaintOp::StrokePath {
        cmds,
        width: sw,
        color,
    }]
}

/// Shift every `PaintOp` in `src` by `(dx, dy)` and append into `dst`.
pub fn offset_ops(dst: &mut Vec<PaintOp>, src: &[PaintOp], dx: f64, dy: f64) {
    for op in src {
        match op {
            PaintOp::FillRect {
                x,
                y,
                width,
                height,
                color,
            } => dst.push(PaintOp::FillRect {
                x: x + dx,
                y: y + dy,
                width: *width,
                height: *height,
                color: *color,
            }),
            PaintOp::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
                style,
            } => dst.push(PaintOp::StrokeLine {
                x1: x1 + dx,
                y1: y1 + dy,
                x2: x2 + dx,
                y2: y2 + dy,
                width: *width,
                color: *color,
                style: *style,
            }),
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
            } => dst.push(PaintOp::TextRun {
                x: x + dx,
                y: y + dy,
                text: text.clone(),
                font_family: font_family.clone(),
                font_size_px: *font_size_px,
                bold: *bold,
                italic: *italic,
                underline: *underline,
                strikeout: *strikeout,
                color: *color,
                width_px: *width_px,
            }),
            PaintOp::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
                stroke_width,
            } => dst.push(PaintOp::DrawEllipse {
                cx: cx + dx,
                cy: cy + dy,
                rx: *rx,
                ry: *ry,
                fill: *fill,
                stroke: *stroke,
                stroke_width: *stroke_width,
            }),
            PaintOp::FillPath { cmds, color } => dst.push(PaintOp::FillPath {
                cmds: offset_path_cmds(cmds, dx, dy),
                color: *color,
            }),
            PaintOp::StrokePath { cmds, width, color } => dst.push(PaintOp::StrokePath {
                cmds: offset_path_cmds(cmds, dx, dy),
                width: *width,
                color: *color,
            }),
            PaintOp::DrawImage {
                x,
                y,
                width,
                height,
                mime,
                data_base64,
            } => dst.push(PaintOp::DrawImage {
                x: x + dx,
                y: y + dy,
                width: *width,
                height: *height,
                mime: mime.clone(),
                data_base64: data_base64.clone(),
            }),
            PaintOp::DebugBox {
                x,
                y,
                width,
                height,
                label,
                is_table,
            } => dst.push(PaintOp::DebugBox {
                x: x + dx,
                y: y + dy,
                width: *width,
                height: *height,
                label: label.clone(),
                is_table: *is_table,
            }),
            PaintOp::FillGradient {
                x,
                y,
                width,
                height,
                angle_deg,
                stops,
            } => dst.push(PaintOp::FillGradient {
                x: x + dx,
                y: y + dy,
                width: *width,
                height: *height,
                angle_deg: *angle_deg,
                stops: stops.clone(),
            }),
            PaintOp::FillHatch {
                x,
                y,
                width,
                height,
                style,
                fg,
                bg,
            } => dst.push(PaintOp::FillHatch {
                x: x + dx,
                y: y + dy,
                width: *width,
                height: *height,
                style: *style,
                fg: *fg,
                bg: *bg,
            }),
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
            } => dst.push(PaintOp::RotatedTextRun {
                x: x + dx,
                y: y + dy,
                text: text.clone(),
                font_family: font_family.clone(),
                font_size_px: *font_size_px,
                bold: *bold,
                italic: *italic,
                underline: *underline,
                strikeout: *strikeout,
                color: *color,
                width_px: *width_px,
                angle_deg: *angle_deg,
            }),
            PaintOp::ClipRectPush {
                x,
                y,
                width,
                height,
            } => dst.push(PaintOp::ClipRectPush {
                x: x + dx,
                y: y + dy,
                width: *width,
                height: *height,
            }),
            PaintOp::ClipPop => dst.push(PaintOp::ClipPop),
            PaintOp::TextStyleHint {
                ratio_percent,
                spacing_percent,
                screen_only,
            } => dst.push(PaintOp::TextStyleHint {
                ratio_percent: *ratio_percent,
                spacing_percent: *spacing_percent,
                screen_only: *screen_only,
            }),
        }
    }
}

fn offset_path_cmds(cmds: &[PathCmd], dx: f64, dy: f64) -> Vec<PathCmd> {
    cmds.iter()
        .map(|c| match *c {
            PathCmd::MoveTo { x, y } => PathCmd::MoveTo {
                x: x + dx,
                y: y + dy,
            },
            PathCmd::LineTo { x, y } => PathCmd::LineTo {
                x: x + dx,
                y: y + dy,
            },
            PathCmd::QuadTo { x1, y1, x, y } => PathCmd::QuadTo {
                x1: x1 + dx,
                y1: y1 + dy,
                x: x + dx,
                y: y + dy,
            },
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => PathCmd::CurveTo {
                x1: x1 + dx,
                y1: y1 + dy,
                x2: x2 + dx,
                y2: y2 + dy,
                x: x + dx,
                y: y + dy,
            },
            PathCmd::Close => PathCmd::Close,
        })
        .collect()
}

/// Lay out a Hancom equation script and emit Paint IR v2 `PaintCommand`s translated to `(x, y)`.
pub fn render_equation_to_paint(
    script: &str,
    x: f64,
    y: f64,
    font_size_px: f64,
    color: ColorRef,
) -> (EqLayoutBox, Vec<PaintCommand>) {
    let bx = layout_equation(script, font_size_px, color);
    let mut shifted = Vec::with_capacity(bx.ops.len());
    offset_ops(&mut shifted, &bx.ops, x, y);
    let cmds = paint_ops_to_commands(&shifted);
    (bx, cmds)
}

/// Lay out a Hancom equation script directly into Paint IR v2 `PaintCommand`s at `(0, 0)`.
pub fn layout_equation_to_commands(
    script: &str,
    font_size_px: f64,
    color: ColorRef,
) -> Vec<PaintCommand> {
    let bx = layout_equation(script, font_size_px, color);
    paint_ops_to_commands(&bx.ops)
}

/// Lay out a Hancom equation script into a semantic Paint IR v2 [`LayerNode`] positioned at `(x, y)`.
pub fn layout_equation_to_layer(
    script: &str,
    x: f64,
    y: f64,
    font_size_px: f64,
    color: ColorRef,
) -> (EqLayoutBox, LayerNode) {
    let (bx, cmds) = render_equation_to_paint(script, x, y, font_size_px, color);
    let node = LayerNode::semantic_group(SemanticRole::Equation, vec![LayerNode::leaf(cmds)]);
    (bx, node)
}
