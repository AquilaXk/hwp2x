//! Multi-piece optical delimiter assembly (10pt to 200pt smooth cubic Beziers)
//! and stereochemical 3D bond primitives (solid wedge, hashed wedge, wavy).
//!
//! Pure, deterministic, 100% WASM-safe Rust with zero `unsafe` and zero `std::time`.

use crate::model::BorderLineKind;
use crate::paint::{PaintOp, PathCmd};
use crate::units::ColorRef;
use std::f64::consts::PI;

/// Minimum supported optical delimiter span in pixels (~7.5pt / 10px).
pub const MIN_DELIMITER_SPAN_PX: f64 = 10.0;
/// Maximum supported optical delimiter span in pixels (~200pt = 266.67px, capped cleanly at 300px).
pub const MAX_DELIMITER_SPAN_PX: f64 = 300.0;
/// Height threshold above which curved vertical delimiters switch from single-piece
/// optical curves to multi-piece hook + extender + hook assembly.
pub const MULTI_PIECE_THRESHOLD_PX: f64 = 36.0;

/// Supported optical delimiters in `delimiters_pro`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DelimiterKind {
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    LAngle,
    RAngle,
    LFloor,
    RFloor,
    LCeil,
    RCeil,
    Vert,
    DoubleVert,
    Slash,
    Backslash,
    Radical,
    Overbrace,
    Underbrace,
}

impl DelimiterKind {
    /// Parse a Hancom / LaTeX delimiter token into a [`DelimiterKind`].
    pub fn parse(token: &str) -> Option<Self> {
        let norm = token.trim().trim_start_matches('\\').to_ascii_lowercase();
        match norm.as_str() {
            "(" => Some(Self::LParen),
            ")" => Some(Self::RParen),
            "[" => Some(Self::LBracket),
            "]" => Some(Self::RBracket),
            "{" | "lbrace" => Some(Self::LBrace),
            "}" | "rbrace" => Some(Self::RBrace),
            "<" | "langle" | "⟨" => Some(Self::LAngle),
            ">" | "rangle" | "⟩" => Some(Self::RAngle),
            "lfloor" | "⌊" => Some(Self::LFloor),
            "rfloor" | "⌋" => Some(Self::RFloor),
            "lceil" | "⌈" => Some(Self::LCeil),
            "rceil" | "⌉" => Some(Self::RCeil),
            "|" | "vert" => Some(Self::Vert),
            "||" | "dvert" | "‖" => Some(Self::DoubleVert),
            "/" => Some(Self::Slash),
            "backslash" => Some(Self::Backslash),
            "sqrt" | "radical" | "√" => Some(Self::Radical),
            "overbrace" => Some(Self::Overbrace),
            "underbrace" => Some(Self::Underbrace),
            _ => None,
        }
    }

    /// Returns `true` if this delimiter stretches horizontally (`Overbrace`/`Underbrace`).
    #[inline]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Overbrace | Self::Underbrace)
    }
}

/// Result of multi-piece optical delimiter assembly.
#[derive(Debug, Clone)]
pub struct DelimiterAssembly {
    pub kind: DelimiterKind,
    /// Bounding width in pixels.
    pub width_px: f64,
    /// Bounding height in pixels.
    pub height_px: f64,
    /// Optical stroke weight used in pixels.
    pub stroke_width_px: f64,
    /// Number of assembled pieces (1 for compact single-glyph, 3 for top/extender/bottom,
    /// 5 for tall curly brace top/extender/cusp/extender/bottom).
    pub piece_count: usize,
    /// Length of straight extender segment(s) in pixels (`0.0` when single-piece).
    pub extender_length_px: f64,
    /// Emitted vector Paint IR operations (`FillPath` / `StrokePath` / `StrokeLine`).
    pub ops: Vec<PaintOp>,
}

/// Convert typographical points (`pt`, 72pt = 1in) to CSS pixels (`px`, 96px = 1in).
#[inline]
pub fn pt_to_px(pt: f64) -> f64 {
    pt * (96.0 / 72.0)
}

/// Sublinear optical stroke weight curve so delimiters remain crisp at 10pt (~13px)
/// and balanced without bloating at 200pt (~267px).
#[inline]
pub fn optical_stroke_width(span_px: f64) -> f64 {
    let clamped = span_px.clamp(MIN_DELIMITER_SPAN_PX, MAX_DELIMITER_SPAN_PX);
    (0.75 + 0.145 * clamped.sqrt()).clamp(0.95, 3.4)
}

/// Optical width curve for curved vertical delimiters (`(`, `)`, `{`, `}`) scaling cleanly
/// from 10pt to 200pt without over-widening tall equations.
#[inline]
fn optical_curved_width(height_px: f64, base_ratio: f64, min_w: f64, max_w: f64) -> f64 {
    let h = height_px.clamp(MIN_DELIMITER_SPAN_PX, MAX_DELIMITER_SPAN_PX);
    (min_w + (h - MIN_DELIMITER_SPAN_PX).sqrt() * base_ratio).clamp(min_w, max_w)
}

/// Assemble a vertical optical delimiter at `(x, y)` spanning `height_px` (supports 10pt..=200pt+).
pub fn assemble_vertical_delimiter(
    kind: DelimiterKind,
    x: f64,
    y: f64,
    height_px: f64,
    color: ColorRef,
) -> DelimiterAssembly {
    let h = height_px.clamp(MIN_DELIMITER_SPAN_PX, MAX_DELIMITER_SPAN_PX);
    let sw = optical_stroke_width(h);

    match kind {
        DelimiterKind::LParen | DelimiterKind::RParen => {
            assemble_paren(kind == DelimiterKind::LParen, x, y, h, sw, color)
        }
        DelimiterKind::LBrace | DelimiterKind::RBrace => {
            assemble_vertical_brace(kind == DelimiterKind::LBrace, x, y, h, sw, color)
        }
        DelimiterKind::LBracket
        | DelimiterKind::RBracket
        | DelimiterKind::LFloor
        | DelimiterKind::RFloor
        | DelimiterKind::LCeil
        | DelimiterKind::RCeil => assemble_bracket_family(kind, x, y, h, sw, color),
        DelimiterKind::LAngle | DelimiterKind::RAngle => {
            assemble_angle(kind == DelimiterKind::LAngle, x, y, h, sw, color)
        }
        DelimiterKind::Vert | DelimiterKind::DoubleVert => {
            assemble_vert(kind == DelimiterKind::DoubleVert, x, y, h, sw, color)
        }
        DelimiterKind::Slash | DelimiterKind::Backslash => {
            assemble_slash(kind == DelimiterKind::Slash, x, y, h, sw, color)
        }
        DelimiterKind::Radical => assemble_radical(x, y, h * 0.65, h, color),
        DelimiterKind::Overbrace => assemble_horizontal_brace(true, x, y, h, color),
        DelimiterKind::Underbrace => assemble_horizontal_brace(false, x, y, h, color),
    }
}

/// Assemble a smooth optical parenthesis using single cubic Bezier when compact,
/// or 3-piece (top hook + vertical extender + bottom hook) calligraphic cubic contour when tall.
fn assemble_paren(
    is_left: bool,
    x: f64,
    y: f64,
    h: f64,
    sw: f64,
    color: ColorRef,
) -> DelimiterAssembly {
    let w = optical_curved_width(h, 0.95, 5.5, 22.0);
    let pad = (sw * 0.5).max(0.6);
    let top_y = y + pad;
    let bot_y = y + h - pad;
    let span = (bot_y - top_y).max(4.0);

    // Outer spine x and inner tip x
    let (x_outer, x_inner) = if is_left {
        (x + pad + sw * 0.65, x + w - pad)
    } else {
        (x + w - pad - sw * 0.65, x + pad)
    };
    let dir = if is_left { 1.0 } else { -1.0 };

    if h <= MULTI_PIECE_THRESHOLD_PX {
        // Single-piece smooth cubic Bezier curve with calligraphic optical fill + crisp spine
        let cmds = vec![
            PathCmd::MoveTo {
                x: x_inner,
                y: top_y,
            },
            PathCmd::CurveTo {
                x1: x_outer - dir * sw * 0.35,
                y1: top_y + span * 0.25,
                x2: x_outer - dir * sw * 0.35,
                y2: top_y + span * 0.75,
                x: x_inner,
                y: bot_y,
            },
            PathCmd::CurveTo {
                x1: x_outer + dir * sw * 0.85,
                y1: top_y + span * 0.72,
                x2: x_outer + dir * sw * 0.85,
                y2: top_y + span * 0.28,
                x: x_inner,
                y: top_y,
            },
            PathCmd::Close,
        ];
        DelimiterAssembly {
            kind: if is_left {
                DelimiterKind::LParen
            } else {
                DelimiterKind::RParen
            },
            width_px: w,
            height_px: h,
            stroke_width_px: sw,
            piece_count: 1,
            extender_length_px: 0.0,
            ops: vec![PaintOp::FillPath { cmds, color }],
        }
    } else {
        // Multi-piece optical assembly: top curved hook + straight vertical extender + bottom hook
        let hook_h = (span * 0.24).clamp(11.0, 28.0);
        let y_top_join = top_y + hook_h;
        let y_bot_join = bot_y - hook_h;
        let extender = (y_bot_join - y_top_join).max(0.0);

        let spine_outer = x_outer - dir * sw * 0.45;
        let spine_inner = x_outer + dir * sw * 0.65;

        let cmds = vec![
            // Outer contour: top tip -> top hook -> vertical extender -> bottom hook -> bottom tip
            PathCmd::MoveTo {
                x: x_inner,
                y: top_y,
            },
            PathCmd::CurveTo {
                x1: spine_outer + dir * (w * 0.22),
                y1: top_y + hook_h * 0.18,
                x2: spine_outer,
                y2: top_y + hook_h * 0.58,
                x: spine_outer,
                y: y_top_join,
            },
            PathCmd::LineTo {
                x: spine_outer,
                y: y_bot_join,
            },
            PathCmd::CurveTo {
                x1: spine_outer,
                y1: bot_y - hook_h * 0.58,
                x2: spine_outer + dir * (w * 0.22),
                y2: bot_y - hook_h * 0.18,
                x: x_inner,
                y: bot_y,
            },
            // Inner contour returning up with optical tapering at tips
            PathCmd::CurveTo {
                x1: spine_inner + dir * (w * 0.16),
                y1: bot_y - hook_h * 0.26,
                x2: spine_inner,
                y2: bot_y - hook_h * 0.62,
                x: spine_inner,
                y: y_bot_join,
            },
            PathCmd::LineTo {
                x: spine_inner,
                y: y_top_join,
            },
            PathCmd::CurveTo {
                x1: spine_inner,
                y1: top_y + hook_h * 0.62,
                x2: spine_inner + dir * (w * 0.16),
                y2: top_y + hook_h * 0.26,
                x: x_inner,
                y: top_y,
            },
            PathCmd::Close,
        ];

        DelimiterAssembly {
            kind: if is_left {
                DelimiterKind::LParen
            } else {
                DelimiterKind::RParen
            },
            width_px: w,
            height_px: h,
            stroke_width_px: sw,
            piece_count: 3,
            extender_length_px: extender,
            ops: vec![PaintOp::FillPath { cmds, color }],
        }
    }
}

/// Assemble a vertical curly brace (`{` or `}`) from smooth cubic Bezier curves.
///
/// Above [`MULTI_PIECE_THRESHOLD_PX`], switches to TeX 5-piece assembly:
/// top hook + upper extender + center cusp + lower extender + bottom hook.
fn assemble_vertical_brace(
    is_left: bool,
    x: f64,
    y: f64,
    h: f64,
    sw: f64,
    color: ColorRef,
) -> DelimiterAssembly {
    let w = optical_curved_width(h, 1.05, 7.5, 24.0);
    let pad = (sw * 0.5).max(0.75);
    let top_y = y + pad;
    let bot_y = y + h - pad;
    let mid_y = 0.5 * (top_y + bot_y);
    let half = 0.5 * (bot_y - top_y);

    let (x_cusp, x_stem, x_end) = if is_left {
        (x + pad, x + w * 0.52, x + w - pad)
    } else {
        (x + w - pad, x + w * 0.48, x + pad)
    };

    let mut cmds = Vec::with_capacity(10);
    let (piece_count, extender) = if h <= MULTI_PIECE_THRESHOLD_PX {
        cmds.push(PathCmd::MoveTo { x: x_end, y: top_y });
        cmds.push(PathCmd::CurveTo {
            x1: x_stem,
            y1: top_y,
            x2: x_stem,
            y2: top_y + half * 0.35,
            x: x_stem,
            y: top_y + half * 0.58,
        });
        cmds.push(PathCmd::CurveTo {
            x1: x_stem,
            y1: mid_y - half * 0.16,
            x2: x_stem,
            y2: mid_y,
            x: x_cusp,
            y: mid_y,
        });
        cmds.push(PathCmd::CurveTo {
            x1: x_stem,
            y1: mid_y,
            x2: x_stem,
            y2: mid_y + half * 0.16,
            x: x_stem,
            y: bot_y - half * 0.58,
        });
        cmds.push(PathCmd::CurveTo {
            x1: x_stem,
            y1: bot_y - half * 0.35,
            x2: x_stem,
            y2: bot_y,
            x: x_end,
            y: bot_y,
        });
        (1, 0.0)
    } else {
        // 5-piece assembly: top hook, upper vertical stem, center cusp, lower vertical stem, bottom hook
        let cap = (half * 0.28).clamp(7.0, 18.0);
        let cusp_h = (half * 0.24).clamp(6.0, 16.0);
        let y_top_ext_start = top_y + cap;
        let y_top_ext_end = (mid_y - cusp_h).max(y_top_ext_start);
        let y_bot_ext_start = (mid_y + cusp_h).min(bot_y - cap);
        let y_bot_ext_end = bot_y - cap;
        let ext = (y_top_ext_end - y_top_ext_start) + (y_bot_ext_end - y_bot_ext_start);

        cmds.push(PathCmd::MoveTo { x: x_end, y: top_y });
        // Piece 1: top hook
        cmds.push(PathCmd::CurveTo {
            x1: x_stem,
            y1: top_y,
            x2: x_stem,
            y2: top_y + cap * 0.45,
            x: x_stem,
            y: y_top_ext_start,
        });
        // Piece 2: upper straight extender
        cmds.push(PathCmd::LineTo {
            x: x_stem,
            y: y_top_ext_end,
        });
        // Piece 3: middle cusp (upper + lower cubic halves)
        cmds.push(PathCmd::CurveTo {
            x1: x_stem,
            y1: mid_y - cusp_h * 0.32,
            x2: x_stem,
            y2: mid_y,
            x: x_cusp,
            y: mid_y,
        });
        cmds.push(PathCmd::CurveTo {
            x1: x_stem,
            y1: mid_y,
            x2: x_stem,
            y2: mid_y + cusp_h * 0.32,
            x: x_stem,
            y: y_bot_ext_start,
        });
        // Piece 4: lower straight extender
        cmds.push(PathCmd::LineTo {
            x: x_stem,
            y: y_bot_ext_end,
        });
        // Piece 5: bottom hook
        cmds.push(PathCmd::CurveTo {
            x1: x_stem,
            y1: bot_y - cap * 0.45,
            x2: x_stem,
            y2: bot_y,
            x: x_end,
            y: bot_y,
        });
        (5, ext)
    };

    DelimiterAssembly {
        kind: if is_left {
            DelimiterKind::LBrace
        } else {
            DelimiterKind::RBrace
        },
        width_px: w,
        height_px: h,
        stroke_width_px: sw,
        piece_count,
        extender_length_px: extender,
        ops: vec![PaintOp::StrokePath {
            cmds,
            width: sw,
            color,
        }],
    }
}

/// Assemble square brackets `[`/`]`, floors `⌊`/`⌋`, and ceilings `⌈`/`⌉`.
fn assemble_bracket_family(
    kind: DelimiterKind,
    x: f64,
    y: f64,
    h: f64,
    sw: f64,
    color: ColorRef,
) -> DelimiterAssembly {
    let w = optical_curved_width(h, 0.72, 5.5, 16.0);
    let pad = (sw * 0.5).max(0.75);
    let top_y = y + pad;
    let bot_y = y + h - pad;
    let is_left = matches!(
        kind,
        DelimiterKind::LBracket | DelimiterKind::LFloor | DelimiterKind::LCeil
    );
    let has_top = matches!(
        kind,
        DelimiterKind::LBracket
            | DelimiterKind::RBracket
            | DelimiterKind::LCeil
            | DelimiterKind::RCeil
    );
    let has_bot = matches!(
        kind,
        DelimiterKind::LBracket
            | DelimiterKind::RBracket
            | DelimiterKind::LFloor
            | DelimiterKind::RFloor
    );

    let (x_bar, x_tip) = if is_left {
        (x + pad + sw * 0.5, x + w - pad)
    } else {
        (x + w - pad - sw * 0.5, x + pad)
    };

    let mut cmds = Vec::with_capacity(4);
    if has_top {
        cmds.push(PathCmd::MoveTo { x: x_tip, y: top_y });
        cmds.push(PathCmd::LineTo { x: x_bar, y: top_y });
    } else {
        cmds.push(PathCmd::MoveTo { x: x_bar, y: top_y });
    }
    cmds.push(PathCmd::LineTo { x: x_bar, y: bot_y });
    if has_bot {
        cmds.push(PathCmd::LineTo { x: x_tip, y: bot_y });
    }

    let (piece_count, extender) = if h > MULTI_PIECE_THRESHOLD_PX {
        (3, (bot_y - top_y - 2.0 * w).max(0.0))
    } else {
        (1, 0.0)
    };

    DelimiterAssembly {
        kind,
        width_px: w,
        height_px: h,
        stroke_width_px: sw,
        piece_count,
        extender_length_px: extender,
        ops: vec![PaintOp::StrokePath {
            cmds,
            width: sw,
            color,
        }],
    }
}

/// Assemble optical angle brackets `⟨` and `⟩` with gentle cubic bevel at apex.
fn assemble_angle(
    is_left: bool,
    x: f64,
    y: f64,
    h: f64,
    sw: f64,
    color: ColorRef,
) -> DelimiterAssembly {
    let w = optical_curved_width(h, 1.10, 6.0, 24.0);
    let pad = (sw * 0.5).max(0.75);
    let top_y = y + pad;
    let bot_y = y + h - pad;
    let mid_y = 0.5 * (top_y + bot_y);

    let (x_apex, x_open) = if is_left {
        (x + pad, x + w - pad)
    } else {
        (x + w - pad, x + pad)
    };

    // Subtle cubic Bezier flare near ends for typographic smoothness across 10pt..200pt
    let cmds = vec![
        PathCmd::MoveTo {
            x: x_open,
            y: top_y,
        },
        PathCmd::CurveTo {
            x1: x_open + (x_apex - x_open) * 0.35,
            y1: top_y + (mid_y - top_y) * 0.35,
            x2: x_open + (x_apex - x_open) * 0.72,
            y2: top_y + (mid_y - top_y) * 0.72,
            x: x_apex,
            y: mid_y,
        },
        PathCmd::CurveTo {
            x1: x_open + (x_apex - x_open) * 0.72,
            y1: mid_y + (bot_y - mid_y) * 0.28,
            x2: x_open + (x_apex - x_open) * 0.35,
            y2: mid_y + (bot_y - mid_y) * 0.65,
            x: x_open,
            y: bot_y,
        },
    ];

    DelimiterAssembly {
        kind: if is_left {
            DelimiterKind::LAngle
        } else {
            DelimiterKind::RAngle
        },
        width_px: w,
        height_px: h,
        stroke_width_px: sw,
        piece_count: 2,
        extender_length_px: 0.0,
        ops: vec![PaintOp::StrokePath {
            cmds,
            width: sw,
            color,
        }],
    }
}

/// Assemble vertical bar `|` or double vertical norm bar `‖`.
fn assemble_vert(
    is_double: bool,
    x: f64,
    y: f64,
    h: f64,
    sw: f64,
    color: ColorRef,
) -> DelimiterAssembly {
    let pad = (sw * 0.5).max(0.75);
    let top_y = y + pad;
    let bot_y = y + h - pad;
    let mut ops = Vec::with_capacity(if is_double { 2 } else { 1 });

    let w = if is_double {
        let gap = (sw * 1.9).clamp(2.5, 6.0);
        let x1 = x + pad + sw * 0.5;
        let x2 = x1 + gap;
        ops.push(PaintOp::StrokeLine {
            x1,
            y1: top_y,
            x2: x1,
            y2: bot_y,
            width: sw,
            color,
            style: BorderLineKind::Solid,
        });
        ops.push(PaintOp::StrokeLine {
            x1: x2,
            y1: top_y,
            x2,
            y2: bot_y,
            width: sw,
            color,
            style: BorderLineKind::Solid,
        });
        gap + 2.0 * (pad + sw * 0.5)
    } else {
        let x1 = x + pad + sw * 0.5 + 1.5;
        ops.push(PaintOp::StrokeLine {
            x1,
            y1: top_y,
            x2: x1,
            y2: bot_y,
            width: sw,
            color,
            style: BorderLineKind::Solid,
        });
        2.0 * (pad + sw * 0.5) + 3.0
    };

    DelimiterAssembly {
        kind: if is_double {
            DelimiterKind::DoubleVert
        } else {
            DelimiterKind::Vert
        },
        width_px: w,
        height_px: h,
        stroke_width_px: sw,
        piece_count: if h > MULTI_PIECE_THRESHOLD_PX { 3 } else { 1 },
        extender_length_px: (bot_y - top_y).max(0.0),
        ops,
    }
}

/// Assemble extensible diagonal slash `/` or `\`.
fn assemble_slash(
    is_forward: bool,
    x: f64,
    y: f64,
    h: f64,
    sw: f64,
    color: ColorRef,
) -> DelimiterAssembly {
    let w = optical_curved_width(h, 1.35, 6.5, 28.0);
    let pad = (sw * 0.5).max(0.75);
    let (x1, y1, x2, y2) = if is_forward {
        (x + pad, y + h - pad, x + w - pad, y + pad)
    } else {
        (x + pad, y + pad, x + w - pad, y + h - pad)
    };
    DelimiterAssembly {
        kind: if is_forward {
            DelimiterKind::Slash
        } else {
            DelimiterKind::Backslash
        },
        width_px: w,
        height_px: h,
        stroke_width_px: sw,
        piece_count: 1,
        extender_length_px: 0.0,
        ops: vec![PaintOp::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            width: sw,
            color,
            style: BorderLineKind::Solid,
        }],
    }
}

/// Assemble an optical surd / radical sign (`√` + horizontal vinculum) scaling cleanly
/// from 10pt to 200pt with multi-piece vertical riser when tall.
pub fn assemble_radical(
    x: f64,
    y: f64,
    content_width_px: f64,
    content_height_px: f64,
    color: ColorRef,
) -> DelimiterAssembly {
    let h = content_height_px.clamp(MIN_DELIMITER_SPAN_PX, MAX_DELIMITER_SPAN_PX);
    let cw = content_width_px.max(6.0);
    let sw = optical_stroke_width(h);
    let hook_w = optical_curved_width(h, 1.15, 8.0, 26.0);
    let top_y = y + sw * 0.5 + 0.5;
    let bot_y = y + h - sw * 0.5 - 0.5;
    let tick_y = y + h * 0.58;
    let valley_x = x + hook_w * 0.48;
    let rise_x = x + hook_w;

    let mut ops = Vec::with_capacity(2);
    let (piece_count, extender) = if h <= MULTI_PIECE_THRESHOLD_PX {
        // Compact optical surd with smooth cubic curve into downstroke
        let cmds = vec![
            PathCmd::MoveTo {
                x: x + 0.5,
                y: tick_y,
            },
            PathCmd::LineTo {
                x: x + hook_w * 0.22,
                y: tick_y - h * 0.06,
            },
            PathCmd::CurveTo {
                x1: x + hook_w * 0.32,
                y1: tick_y + (bot_y - tick_y) * 0.35,
                x2: valley_x - hook_w * 0.06,
                y2: bot_y - (bot_y - tick_y) * 0.15,
                x: valley_x,
                y: bot_y,
            },
            PathCmd::LineTo {
                x: rise_x,
                y: top_y,
            },
            PathCmd::LineTo {
                x: rise_x + cw,
                y: top_y,
            },
        ];
        ops.push(PaintOp::StrokePath {
            cmds,
            width: sw,
            color,
        });
        (1, 0.0)
    } else {
        // Tall TeX-style radical: compact surd tick at bottom + steep vertical extender + vinculum
        let surd_h = (h * 0.32).clamp(14.0, 34.0);
        let surd_top_y = bot_y - surd_h;
        let ext = (surd_top_y - top_y).max(0.0);
        let cmds = vec![
            PathCmd::MoveTo {
                x: x + 0.5,
                y: bot_y - surd_h * 0.45,
            },
            PathCmd::LineTo {
                x: x + hook_w * 0.22,
                y: bot_y - surd_h * 0.52,
            },
            PathCmd::CurveTo {
                x1: x + hook_w * 0.34,
                y1: bot_y - surd_h * 0.24,
                x2: valley_x - hook_w * 0.05,
                y2: bot_y - surd_h * 0.08,
                x: valley_x,
                y: bot_y,
            },
            // Diagonal climb out of valley into vertical extender
            PathCmd::LineTo {
                x: rise_x - hook_w * 0.10,
                y: surd_top_y,
            },
            // Vertical extender up to vinculum corner
            PathCmd::LineTo {
                x: rise_x,
                y: top_y,
            },
            // Horizontal vinculum across radicand
            PathCmd::LineTo {
                x: rise_x + cw,
                y: top_y,
            },
        ];
        ops.push(PaintOp::StrokePath {
            cmds,
            width: sw,
            color,
        });
        (3, ext)
    };

    DelimiterAssembly {
        kind: DelimiterKind::Radical,
        width_px: hook_w + cw,
        height_px: h,
        stroke_width_px: sw,
        piece_count,
        extender_length_px: extender,
        ops,
    }
}

/// Assemble a horizontal optical `overbrace` or `underbrace` spanning `width_px`
/// using smooth cubic Bezier end hooks, center cusp, and horizontal extenders.
pub fn assemble_horizontal_brace(
    over: bool,
    x: f64,
    y: f64,
    width_px: f64,
    color: ColorRef,
) -> DelimiterAssembly {
    let w = width_px.clamp(MIN_DELIMITER_SPAN_PX, MAX_DELIMITER_SPAN_PX * 2.0);
    let sw = optical_stroke_width(w.min(MAX_DELIMITER_SPAN_PX));
    let h = (6.0 + w.sqrt() * 0.65).clamp(7.0, 18.0);
    let pad = (sw * 0.5).max(0.75);

    let (y_tip, y_bar, y_end) = if over {
        (y + pad, y + h * 0.52, y + h - pad)
    } else {
        (y + h - pad, y + h * 0.48, y + pad)
    };

    let mid_x = x + w * 0.5;
    let half = w * 0.5;
    let left_x = x + pad;
    let right_x = x + w - pad;

    let mut cmds = Vec::with_capacity(8);
    let (piece_count, extender) = if w <= MULTI_PIECE_THRESHOLD_PX {
        cmds.push(PathCmd::MoveTo {
            x: left_x,
            y: y_end,
        });
        cmds.push(PathCmd::CurveTo {
            x1: left_x,
            y1: y_bar,
            x2: left_x + half * 0.35,
            y2: y_bar,
            x: left_x + half * 0.60,
            y: y_bar,
        });
        cmds.push(PathCmd::CurveTo {
            x1: mid_x - half * 0.16,
            y1: y_bar,
            x2: mid_x,
            y2: y_bar,
            x: mid_x,
            y: y_tip,
        });
        cmds.push(PathCmd::CurveTo {
            x1: mid_x,
            y1: y_bar,
            x2: mid_x + half * 0.16,
            y2: y_bar,
            x: right_x - half * 0.60,
            y: y_bar,
        });
        cmds.push(PathCmd::CurveTo {
            x1: right_x - half * 0.35,
            y1: y_bar,
            x2: right_x,
            y2: y_bar,
            x: right_x,
            y: y_end,
        });
        (1, 0.0)
    } else {
        // 5-piece horizontal brace: left hook + left extender + center cusp + right extender + right hook
        let cap = (half * 0.25).clamp(6.0, 16.0);
        let cusp_w = (half * 0.22).clamp(6.0, 15.0);
        let x_left_ext_start = left_x + cap;
        let x_left_ext_end = (mid_x - cusp_w).max(x_left_ext_start);
        let x_right_ext_start = (mid_x + cusp_w).min(right_x - cap);
        let x_right_ext_end = right_x - cap;
        let ext = (x_left_ext_end - x_left_ext_start) + (x_right_ext_end - x_right_ext_start);

        cmds.push(PathCmd::MoveTo {
            x: left_x,
            y: y_end,
        });
        cmds.push(PathCmd::CurveTo {
            x1: left_x,
            y1: y_bar,
            x2: left_x + cap * 0.45,
            y2: y_bar,
            x: x_left_ext_start,
            y: y_bar,
        });
        cmds.push(PathCmd::LineTo {
            x: x_left_ext_end,
            y: y_bar,
        });
        cmds.push(PathCmd::CurveTo {
            x1: mid_x - cusp_w * 0.32,
            y1: y_bar,
            x2: mid_x,
            y2: y_bar,
            x: mid_x,
            y: y_tip,
        });
        cmds.push(PathCmd::CurveTo {
            x1: mid_x,
            y1: y_bar,
            x2: mid_x + cusp_w * 0.32,
            y2: y_bar,
            x: x_right_ext_start,
            y: y_bar,
        });
        cmds.push(PathCmd::LineTo {
            x: x_right_ext_end,
            y: y_bar,
        });
        cmds.push(PathCmd::CurveTo {
            x1: right_x - cap * 0.45,
            y1: y_bar,
            x2: right_x,
            y2: y_bar,
            x: right_x,
            y: y_end,
        });
        (5, ext)
    };

    DelimiterAssembly {
        kind: if over {
            DelimiterKind::Overbrace
        } else {
            DelimiterKind::Underbrace
        },
        width_px: w,
        height_px: h,
        stroke_width_px: sw,
        piece_count,
        extender_length_px: extender,
        ops: vec![PaintOp::StrokePath {
            cmds,
            width: sw,
            color,
        }],
    }
}

// ---------------------------------------------------------------------------
// Stereochemical 3D Bond Primitives (Cram / Natta projection)
// ---------------------------------------------------------------------------

/// Stereochemical bond projection types for 3D molecular diagrams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StereoBondKind {
    /// Standard in-plane single covalent bond.
    Single,
    /// Filled solid triangular wedge projecting **out of** the page toward the viewer.
    SolidWedge,
    /// Graduated hashed/wedged bars projecting **behind** the page away from the viewer.
    HashedWedge,
    /// Sinusoidal wavy bond denoting unspecified / racemic stereochemistry.
    Wavy,
    /// Parallel double covalent bond.
    Double,
    /// Parallel triple covalent bond.
    Triple,
}

/// Geometry specification for a stereochemical bond from `(x1, y1)` (narrow apex / stereocenter)
/// to `(x2, y2)` (wide base / substituent).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StereoBondSpec {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    /// Half-width at the narrow apex `(x1, y1)` (default ~0.5px).
    pub tip_half_width: f64,
    /// Half-width at the wide end `(x2, y2)` (default ~3.5px).
    pub base_half_width: f64,
    /// Number of transverse bars for [`StereoBondKind::HashedWedge`] (default 6).
    pub hash_count: usize,
    /// Stroke width for lines, hash bars, and wavy curves.
    pub stroke_width: f64,
    pub color: ColorRef,
}

impl StereoBondSpec {
    /// Create a default stereochemical bond specification between two points.
    pub fn new(x1: f64, y1: f64, x2: f64, y2: f64, color: ColorRef) -> Self {
        Self {
            x1,
            y1,
            x2,
            y2,
            tip_half_width: 0.45,
            base_half_width: 3.4,
            hash_count: 6,
            stroke_width: 1.25,
            color,
        }
    }
}

/// Render a stereochemical 3D bond primitive into Paint IR operations.
pub fn draw_stereo_bond(kind: StereoBondKind, spec: &StereoBondSpec) -> Vec<PaintOp> {
    let dx = spec.x2 - spec.x1;
    let dy = spec.y2 - spec.y1;
    let len = dx.hypot(dy);
    if len <= 1e-4 {
        return Vec::new();
    }
    // Unit tangent (ux, uy) and perpendicular normal (nx, ny)
    let ux = dx / len;
    let uy = dy / len;
    let nx = -uy;
    let ny = ux;

    match kind {
        StereoBondKind::Single => vec![PaintOp::StrokeLine {
            x1: spec.x1,
            y1: spec.y1,
            x2: spec.x2,
            y2: spec.y2,
            width: spec.stroke_width,
            color: spec.color,
            style: BorderLineKind::Solid,
        }],
        StereoBondKind::SolidWedge => {
            let tw = spec.tip_half_width.max(0.2);
            let bw = spec.base_half_width.max(tw + 0.5);
            let cmds = vec![
                PathCmd::MoveTo {
                    x: spec.x1 + nx * tw,
                    y: spec.y1 + ny * tw,
                },
                PathCmd::LineTo {
                    x: spec.x2 + nx * bw,
                    y: spec.y2 + ny * bw,
                },
                PathCmd::LineTo {
                    x: spec.x2 - nx * bw,
                    y: spec.y2 - ny * bw,
                },
                PathCmd::LineTo {
                    x: spec.x1 - nx * tw,
                    y: spec.y1 - ny * tw,
                },
                PathCmd::Close,
            ];
            vec![PaintOp::FillPath {
                cmds,
                color: spec.color,
            }]
        }
        StereoBondKind::HashedWedge => {
            let count = spec.hash_count.clamp(3, 24);
            let tw = spec.tip_half_width.max(0.35);
            let bw = spec.base_half_width.max(tw + 0.5);
            let bar_w = (spec.stroke_width * 0.92).max(0.8);
            let mut ops = Vec::with_capacity(count);
            for i in 0..count {
                let t = (i as f64 + 0.5) / (count as f64);
                let cx = spec.x1 + dx * t;
                let cy = spec.y1 + dy * t;
                let half_w = tw + (bw - tw) * t;
                ops.push(PaintOp::StrokeLine {
                    x1: cx - nx * half_w,
                    y1: cy - ny * half_w,
                    x2: cx + nx * half_w,
                    y2: cy + ny * half_w,
                    width: bar_w,
                    color: spec.color,
                    style: BorderLineKind::Solid,
                });
            }
            ops
        }
        StereoBondKind::Wavy => {
            // Smooth sinusoidal wave constructed from chained cubic Beziers
            let half_cycles = ((len / 4.5).round() as usize).clamp(4, 16);
            let amp = (spec.base_half_width * 0.72).clamp(1.6, 4.0);
            let step = len / (half_cycles as f64);
            let mut cmds = Vec::with_capacity(half_cycles + 1);
            cmds.push(PathCmd::MoveTo {
                x: spec.x1,
                y: spec.y1,
            });
            for i in 0..half_cycles {
                let s0 = (i as f64) * step;
                let s1 = ((i + 1) as f64) * step;
                let sign = if i.is_multiple_of(2) { 1.0 } else { -1.0 };
                let c1_s = s0 + step * 0.36;
                let c2_s = s0 + step * 0.64;
                let ctrl_amp = sign * amp * (4.0 / PI);
                cmds.push(PathCmd::CurveTo {
                    x1: spec.x1 + ux * c1_s + nx * ctrl_amp,
                    y1: spec.y1 + uy * c1_s + ny * ctrl_amp,
                    x2: spec.x1 + ux * c2_s + nx * ctrl_amp,
                    y2: spec.y1 + uy * c2_s + ny * ctrl_amp,
                    x: spec.x1 + ux * s1,
                    y: spec.y1 + uy * s1,
                });
            }
            vec![PaintOp::StrokePath {
                cmds,
                width: spec.stroke_width,
                color: spec.color,
            }]
        }
        StereoBondKind::Double => {
            let off = (spec.stroke_width * 1.45).max(1.6);
            vec![
                PaintOp::StrokeLine {
                    x1: spec.x1 + nx * off,
                    y1: spec.y1 + ny * off,
                    x2: spec.x2 + nx * off,
                    y2: spec.y2 + ny * off,
                    width: spec.stroke_width,
                    color: spec.color,
                    style: BorderLineKind::Solid,
                },
                PaintOp::StrokeLine {
                    x1: spec.x1 - nx * off,
                    y1: spec.y1 - ny * off,
                    x2: spec.x2 - nx * off,
                    y2: spec.y2 - ny * off,
                    width: spec.stroke_width,
                    color: spec.color,
                    style: BorderLineKind::Solid,
                },
            ]
        }
        StereoBondKind::Triple => {
            let off = (spec.stroke_width * 1.9).max(2.2);
            vec![
                PaintOp::StrokeLine {
                    x1: spec.x1,
                    y1: spec.y1,
                    x2: spec.x2,
                    y2: spec.y2,
                    width: spec.stroke_width,
                    color: spec.color,
                    style: BorderLineKind::Solid,
                },
                PaintOp::StrokeLine {
                    x1: spec.x1 + nx * off,
                    y1: spec.y1 + ny * off,
                    x2: spec.x2 + nx * off,
                    y2: spec.y2 + ny * off,
                    width: spec.stroke_width,
                    color: spec.color,
                    style: BorderLineKind::Solid,
                },
                PaintOp::StrokeLine {
                    x1: spec.x1 - nx * off,
                    y1: spec.y1 - ny * off,
                    x2: spec.x2 - nx * off,
                    y2: spec.y2 - ny * off,
                    width: spec.stroke_width,
                    color: spec.color,
                    style: BorderLineKind::Solid,
                },
            ]
        }
    }
}

/// Draw a tetrahedral stereocenter (Cram projection) at `(cx, cy)` with two in-plane bonds,
/// one front solid wedge, and one rear hashed wedge.
pub fn draw_tetrahedral_center(
    cx: f64,
    cy: f64,
    bond_length: f64,
    color: ColorRef,
) -> Vec<PaintOp> {
    let r = bond_length.max(8.0);
    let specs: [(f64, StereoBondKind); 4] = [
        (-90.0_f64.to_radians(), StereoBondKind::Single),
        (210.0_f64.to_radians(), StereoBondKind::Single),
        (330.0_f64.to_radians(), StereoBondKind::SolidWedge),
        (55.0_f64.to_radians(), StereoBondKind::HashedWedge),
    ];
    let mut ops = Vec::with_capacity(12);
    for (angle, kind) in specs {
        let spec = StereoBondSpec::new(cx, cy, cx + r * angle.cos(), cy + r * angle.sin(), color);
        ops.extend(draw_stereo_bond(kind, &spec));
    }
    ops
}
