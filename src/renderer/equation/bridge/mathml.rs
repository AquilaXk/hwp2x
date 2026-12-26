//! Complete bidirectional Hancom EqEdit v6.0 <-> W3C Presentation MathML 3.0 converter
//! with built-in OOXML OMML (`<m:oMath>`) import adapter.
//!
//! Exports valid W3C Presentation MathML 3.0 (`<math xmlns="http://www.w3.org/1998/Math/MathML"
//! display="block|inline">`) and parses Presentation MathML 3.0 and OOXML OMML back into
//! clean Hancom EqEdit v6.0 scripts via `quick-xml`.

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

use crate::error::{Hwp2xError, Result};
use crate::renderer::equation::bridge::{ast_to_eqedit, extract_roman_function};
use crate::renderer::equation::symbols::{
    is_integral_glyph, is_stacked_limit_glyph, lookup_roman_function, parse_eq_color,
};
use crate::renderer::equation::{
    BenzeneStyle, ChemRingStyle, EqDecoration, EqFontStyle, EqNode, ExtArrowDir, MAX_PARSE_DEPTH,
    MatrixColAlign, MatrixKind, PhantomKind, PileAlign, parse_equation,
};

/// MathML `<math display="...">` presentation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MathDisplayMode {
    #[default]
    Block,
    Inline,
}

impl MathDisplayMode {
    fn as_attr(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Inline => "inline",
        }
    }
}

// ============================================================================
// EqEdit -> W3C Presentation MathML 3.0
// ============================================================================

/// Convert Hancom Equation Script v6.0 into W3C Presentation MathML 3.0 (`display="block"`).
pub fn eqedit_to_mathml(script: &str) -> String {
    eqedit_to_mathml_with_display(script, MathDisplayMode::Block)
}

/// Convert Hancom Equation Script v6.0 into inline W3C Presentation MathML 3.0 (`display="inline"`).
pub fn eqedit_to_mathml_inline(script: &str) -> String {
    eqedit_to_mathml_with_display(script, MathDisplayMode::Inline)
}

/// Convert Hancom Equation Script v6.0 into W3C Presentation MathML 3.0 with explicit display mode.
pub fn eqedit_to_mathml_with_display(script: &str, display: MathDisplayMode) -> String {
    let ast = parse_equation(script);
    ast_to_mathml(&ast, display)
}

/// Serialize an [`EqNode`] AST into W3C Presentation MathML 3.0.
pub fn ast_to_mathml(node: &EqNode, display: MathDisplayMode) -> String {
    let mut out = String::new();
    out.push_str("<math xmlns=\"http://www.w3.org/1998/Math/MathML\" display=\"");
    out.push_str(display.as_attr());
    out.push_str("\">");
    emit_mathml_node(node, &mut out);
    out.push_str("</math>");
    out
}

fn emit_mathml_node(node: &EqNode, out: &mut String) {
    match node {
        EqNode::Symbol(s) => emit_symbol_mathml(s, out),
        EqNode::Text(t) => {
            out.push_str("<mtext>");
            push_xml_escaped(t, out);
            out.push_str("</mtext>");
        }
        EqNode::Space { em } => {
            out.push_str(&format!("<mspace width=\"{:.3}em\"/>", em));
        }
        EqNode::Row(items) => {
            out.push_str("<mrow>");
            for item in items {
                emit_mathml_node(item, out);
            }
            out.push_str("</mrow>");
        }
        EqNode::Frac(num, den) => {
            out.push_str("<mfrac>");
            emit_mathml_child(num, out);
            emit_mathml_child(den, out);
            out.push_str("</mfrac>");
        }
        EqNode::Atop(num, den) => {
            out.push_str("<mfrac linethickness=\"0\">");
            emit_mathml_child(num, out);
            emit_mathml_child(den, out);
            out.push_str("</mfrac>");
        }
        EqNode::Binom(top, bot) => {
            out.push_str("<mrow><mo stretchy=\"true\">(</mo><mfrac linethickness=\"0\">");
            emit_mathml_child(top, out);
            emit_mathml_child(bot, out);
            out.push_str("</mfrac><mo stretchy=\"true\">)</mo></mrow>");
        }
        EqNode::Sqrt(body) => {
            out.push_str("<msqrt>");
            emit_mathml_node(body, out);
            out.push_str("</msqrt>");
        }
        EqNode::Root(deg, body) => {
            // W3C MathML 3.0 §3.3.3: <mroot> takes <base> FIRST and <index> SECOND.
            out.push_str("<mroot>");
            emit_mathml_child(body, out);
            emit_mathml_child(deg, out);
            out.push_str("</mroot>");
        }
        EqNode::SubSup { base, sub, sup } => match (sub, sup) {
            (Some(s), Some(p)) => {
                out.push_str("<msubsup>");
                emit_mathml_child(base, out);
                emit_mathml_child(s, out);
                emit_mathml_child(p, out);
                out.push_str("</msubsup>");
            }
            (Some(s), None) => {
                out.push_str("<msub>");
                emit_mathml_child(base, out);
                emit_mathml_child(s, out);
                out.push_str("</msub>");
            }
            (None, Some(p)) => {
                out.push_str("<msup>");
                emit_mathml_child(base, out);
                emit_mathml_child(p, out);
                out.push_str("</msup>");
            }
            (None, None) => emit_mathml_node(base, out),
        },
        EqNode::PreScript { base, lsub, lsup } => {
            out.push_str("<mmultiscripts>");
            emit_mathml_child(base, out);
            out.push_str("<mprescripts/>");
            if let Some(s) = lsub {
                emit_mathml_child(s, out);
            } else {
                out.push_str("<none/>");
            }
            if let Some(p) = lsup {
                emit_mathml_child(p, out);
            } else {
                out.push_str("<none/>");
            }
            out.push_str("</mmultiscripts>");
        }
        EqNode::Limits { op, from, to } => {
            let is_int = matches!(op.as_ref(), EqNode::Symbol(s) if is_integral_glyph(s));
            if is_int {
                match (from, to) {
                    (Some(f), Some(t)) => {
                        out.push_str("<msubsup>");
                        emit_mathml_child(op, out);
                        emit_mathml_child(f, out);
                        emit_mathml_child(t, out);
                        out.push_str("</msubsup>");
                    }
                    (Some(f), None) => {
                        out.push_str("<msub>");
                        emit_mathml_child(op, out);
                        emit_mathml_child(f, out);
                        out.push_str("</msub>");
                    }
                    (None, Some(t)) => {
                        out.push_str("<msup>");
                        emit_mathml_child(op, out);
                        emit_mathml_child(t, out);
                        out.push_str("</msup>");
                    }
                    (None, None) => emit_mathml_node(op, out),
                }
            } else {
                match (from, to) {
                    (Some(f), Some(t)) => {
                        out.push_str("<munderover>");
                        emit_mathml_child(op, out);
                        emit_mathml_child(f, out);
                        emit_mathml_child(t, out);
                        out.push_str("</munderover>");
                    }
                    (Some(f), None) => {
                        out.push_str("<munder>");
                        emit_mathml_child(op, out);
                        emit_mathml_child(f, out);
                        out.push_str("</munder>");
                    }
                    (None, Some(t)) => {
                        out.push_str("<mover>");
                        emit_mathml_child(op, out);
                        emit_mathml_child(t, out);
                        out.push_str("</mover>");
                    }
                    (None, None) => emit_mathml_node(op, out),
                }
            }
        }
        EqNode::Rel { op, over, under } => match (over, under) {
            (Some(ov), Some(un)) => {
                out.push_str("<munderover>");
                emit_mathml_child(op, out);
                emit_mathml_child(un, out);
                emit_mathml_child(ov, out);
                out.push_str("</munderover>");
            }
            (Some(ov), None) => {
                out.push_str("<mover>");
                emit_mathml_child(op, out);
                emit_mathml_child(ov, out);
                out.push_str("</mover>");
            }
            (None, Some(un)) => {
                out.push_str("<munder>");
                emit_mathml_child(op, out);
                emit_mathml_child(un, out);
                out.push_str("</munder>");
            }
            (None, None) => emit_mathml_node(op, out),
        },
        EqNode::BraceAnnotation {
            over,
            body,
            annotation,
        } => {
            if *over {
                if let Some(ann) = annotation {
                    out.push_str("<mover accent=\"false\"><mover accent=\"false\">");
                    emit_mathml_child(body, out);
                    out.push_str("<mo stretchy=\"true\">\u{23DE}</mo></mover>");
                    emit_mathml_child(ann, out);
                    out.push_str("</mover>");
                } else {
                    out.push_str("<mover accent=\"false\">");
                    emit_mathml_child(body, out);
                    out.push_str("<mo stretchy=\"true\">\u{23DE}</mo></mover>");
                }
            } else if let Some(ann) = annotation {
                out.push_str("<munder accentunder=\"false\"><munder accentunder=\"false\">");
                emit_mathml_child(body, out);
                out.push_str("<mo stretchy=\"true\">\u{23DF}</mo></munder>");
                emit_mathml_child(ann, out);
                out.push_str("</munder>");
            } else {
                out.push_str("<munder accentunder=\"false\">");
                emit_mathml_child(body, out);
                out.push_str("<mo stretchy=\"true\">\u{23DF}</mo></munder>");
            }
        }
        EqNode::ExtArrow { dir, over, under } => {
            let arrow = match dir {
                ExtArrowDir::Right => "→",
                ExtArrowDir::Left => "←",
                ExtArrowDir::LeftRight => "↔",
                ExtArrowDir::DoubleRight => "⇒",
                ExtArrowDir::DoubleLeft => "⇐",
                ExtArrowDir::DoubleLeftRight => "⇔",
            };
            let arrow_el = format!("<mo stretchy=\"true\">{arrow}</mo>");
            match (over, under) {
                (Some(ov), Some(un)) => {
                    out.push_str("<munderover>");
                    out.push_str(&arrow_el);
                    emit_mathml_child(un, out);
                    emit_mathml_child(ov, out);
                    out.push_str("</munderover>");
                }
                (Some(ov), None) => {
                    out.push_str("<mover>");
                    out.push_str(&arrow_el);
                    emit_mathml_child(ov, out);
                    out.push_str("</mover>");
                }
                (None, Some(un)) => {
                    out.push_str("<munder>");
                    out.push_str(&arrow_el);
                    emit_mathml_child(un, out);
                    out.push_str("</munder>");
                }
                (None, None) => out.push_str(&arrow_el),
            }
        }
        EqNode::Delimited { left, right, body } => {
            out.push_str("<mrow>");
            if let Some(ld) = mathml_delim_glyph(left) {
                out.push_str("<mo stretchy=\"true\">");
                push_xml_escaped(ld, out);
                out.push_str("</mo>");
            }
            emit_mathml_node(body, out);
            if let Some(rd) = mathml_delim_glyph(right) {
                out.push_str("<mo stretchy=\"true\">");
                push_xml_escaped(rd, out);
                out.push_str("</mo>");
            }
            out.push_str("</mrow>");
        }
        EqNode::Matrix {
            kind,
            rows,
            col_aligns,
            row_tags,
        } => {
            let (open_delim, close_delim) = match kind {
                MatrixKind::Paren => (Some("("), Some(")")),
                MatrixKind::Bracket => (Some("["), Some("]")),
                MatrixKind::Brace => (Some("{"), Some("}")),
                MatrixKind::Det => (Some("|"), Some("|")),
                MatrixKind::Cases => (Some("{"), None),
                MatrixKind::Plain | MatrixKind::EqAlign | MatrixKind::EqAlignNumbered => {
                    (None, None)
                }
            };
            let wrap = open_delim.is_some() || close_delim.is_some();
            if wrap {
                out.push_str("<mrow>");
            }
            if let Some(ld) = open_delim {
                out.push_str("<mo stretchy=\"true\">");
                push_xml_escaped(ld, out);
                out.push_str("</mo>");
            }
            out.push_str("<mtable");
            if !col_aligns.is_empty() {
                let spec: Vec<&str> = col_aligns
                    .iter()
                    .map(|a| match a {
                        MatrixColAlign::Left => "left",
                        MatrixColAlign::Center => "center",
                        MatrixColAlign::Right => "right",
                    })
                    .collect();
                out.push_str(" columnalign=\"");
                out.push_str(&spec.join(" "));
                out.push('"');
            } else if matches!(kind, MatrixKind::Cases) {
                out.push_str(" columnalign=\"left left\"");
            } else if matches!(kind, MatrixKind::EqAlign | MatrixKind::EqAlignNumbered) {
                out.push_str(" columnalign=\"right left\"");
            }
            out.push('>');
            for (r_idx, row) in rows.iter().enumerate() {
                let tag = row_tags.get(r_idx).and_then(|t| t.as_deref());
                if let Some(label) = tag
                    && !label.is_empty()
                {
                    out.push_str("<mlabeledtr><mtd><mtext>");
                    push_xml_escaped(label, out);
                    out.push_str("</mtext></mtd>");
                    for cell in row {
                        out.push_str("<mtd>");
                        emit_mathml_node(cell, out);
                        out.push_str("</mtd>");
                    }
                    out.push_str("</mlabeledtr>");
                } else {
                    out.push_str("<mtr>");
                    for cell in row {
                        out.push_str("<mtd>");
                        emit_mathml_node(cell, out);
                        out.push_str("</mtd>");
                    }
                    out.push_str("</mtr>");
                }
            }
            out.push_str("</mtable>");
            if let Some(rd) = close_delim {
                out.push_str("<mo stretchy=\"true\">");
                push_xml_escaped(rd, out);
                out.push_str("</mo>");
            }
            if wrap {
                out.push_str("</mrow>");
            }
        }
        EqNode::Pile(items) => {
            out.push_str("<mtable columnalign=\"center\">");
            for item in items {
                out.push_str("<mtr><mtd>");
                emit_mathml_node(item, out);
                out.push_str("</mtd></mtr>");
            }
            out.push_str("</mtable>");
        }
        EqNode::AlignedPile { align, items } => {
            let align_attr = match align {
                PileAlign::Center => "center",
                PileAlign::Left => "left",
                PileAlign::Right => "right",
            };
            out.push_str("<mtable columnalign=\"");
            out.push_str(align_attr);
            out.push_str("\">");
            for item in items {
                out.push_str("<mtr><mtd>");
                emit_mathml_node(item, out);
                out.push_str("</mtd></mtr>");
            }
            out.push_str("</mtable>");
        }
        EqNode::LongDiv(divisor, dividend) => {
            out.push_str("<mrow>");
            emit_mathml_node(divisor, out);
            out.push_str("<menclose notation=\"longdiv\">");
            emit_mathml_node(dividend, out);
            out.push_str("</menclose></mrow>");
        }
        EqNode::Ladder { rows, .. } => {
            out.push_str("<mtable>");
            for row in rows {
                out.push_str("<mtr>");
                for cell in row {
                    out.push_str("<mtd>");
                    emit_mathml_node(cell, out);
                    out.push_str("</mtd>");
                }
                out.push_str("</mtr>");
            }
            out.push_str("</mtable>");
        }
        EqNode::Benzene {
            style,
            substituents,
        } => {
            let label = match style {
                BenzeneStyle::Circle => "benzene(circle)",
                BenzeneStyle::AlternatingBonds => "benzene",
            };
            out.push_str("<mtext>");
            out.push_str(label);
            if !substituents.is_empty() {
                out.push('[');
                for (i, (idx, sub)) in substituents.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&format!("{idx}="));
                    push_xml_escaped(&ast_to_eqedit(sub), out);
                }
                out.push(']');
            }
            out.push_str("</mtext>");
        }
        EqNode::ChemRing {
            sides,
            style,
            substituents,
        } => {
            let style_str = match style {
                ChemRingStyle::Plain => "plain",
                ChemRingStyle::AlternatingBonds => "aromatic",
                ChemRingStyle::Circle => "circle",
            };
            out.push_str("<mtext>");
            out.push_str(&format!("ring({sides},{style_str})"));
            if !substituents.is_empty() {
                out.push('[');
                for (i, (idx, sub)) in substituents.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&format!("{idx}="));
                    push_xml_escaped(&ast_to_eqedit(sub), out);
                }
                out.push(']');
            }
            out.push_str("</mtext>");
        }
        EqNode::Decorated { kind, body } => match kind {
            EqDecoration::Box => {
                out.push_str("<menclose notation=\"box\">");
                emit_mathml_node(body, out);
                out.push_str("</menclose>");
            }
            EqDecoration::Cancel => {
                out.push_str("<menclose notation=\"updiagonalstrike\">");
                emit_mathml_node(body, out);
                out.push_str("</menclose>");
            }
            EqDecoration::Prime => {
                out.push_str("<msup>");
                emit_mathml_child(body, out);
                out.push_str("<mo>′</mo></msup>");
            }
            EqDecoration::Dprime => {
                out.push_str("<msup>");
                emit_mathml_child(body, out);
                out.push_str("<mo>″</mo></msup>");
            }
            EqDecoration::Tprime => {
                out.push_str("<msup>");
                emit_mathml_child(body, out);
                out.push_str("<mo>‴</mo></msup>");
            }
            EqDecoration::Under | EqDecoration::Underline => {
                out.push_str("<munder accentunder=\"false\">");
                emit_mathml_child(body, out);
                out.push_str("<mo stretchy=\"true\">_</mo></munder>");
            }
            EqDecoration::Overline => {
                out.push_str("<mover accent=\"false\">");
                emit_mathml_child(body, out);
                out.push_str("<mo stretchy=\"true\">‾</mo></mover>");
            }
            _ => {
                let accent = match kind {
                    EqDecoration::Hat => "^",
                    EqDecoration::Bar => "¯",
                    EqDecoration::Vec => "→",
                    EqDecoration::Tilde => "~",
                    EqDecoration::Dot => "˙",
                    EqDecoration::Ddot => "¨",
                    EqDecoration::Check => "ˇ",
                    EqDecoration::Acute => "´",
                    EqDecoration::Grave => "`",
                    EqDecoration::Breve => "˘",
                    EqDecoration::Arch => "⌢",
                    EqDecoration::Dyad => "↔",
                    EqDecoration::Under
                    | EqDecoration::Underline
                    | EqDecoration::Overline
                    | EqDecoration::Box
                    | EqDecoration::Cancel
                    | EqDecoration::Prime
                    | EqDecoration::Dprime
                    | EqDecoration::Tprime => unreachable!(),
                };
                out.push_str("<mover accent=\"true\">");
                emit_mathml_child(body, out);
                out.push_str("<mo>");
                push_xml_escaped(accent, out);
                out.push_str("</mo></mover>");
            }
        },
        EqNode::Styled { style, body } => {
            if let Some(func) = extract_roman_function(node) {
                out.push_str("<mi mathvariant=\"normal\">");
                push_xml_escaped(func, out);
                out.push_str("</mi>");
                return;
            }
            let variant = match style {
                EqFontStyle::Default => {
                    emit_mathml_node(body, out);
                    return;
                }
                EqFontStyle::Bold => "bold",
                EqFontStyle::Roman => "normal",
                EqFontStyle::Italic => "italic",
                EqFontStyle::SansSerif => "sans-serif",
                EqFontStyle::Monospace => "monospace",
                EqFontStyle::Calligraphic => "script",
                EqFontStyle::Fraktur => "fraktur",
                EqFontStyle::Blackboard => "double-struck",
            };
            out.push_str("<mstyle mathvariant=\"");
            out.push_str(variant);
            out.push_str("\">");
            emit_mathml_node(body, out);
            out.push_str("</mstyle>");
        }
        EqNode::Colored { color, body } => {
            out.push_str("<mstyle mathcolor=\"");
            out.push_str(&color.to_css_hex());
            out.push_str("\">");
            emit_mathml_node(body, out);
            out.push_str("</mstyle>");
        }
        EqNode::Scaled { scale, body } => {
            let pct = (*scale * 100.0).round() as i64;
            out.push_str(&format!("<mstyle mathsize=\"{pct}%\">"));
            emit_mathml_node(body, out);
            out.push_str("</mstyle>");
        }
        EqNode::Phantom { kind, body } => match kind {
            PhantomKind::Full => {
                out.push_str("<mphantom>");
                emit_mathml_node(body, out);
                out.push_str("</mphantom>");
            }
            PhantomKind::Horizontal => {
                out.push_str("<mpadded height=\"0\" depth=\"0\"><mphantom>");
                emit_mathml_node(body, out);
                out.push_str("</mphantom></mpadded>");
            }
            PhantomKind::Vertical => {
                out.push_str("<mpadded width=\"0\"><mphantom>");
                emit_mathml_node(body, out);
                out.push_str("</mphantom></mpadded>");
            }
        },
    }
}

/// Emit a child guaranteed to be a single MathML element (wrapping empty symbols in `<mrow/>`).
fn emit_mathml_child(node: &EqNode, out: &mut String) {
    if matches!(node, EqNode::Symbol(s) if s.is_empty()) {
        out.push_str("<mrow/>");
    } else {
        emit_mathml_node(node, out);
    }
}

fn emit_symbol_mathml(sym: &str, out: &mut String) {
    if sym.is_empty() {
        out.push_str("<mrow/>");
        return;
    }
    if is_numeric_literal(sym) {
        out.push_str("<mn>");
        push_xml_escaped(sym, out);
        out.push_str("</mn>");
        return;
    }
    if sym == "-" {
        out.push_str("<mo>−</mo>");
        return;
    }
    if is_mathml_operator(sym) {
        out.push_str("<mo>");
        push_xml_escaped(sym, out);
        out.push_str("</mo>");
        return;
    }
    out.push_str("<mi>");
    push_xml_escaped(sym, out);
    out.push_str("</mi>");
}

fn is_numeric_literal(s: &str) -> bool {
    let mut has_digit = false;
    let mut seen_dot = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            has_digit = true;
        } else if ch == '.' && !seen_dot {
            seen_dot = true;
        } else {
            return false;
        }
    }
    has_digit
}

fn is_mathml_operator(s: &str) -> bool {
    if matches!(
        s,
        "+" | "-"
            | "−"
            | "="
            | "<"
            | ">"
            | ","
            | ";"
            | ":"
            | "!"
            | "/"
            | "*"
            | "("
            | ")"
            | "["
            | "]"
            | "{"
            | "}"
            | "|"
            | "‖"
            | "lim"
            | "Lim"
            | "lim sup"
            | "lim inf"
    ) {
        return true;
    }
    if is_stacked_limit_glyph(s) || is_integral_glyph(s) {
        return true;
    }
    if s.chars().count() == 1
        && let Some(ch) = s.chars().next()
    {
        return matches!(
            ch,
            '±' | '∓'
                | '×'
                | '·'
                | '÷'
                | '∗'
                | '⋆'
                | '∘'
                | '•'
                | '⊕'
                | '⊖'
                | '⊗'
                | '⊘'
                | '⊙'
                | '†'
                | '‡'
                | '⨿'
                | '≀'
                | '∖'
                | '◇'
                | '△'
                | '▽'
                | '≠'
                | '≤'
                | '≥'
                | '≈'
                | '≡'
                | '∼'
                | '≃'
                | '≅'
                | '∝'
                | '≪'
                | '≫'
                | '≺'
                | '≻'
                | '≼'
                | '≽'
                | '⊥'
                | '⊤'
                | '∥'
                | '∣'
                | '∤'
                | '⊨'
                | '⊢'
                | '⊣'
                | '≍'
                | '≐'
                | '⋈'
                | '⌣'
                | '⌢'
                | '≮'
                | '≯'
                | '≰'
                | '≱'
                | '∌'
                | '⊄'
                | '⊅'
                | '≢'
                | '≉'
                | '≁'
                | '≄'
                | '≇'
                | '∦'
                | '∀'
                | '∃'
                | '∄'
                | '∈'
                | '∉'
                | '∋'
                | '⊂'
                | '⊃'
                | '⊆'
                | '⊇'
                | '⊈'
                | '⊉'
                | '⊏'
                | '⊐'
                | '⊑'
                | '⊒'
                | '∪'
                | '∩'
                | '⊔'
                | '⊓'
                | '¬'
                | '∧'
                | '∨'
                | '∴'
                | '∵'
                | '→'
                | '←'
                | '↔'
                | '⇒'
                | '⇐'
                | '⇔'
                | '↑'
                | '↓'
                | '↕'
                | '⇑'
                | '⇓'
                | '⇕'
                | '↦'
                | '↗'
                | '↘'
                | '↙'
                | '↖'
                | '↩'
                | '↪'
                | '⇀'
                | '⇁'
                | '↼'
                | '↽'
                | '⟶'
                | '⟵'
                | '⟷'
                | '⟹'
                | '⟸'
                | '⟺'
                | '∂'
                | '∇'
                | '⟨'
                | '⟩'
                | '⌊'
                | '⌋'
                | '⌈'
                | '⌉'
                | '⋯'
                | '…'
                | '⋮'
                | '⋱'
                | '′'
                | '″'
                | '‴'
        );
    }
    false
}

fn mathml_delim_glyph(d: &str) -> Option<&'static str> {
    match d {
        "." | "" => None,
        "(" => Some("("),
        ")" => Some(")"),
        "[" => Some("["),
        "]" => Some("]"),
        "{" | "\\{" | "lbrace" => Some("{"),
        "}" | "\\}" | "rbrace" => Some("}"),
        "|" | "vert" => Some("|"),
        "||" | "‖" | "dvert" | "\\|" => Some("‖"),
        "langle" | "⟨" => Some("⟨"),
        "rangle" | "⟩" => Some("⟩"),
        "lfloor" | "⌊" => Some("⌊"),
        "rfloor" | "⌋" => Some("⌋"),
        "lceil" | "⌈" => Some("⌈"),
        "rceil" | "⌉" => Some("⌉"),
        "/" => Some("/"),
        "\\" | "backslash" => Some("\\"),
        _ => None,
    }
}

fn push_xml_escaped(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
}

// ============================================================================
// W3C Presentation MathML 3.0 & OOXML OMML -> EqEdit
// ============================================================================

/// Parse Presentation MathML 3.0 (or OOXML OMML `<m:oMath>`) XML into Hancom EqEdit v6.0 script.
pub fn mathml_to_eqedit(xml: &str) -> Result<String> {
    let ast = mathml_to_ast(xml)?;
    Ok(ast_to_eqedit(&ast))
}

/// Parse Presentation MathML 3.0 (or OOXML OMML `<m:oMath>`) XML into an [`EqNode`] AST.
pub fn mathml_to_ast(xml: &str) -> Result<EqNode> {
    let root = parse_xml_dom(xml)?;
    if matches!(root.local_name.as_str(), "oMath" | "oMathPara") {
        Ok(convert_omml_node(&root, 0))
    } else {
        Ok(convert_mathml_node(&root, 0))
    }
}

/// Parse OOXML OMML (`<m:oMath>` / `<m:oMathPara>`) XML into Hancom EqEdit v6.0 script.
pub fn omml_to_eqedit(xml: &str) -> Result<String> {
    let ast = omml_to_ast(xml)?;
    Ok(ast_to_eqedit(&ast))
}

/// Parse OOXML OMML (`<m:oMath>` / `<m:oMathPara>`) XML into an [`EqNode`] AST.
pub fn omml_to_ast(xml: &str) -> Result<EqNode> {
    let root = parse_xml_dom(xml)?;
    Ok(convert_omml_node(&root, 0))
}

#[derive(Debug, Clone)]
struct XmlElement {
    local_name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlElement>,
    text: String,
}

impl XmlElement {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    fn child(&self, name: &str) -> Option<&XmlElement> {
        self.children.iter().find(|c| c.local_name == name)
    }

    fn all_text(&self) -> String {
        let mut buf = self.text.clone();
        for c in &self.children {
            buf.push_str(&c.all_text());
        }
        buf
    }
}

fn local_xml_name(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    match s.rsplit_once(':') {
        Some((_, local)) => local.to_string(),
        None => s.into_owned(),
    }
}

fn parse_attrs(start: &BytesStart<'_>) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    for attr in start.attributes().flatten() {
        let key = local_xml_name(attr.key.as_ref().as_bytes());
        let val = match attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
            Ok(v) => v.into_owned(),
            Err(_) => decode_mathml_entities(attr.value.as_ref()),
        };
        attrs.push((key, val));
    }
    attrs
}

fn parse_xml_dom(xml: &str) -> Result<XmlElement> {
    let trimmed = xml.trim();
    if trimmed.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Empty MathML/OMML XML input".to_string(),
        ));
    }
    let mut reader = Reader::from_str(trimmed);
    reader.config_mut().trim_text(false);
    // Allow unescaped or custom MathML named entities without aborting reader
    reader.config_mut().check_end_names = true;

    let mut stack: Vec<XmlElement> = Vec::new();
    let mut root: Option<XmlElement> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                if stack.len() >= MAX_PARSE_DEPTH {
                    return Err(Hwp2xError::InvalidFormat(
                        "MathML/OMML nesting depth exceeds maximum".to_string(),
                    ));
                }
                let el = XmlElement {
                    local_name: local_xml_name(e.name().as_ref().as_bytes()),
                    attrs: parse_attrs(&e),
                    children: Vec::new(),
                    text: String::new(),
                };
                stack.push(el);
            }
            Ok(Event::Empty(e)) => {
                let el = XmlElement {
                    local_name: local_xml_name(e.name().as_ref().as_bytes()),
                    attrs: parse_attrs(&e),
                    children: Vec::new(),
                    text: String::new(),
                };
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(el);
                } else {
                    root = Some(el);
                }
            }
            Ok(Event::Text(e)) => {
                if let Some(cur) = stack.last_mut() {
                    cur.text.push_str(e.as_ref());
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if let Some(cur) = stack.last_mut() {
                    if let Some(resolved) = crate::zip_util::resolve_xml_general_ref(&e) {
                        cur.text.push_str(&resolved);
                    } else {
                        let entity = format!("&{};", e.as_ref());
                        cur.text.push_str(&decode_mathml_entities(&entity));
                    }
                }
            }
            Ok(Event::CData(e)) => {
                if let Some(cur) = stack.last_mut() {
                    cur.text.push_str(e.as_ref());
                }
            }
            Ok(Event::End(_)) => {
                let Some(done) = stack.pop() else {
                    return Err(Hwp2xError::InvalidFormat(
                        "Unexpected closing tag in MathML/OMML".to_string(),
                    ));
                };
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(done);
                } else {
                    root = Some(done);
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(Hwp2xError::Xml(err)),
            _ => {}
        }
    }

    if !stack.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Unclosed XML element in MathML/OMML".to_string(),
        ));
    }

    root.ok_or_else(|| {
        Hwp2xError::InvalidFormat("No root element found in MathML/OMML XML".to_string())
    })
}

fn decode_mathml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let name = &after[..semi];
            if let Some(resolved) = resolve_entity(name) {
                out.push_str(&resolved);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn resolve_entity(name: &str) -> Option<String> {
    if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
        let code = u32::from_str_radix(hex, 16).ok()?;
        return char::from_u32(code).map(|c| c.to_string());
    }
    if let Some(dec) = name.strip_prefix('#') {
        let code = dec.parse::<u32>().ok()?;
        return char::from_u32(code).map(|c| c.to_string());
    }
    let s = match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "minus" => "−",
        "plusmn" | "pm" => "±",
        "times" => "×",
        "divide" | "div" => "÷",
        "middot" | "centerdot" => "·",
        "le" | "leq" => "≤",
        "ge" | "geq" => "≥",
        "ne" | "neq" => "≠",
        "asymp" | "approx" => "≈",
        "equiv" => "≡",
        "infin" | "infty" => "∞",
        "sum" => "∑",
        "prod" => "∏",
        "int" => "∫",
        "part" | "partial" => "∂",
        "nabla" => "∇",
        "forall" => "∀",
        "exist" | "exists" => "∃",
        "isin" | "in" => "∈",
        "notin" => "∉",
        "sub" | "subset" => "⊂",
        "sup" | "supset" => "⊃",
        "sube" | "subseteq" => "⊆",
        "supe" | "supseteq" => "⊇",
        "cup" => "∪",
        "cap" => "∩",
        "empty" | "emptyset" => "∅",
        "rarr" | "rightarrow" => "→",
        "larr" | "leftarrow" => "←",
        "harr" | "leftrightarrow" => "↔",
        "rArr" | "Rightarrow" => "⇒",
        "lArr" | "Leftarrow" => "⇐",
        "hArr" | "Leftrightarrow" => "⇔",
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" => "θ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "pi" => "π",
        "rho" => "ρ",
        "sigma" => "σ",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        "prime" => "′",
        "Prime" => "″",
        "hellip" => "…",
        "ApplyFunction" | "InvisibleTimes" | "InvisibleComma" => "",
        _ => return None,
    };
    Some(s.to_string())
}

fn convert_mathml_node(el: &XmlElement, depth: usize) -> EqNode {
    if depth >= MAX_PARSE_DEPTH {
        return EqNode::Symbol(String::new());
    }
    match el.local_name.as_str() {
        "math" | "merror" => convert_mathml_children(&el.children, depth + 1),
        "semantics" => {
            if let Some(first) = el.children.first() {
                convert_mathml_node(first, depth + 1)
            } else {
                EqNode::Symbol(String::new())
            }
        }
        "mrow" => convert_mrow(&el.children, depth + 1),
        "mi" => {
            let txt = clean_token_text(&el.text);
            let node = if let Some(func) = lookup_roman_function(&txt) {
                EqNode::Styled {
                    style: EqFontStyle::Roman,
                    body: Box::new(EqNode::Symbol(func.to_string())),
                }
            } else {
                EqNode::Symbol(txt)
            };
            apply_mathml_style_attrs(el, node)
        }
        "mn" => {
            let txt = clean_token_text(&el.text);
            apply_mathml_style_attrs(el, EqNode::Symbol(txt))
        }
        "mo" => {
            let raw = clean_token_text(&el.text);
            let sym = match raw.as_str() {
                "−" => "-".to_string(),
                "\u{2061}" | "\u{2062}" | "\u{2063}" | "\u{2064}" => return EqNode::Row(Vec::new()),
                _ => raw,
            };
            apply_mathml_style_attrs(el, EqNode::Symbol(sym))
        }
        "mtext" | "ms" => {
            let t = el.text.trim_matches('\n').to_string();
            apply_mathml_style_attrs(el, EqNode::Text(t))
        }
        "mspace" => {
            let em = el.attr("width").and_then(parse_mathml_em).unwrap_or(0.25);
            EqNode::Space { em }
        }
        "mfrac" => {
            let num = el
                .children
                .first()
                .map(|c| convert_mathml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let den = el
                .children
                .get(1)
                .map(|c| convert_mathml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let is_zero_line = el
                .attr("linethickness")
                .is_some_and(|v| v.trim() == "0" || v.trim() == "0px" || v.trim() == "0pt");
            if is_zero_line {
                EqNode::Atop(Box::new(num), Box::new(den))
            } else {
                EqNode::Frac(Box::new(num), Box::new(den))
            }
        }
        "msqrt" => {
            let body = convert_mathml_children(&el.children, depth + 1);
            EqNode::Sqrt(Box::new(body))
        }
        "mroot" => {
            // W3C MathML 3.0 §3.3.3: child 0 = base, child 1 = index.
            let body = el
                .children
                .first()
                .map(|c| convert_mathml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let deg = el
                .children
                .get(1)
                .map(|c| convert_mathml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            EqNode::Root(Box::new(deg), Box::new(body))
        }
        "msub" => {
            let base = el
                .children
                .first()
                .map(|c| convert_mathml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let sub = el
                .children
                .get(1)
                .map(|c| convert_mathml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            if is_limit_target(&base) {
                EqNode::Limits {
                    op: Box::new(base),
                    from: Some(Box::new(sub)),
                    to: None,
                }
            } else {
                EqNode::SubSup {
                    base: Box::new(base),
                    sub: Some(Box::new(sub)),
                    sup: None,
                }
            }
        }
        "msup" => {
            let base = el
                .children
                .first()
                .map(|c| convert_mathml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let sup = el
                .children
                .get(1)
                .map(|c| convert_mathml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            if let EqNode::Symbol(ref s) = sup {
                match s.as_str() {
                    "′" => {
                        return EqNode::Decorated {
                            kind: EqDecoration::Prime,
                            body: Box::new(base),
                        };
                    }
                    "″" => {
                        return EqNode::Decorated {
                            kind: EqDecoration::Dprime,
                            body: Box::new(base),
                        };
                    }
                    "‴" => {
                        return EqNode::Decorated {
                            kind: EqDecoration::Tprime,
                            body: Box::new(base),
                        };
                    }
                    _ => {}
                }
            }
            if is_limit_target(&base) {
                EqNode::Limits {
                    op: Box::new(base),
                    from: None,
                    to: Some(Box::new(sup)),
                }
            } else {
                EqNode::SubSup {
                    base: Box::new(base),
                    sub: None,
                    sup: Some(Box::new(sup)),
                }
            }
        }
        "msubsup" => {
            let base = el
                .children
                .first()
                .map(|c| convert_mathml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let sub = el
                .children
                .get(1)
                .map(|c| convert_mathml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let sup = el
                .children
                .get(2)
                .map(|c| convert_mathml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            if is_limit_target(&base) {
                EqNode::Limits {
                    op: Box::new(base),
                    from: Some(Box::new(sub)),
                    to: Some(Box::new(sup)),
                }
            } else {
                EqNode::SubSup {
                    base: Box::new(base),
                    sub: Some(Box::new(sub)),
                    sup: Some(Box::new(sup)),
                }
            }
        }
        "mmultiscripts" => convert_mmultiscripts(&el.children, depth + 1),
        "munder" => convert_munder(el, depth + 1),
        "mover" => convert_mover(el, depth + 1),
        "munderover" => convert_munderover(el, depth + 1),
        "mfenced" => convert_mfenced(el, depth + 1),
        "mtable" => convert_mtable(el, MatrixKind::Plain, depth + 1),
        "mstyle" => {
            let body = convert_mathml_children(&el.children, depth + 1);
            apply_mathml_style_attrs(el, body)
        }
        "mphantom" => EqNode::Phantom {
            kind: PhantomKind::Full,
            body: Box::new(convert_mathml_children(&el.children, depth + 1)),
        },
        "mpadded" => {
            if el.children.len() == 1 && el.children[0].local_name == "mphantom" {
                let inner = convert_mathml_children(&el.children[0].children, depth + 1);
                let kind = if el.attr("width") == Some("0") {
                    PhantomKind::Vertical
                } else if el.attr("height") == Some("0") || el.attr("depth") == Some("0") {
                    PhantomKind::Horizontal
                } else {
                    PhantomKind::Full
                };
                EqNode::Phantom {
                    kind,
                    body: Box::new(inner),
                }
            } else {
                convert_mathml_children(&el.children, depth + 1)
            }
        }
        "menclose" => {
            let notation = el
                .attr("notation")
                .unwrap_or("longdiv")
                .to_ascii_lowercase();
            let body = convert_mathml_children(&el.children, depth + 1);
            if notation.contains("longdiv") {
                EqNode::LongDiv(Box::new(EqNode::Symbol(String::new())), Box::new(body))
            } else if notation.contains("strike") {
                EqNode::Decorated {
                    kind: EqDecoration::Cancel,
                    body: Box::new(body),
                }
            } else if notation.contains("radical") {
                EqNode::Sqrt(Box::new(body))
            } else if notation.contains("top") && !notation.contains("bottom") {
                EqNode::Decorated {
                    kind: EqDecoration::Overline,
                    body: Box::new(body),
                }
            } else if notation.contains("bottom") && !notation.contains("top") {
                EqNode::Decorated {
                    kind: EqDecoration::Underline,
                    body: Box::new(body),
                }
            } else {
                EqNode::Decorated {
                    kind: EqDecoration::Box,
                    body: Box::new(body),
                }
            }
        }
        "none" => EqNode::Symbol(String::new()),
        _ => convert_mathml_children(&el.children, depth + 1),
    }
}

fn convert_mrow(children: &[XmlElement], depth: usize) -> EqNode {
    if children.is_empty() {
        return EqNode::Symbol(String::new());
    }
    // Pattern 1: `<mrow><mo stretchy="true">(</mo><mfrac linethickness="0">...</mfrac><mo stretchy="true">)</mo></mrow>` -> Binom
    if children.len() == 3
        && is_stretchy_fence(&children[0], "(")
        && children[1].local_name == "mfrac"
        && children[1]
            .attr("linethickness")
            .is_some_and(|v| v.trim() == "0")
        && is_stretchy_fence(&children[2], ")")
        && let EqNode::Atop(num, den) = convert_mathml_node(&children[1], depth + 1)
    {
        return EqNode::Binom(num, den);
    }

    // Pattern 2: `<mrow><mo stretchy="true">open</mo><mtable>...</mtable><mo stretchy="true">close</mo></mrow>` -> Fenced Matrix
    if children.len() == 3
        && children[1].local_name == "mtable"
        && let (Some(open), Some(close)) = (
            stretchy_fence_text(&children[0]),
            stretchy_fence_text(&children[2]),
        )
    {
        let kind = match (open.as_str(), close.as_str()) {
            ("(", ")") => Some(MatrixKind::Paren),
            ("[", "]") => Some(MatrixKind::Bracket),
            ("{", "}") => Some(MatrixKind::Brace),
            ("|", "|") => Some(MatrixKind::Det),
            _ => None,
        };
        if let Some(mk) = kind {
            return convert_mtable(&children[1], mk, depth + 1);
        }
    }

    // Pattern 3: `<mrow><mo stretchy="true">{</mo><mtable>...</mtable></mrow>` -> Cases
    if children.len() == 2
        && is_stretchy_fence(&children[0], "{")
        && children[1].local_name == "mtable"
    {
        return convert_mtable(&children[1], MatrixKind::Cases, depth + 1);
    }

    // Pattern 4: `<mrow>divisor<menclose notation="longdiv">dividend</menclose></mrow>` -> LongDiv
    if children.len() == 2
        && children[1].local_name == "menclose"
        && children[1]
            .attr("notation")
            .is_some_and(|n| n.to_ascii_lowercase().contains("longdiv"))
    {
        let divisor = convert_mathml_node(&children[0], depth + 1);
        let dividend = convert_mathml_children(&children[1].children, depth + 1);
        return EqNode::LongDiv(Box::new(divisor), Box::new(dividend));
    }

    // Pattern 5: General `<mrow><mo stretchy="true">L</mo> ... <mo stretchy="true">R</mo></mrow>`
    if children.len() >= 2
        && let (Some(open), Some(close)) = (
            stretchy_fence_text(&children[0]),
            stretchy_fence_text(&children[children.len() - 1]),
        )
        && is_matching_delim_pair(&open, &close)
    {
        let inner = convert_mathml_children(&children[1..children.len() - 1], depth + 1);
        return EqNode::Delimited {
            left: normalize_mathml_delim(&open),
            right: normalize_mathml_delim(&close),
            body: Box::new(inner),
        };
    }

    convert_mathml_children(children, depth + 1)
}

fn convert_mmultiscripts(children: &[XmlElement], depth: usize) -> EqNode {
    if children.is_empty() {
        return EqNode::Symbol(String::new());
    }
    let mut node = convert_mathml_node(&children[0], depth + 1);
    let mut post_sub: Option<Box<EqNode>> = None;
    let mut post_sup: Option<Box<EqNode>> = None;
    let mut pre_sub: Option<Box<EqNode>> = None;
    let mut pre_sup: Option<Box<EqNode>> = None;

    let mut idx = 1usize;
    let mut in_pre = false;
    while idx < children.len() {
        if children[idx].local_name == "mprescripts" {
            in_pre = true;
            idx += 1;
            continue;
        }
        let sub_el = children.get(idx);
        let sup_el = children.get(idx + 1);
        let sub_node = sub_el.and_then(|e| {
            if e.local_name == "none" {
                None
            } else {
                Some(Box::new(convert_mathml_node(e, depth + 1)))
            }
        });
        let sup_node = sup_el.and_then(|e| {
            if e.local_name == "none" {
                None
            } else {
                Some(Box::new(convert_mathml_node(e, depth + 1)))
            }
        });
        if in_pre {
            if pre_sub.is_none() {
                pre_sub = sub_node;
            }
            if pre_sup.is_none() {
                pre_sup = sup_node;
            }
        } else {
            if post_sub.is_none() {
                post_sub = sub_node;
            }
            if post_sup.is_none() {
                post_sup = sup_node;
            }
        }
        idx += 2;
    }

    if pre_sub.is_some() || pre_sup.is_some() {
        node = EqNode::PreScript {
            base: Box::new(node),
            lsub: pre_sub,
            lsup: pre_sup,
        };
    }
    if post_sub.is_some() || post_sup.is_some() {
        node = EqNode::SubSup {
            base: Box::new(node),
            sub: post_sub,
            sup: post_sup,
        };
    }
    node
}

fn convert_mover(el: &XmlElement, depth: usize) -> EqNode {
    let base_el = el.children.first();
    let over_el = el.children.get(1);
    let (Some(b_el), Some(o_el)) = (base_el, over_el) else {
        return convert_mathml_children(&el.children, depth + 1);
    };

    // Nested overbrace with annotation: `<mover><mover>body<mo>⏞</mo></mover>ann</mover>`
    if b_el.local_name == "mover"
        && b_el.children.len() == 2
        && clean_token_text(&b_el.children[1].text) == "\u{23DE}"
    {
        let body = convert_mathml_node(&b_el.children[0], depth + 1);
        let ann = convert_mathml_node(o_el, depth + 1);
        return EqNode::BraceAnnotation {
            over: true,
            body: Box::new(body),
            annotation: Some(Box::new(ann)),
        };
    }

    let over_txt = clean_token_text(&o_el.text);
    // Bare overbrace: `<mover>body<mo>⏞</mo></mover>`
    if o_el.local_name == "mo" && over_txt == "\u{23DE}" {
        let body = convert_mathml_node(b_el, depth + 1);
        return EqNode::BraceAnnotation {
            over: true,
            body: Box::new(body),
            annotation: None,
        };
    }

    // Accent / overline detection
    if o_el.local_name == "mo"
        && let Some(deco) = mathml_over_accent(&over_txt)
    {
        let body = convert_mathml_node(b_el, depth + 1);
        return EqNode::Decorated {
            kind: deco,
            body: Box::new(body),
        };
    }

    // Extensible labeled arrow
    if b_el.local_name == "mo"
        && b_el.attr("stretchy") == Some("true")
        && let Some(dir) = mathml_ext_arrow_dir(&clean_token_text(&b_el.text))
    {
        let over = convert_mathml_node(o_el, depth + 1);
        return EqNode::ExtArrow {
            dir,
            over: Some(Box::new(over)),
            under: None,
        };
    }

    let base = convert_mathml_node(b_el, depth + 1);
    let over = convert_mathml_node(o_el, depth + 1);
    if is_limit_target(&base) {
        EqNode::Limits {
            op: Box::new(base),
            from: None,
            to: Some(Box::new(over)),
        }
    } else {
        EqNode::Rel {
            op: Box::new(base),
            over: Some(Box::new(over)),
            under: None,
        }
    }
}

fn convert_munder(el: &XmlElement, depth: usize) -> EqNode {
    let base_el = el.children.first();
    let under_el = el.children.get(1);
    let (Some(b_el), Some(u_el)) = (base_el, under_el) else {
        return convert_mathml_children(&el.children, depth + 1);
    };

    // Nested underbrace with annotation: `<munder><munder>body<mo>⏟</mo></munder>ann</munder>`
    if b_el.local_name == "munder"
        && b_el.children.len() == 2
        && clean_token_text(&b_el.children[1].text) == "\u{23DF}"
    {
        let body = convert_mathml_node(&b_el.children[0], depth + 1);
        let ann = convert_mathml_node(u_el, depth + 1);
        return EqNode::BraceAnnotation {
            over: false,
            body: Box::new(body),
            annotation: Some(Box::new(ann)),
        };
    }

    let under_txt = clean_token_text(&u_el.text);
    if u_el.local_name == "mo" && under_txt == "\u{23DF}" {
        let body = convert_mathml_node(b_el, depth + 1);
        return EqNode::BraceAnnotation {
            over: false,
            body: Box::new(body),
            annotation: None,
        };
    }

    if u_el.local_name == "mo" && matches!(under_txt.as_str(), "_" | "\u{0332}" | "‾") {
        let body = convert_mathml_node(b_el, depth + 1);
        return EqNode::Decorated {
            kind: EqDecoration::Underline,
            body: Box::new(body),
        };
    }

    if b_el.local_name == "mo"
        && b_el.attr("stretchy") == Some("true")
        && let Some(dir) = mathml_ext_arrow_dir(&clean_token_text(&b_el.text))
    {
        let under = convert_mathml_node(u_el, depth + 1);
        return EqNode::ExtArrow {
            dir,
            over: None,
            under: Some(Box::new(under)),
        };
    }

    let base = convert_mathml_node(b_el, depth + 1);
    let under = convert_mathml_node(u_el, depth + 1);
    if is_limit_target(&base) {
        EqNode::Limits {
            op: Box::new(base),
            from: Some(Box::new(under)),
            to: None,
        }
    } else {
        EqNode::Rel {
            op: Box::new(base),
            over: None,
            under: Some(Box::new(under)),
        }
    }
}

fn convert_munderover(el: &XmlElement, depth: usize) -> EqNode {
    let (Some(b_el), Some(u_el), Some(o_el)) =
        (el.children.first(), el.children.get(1), el.children.get(2))
    else {
        return convert_mathml_children(&el.children, depth + 1);
    };

    if b_el.local_name == "mo"
        && b_el.attr("stretchy") == Some("true")
        && let Some(dir) = mathml_ext_arrow_dir(&clean_token_text(&b_el.text))
    {
        let under = convert_mathml_node(u_el, depth + 1);
        let over = convert_mathml_node(o_el, depth + 1);
        return EqNode::ExtArrow {
            dir,
            over: Some(Box::new(over)),
            under: Some(Box::new(under)),
        };
    }

    let base = convert_mathml_node(b_el, depth + 1);
    let under = convert_mathml_node(u_el, depth + 1);
    let over = convert_mathml_node(o_el, depth + 1);
    if is_limit_target(&base) {
        EqNode::Limits {
            op: Box::new(base),
            from: Some(Box::new(under)),
            to: Some(Box::new(over)),
        }
    } else {
        EqNode::Rel {
            op: Box::new(base),
            over: Some(Box::new(over)),
            under: Some(Box::new(under)),
        }
    }
}

fn convert_mfenced(el: &XmlElement, depth: usize) -> EqNode {
    let open = el.attr("open").unwrap_or("(");
    let close = el.attr("close").unwrap_or(")");
    let seps: Vec<char> = el
        .attr("separators")
        .unwrap_or(",")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let mut items = Vec::new();
    for (idx, child) in el.children.iter().enumerate() {
        if idx > 0
            && let Some(&sep) = seps.get(idx - 1).or_else(|| seps.last())
        {
            items.push(EqNode::Symbol(sep.to_string()));
        }
        items.push(convert_mathml_node(child, depth + 1));
    }
    EqNode::Delimited {
        left: normalize_mathml_delim(open),
        right: normalize_mathml_delim(close),
        body: Box::new(collapse_row(items)),
    }
}

fn convert_mtable(el: &XmlElement, kind: MatrixKind, depth: usize) -> EqNode {
    let col_aligns: Vec<MatrixColAlign> = el
        .attr("columnalign")
        .map(|spec| {
            spec.split_whitespace()
                .filter_map(|tok| match tok.to_ascii_lowercase().as_str() {
                    "left" => Some(MatrixColAlign::Left),
                    "center" => Some(MatrixColAlign::Center),
                    "right" => Some(MatrixColAlign::Right),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let mut rows = Vec::new();
    let mut row_tags = Vec::new();
    let mut has_labeled_row = false;

    for child in &el.children {
        match child.local_name.as_str() {
            "mtr" => {
                let cells: Vec<EqNode> = child
                    .children
                    .iter()
                    .filter(|c| c.local_name == "mtd")
                    .map(|td| convert_mathml_children(&td.children, depth + 1))
                    .collect();
                rows.push(cells);
                row_tags.push(None);
            }
            "mlabeledtr" => {
                has_labeled_row = true;
                let mut tds = child.children.iter().filter(|c| c.local_name == "mtd");
                let label = tds.next().map(|td| td.all_text().trim().to_string());
                let cells: Vec<EqNode> = tds
                    .map(|td| convert_mathml_children(&td.children, depth + 1))
                    .collect();
                rows.push(cells);
                row_tags.push(label);
            }
            _ => {}
        }
    }

    let resolved_kind = if kind == MatrixKind::Plain && has_labeled_row {
        MatrixKind::EqAlignNumbered
    } else if kind == MatrixKind::Plain
        && col_aligns == [MatrixColAlign::Right, MatrixColAlign::Left]
    {
        MatrixKind::EqAlign
    } else {
        kind
    };

    // Keep col_aligns clean for standard matrix kinds
    let keep_aligns = if matches!(
        resolved_kind,
        MatrixKind::Cases | MatrixKind::EqAlign | MatrixKind::EqAlignNumbered
    ) {
        Vec::new()
    } else {
        col_aligns
    };

    EqNode::Matrix {
        kind: resolved_kind,
        rows,
        col_aligns: keep_aligns,
        row_tags,
    }
}

fn convert_mathml_children(children: &[XmlElement], depth: usize) -> EqNode {
    let mut items = Vec::with_capacity(children.len());
    for c in children {
        let node = convert_mathml_node(c, depth + 1);
        if matches!(&node, EqNode::Row(v) if v.is_empty()) {
            continue;
        }
        items.push(node);
    }
    collapse_row(items)
}

fn apply_mathml_style_attrs(el: &XmlElement, mut node: EqNode) -> EqNode {
    if let Some(variant) = el.attr("mathvariant") {
        let style = match variant.to_ascii_lowercase().as_str() {
            "bold" | "bold-italic" => Some(EqFontStyle::Bold),
            "normal" => Some(EqFontStyle::Roman),
            "italic" => Some(EqFontStyle::Italic),
            "sans-serif" | "bold-sans-serif" | "sans-serif-italic" => Some(EqFontStyle::SansSerif),
            "monospace" => Some(EqFontStyle::Monospace),
            "script" | "bold-script" => Some(EqFontStyle::Calligraphic),
            "fraktur" | "bold-fraktur" => Some(EqFontStyle::Fraktur),
            "double-struck" => Some(EqFontStyle::Blackboard),
            _ => None,
        };
        if let Some(st) = style {
            // Avoid double-wrapping Roman functions that are already Styled(Roman, ...)
            let already_styled =
                matches!(&node, EqNode::Styled { style: existing, .. } if *existing == st);
            if !already_styled {
                node = EqNode::Styled {
                    style: st,
                    body: Box::new(node),
                };
            }
        }
    }
    if let Some(color_str) = el.attr("mathcolor").or_else(|| el.attr("color"))
        && let Some(color) = parse_eq_color(color_str)
    {
        node = EqNode::Colored {
            color,
            body: Box::new(node),
        };
    }
    if let Some(size_str) = el.attr("mathsize")
        && let Some(scale) = parse_mathml_scale(size_str)
    {
        node = EqNode::Scaled {
            scale,
            body: Box::new(node),
        };
    }
    node
}

fn parse_mathml_em(raw: &str) -> Option<f64> {
    let t = raw.trim().to_ascii_lowercase();
    if let Some(v) = t.strip_suffix("em") {
        return v.trim().parse::<f64>().ok();
    }
    if let Some(v) = t.strip_suffix("ex") {
        return v.trim().parse::<f64>().ok().map(|x| x * 0.5);
    }
    match t.as_str() {
        "veryverythinmathspace" | "verythinmathspace" => Some(0.111),
        "thinmathspace" => Some(0.167),
        "mediummathspace" => Some(0.222),
        "thickmathspace" => Some(0.278),
        "verythickmathspace" => Some(0.333),
        "veryverythickmathspace" => Some(0.389),
        _ => None,
    }
}

fn parse_mathml_scale(raw: &str) -> Option<f64> {
    let t = raw.trim();
    if let Some(pct) = t.strip_suffix('%') {
        let v = pct.trim().parse::<f64>().ok()?;
        return Some((v / 100.0).clamp(0.25, 4.0));
    }
    if let Some(em) = t.strip_suffix("em") {
        let v = em.trim().parse::<f64>().ok()?;
        return Some(v.clamp(0.25, 4.0));
    }
    None
}

fn clean_token_text(raw: &str) -> String {
    raw.trim().to_string()
}

fn is_stretchy_fence(el: &XmlElement, expected: &str) -> bool {
    el.local_name == "mo" && clean_token_text(&el.text) == expected
}

fn stretchy_fence_text(el: &XmlElement) -> Option<String> {
    if el.local_name != "mo" {
        return None;
    }
    let txt = clean_token_text(&el.text);
    if el.attr("stretchy") == Some("true") || el.attr("fence") == Some("true") {
        return Some(txt);
    }
    if matches!(
        txt.as_str(),
        "(" | ")" | "[" | "]" | "{" | "}" | "|" | "‖" | "⟨" | "⟩" | "⌊" | "⌋" | "⌈" | "⌉"
    ) {
        Some(txt)
    } else {
        None
    }
}

fn is_matching_delim_pair(open: &str, close: &str) -> bool {
    matches!(
        (open, close),
        ("(", ")")
            | ("[", "]")
            | ("{", "}")
            | ("|", "|")
            | ("‖", "‖")
            | ("⟨", "⟩")
            | ("⌊", "⌋")
            | ("⌈", "⌉")
            | ("(", "]")
            | ("[", ")")
    )
}

fn normalize_mathml_delim(s: &str) -> String {
    match s {
        "‖" => "||".to_string(),
        "⟨" => "langle".to_string(),
        "⟩" => "rangle".to_string(),
        "⌊" => "lfloor".to_string(),
        "⌋" => "rfloor".to_string(),
        "⌈" => "lceil".to_string(),
        "⌉" => "rceil".to_string(),
        "" => ".".to_string(),
        other => other.to_string(),
    }
}

fn mathml_over_accent(s: &str) -> Option<EqDecoration> {
    match s {
        "^" | "ˆ" | "\u{0302}" => Some(EqDecoration::Hat),
        "¯" | "ˉ" | "\u{0304}" => Some(EqDecoration::Bar),
        "‾" => Some(EqDecoration::Overline),
        "→" | "\u{20D7}" => Some(EqDecoration::Vec),
        "~" | "˜" | "\u{0303}" => Some(EqDecoration::Tilde),
        "˙" | "\u{0307}" | "." => Some(EqDecoration::Dot),
        "¨" | "\u{0308}" | ".." => Some(EqDecoration::Ddot),
        "ˇ" | "\u{030C}" => Some(EqDecoration::Check),
        "´" | "\u{0301}" => Some(EqDecoration::Acute),
        "`" | "\u{0300}" => Some(EqDecoration::Grave),
        "˘" | "\u{0306}" => Some(EqDecoration::Breve),
        "⌢" => Some(EqDecoration::Arch),
        "↔" => Some(EqDecoration::Dyad),
        _ => None,
    }
}

fn mathml_ext_arrow_dir(s: &str) -> Option<ExtArrowDir> {
    match s {
        "→" | "⟶" => Some(ExtArrowDir::Right),
        "←" | "⟵" => Some(ExtArrowDir::Left),
        "↔" | "⟷" => Some(ExtArrowDir::LeftRight),
        "⇒" | "⟹" => Some(ExtArrowDir::DoubleRight),
        "⇐" | "⟸" => Some(ExtArrowDir::DoubleLeft),
        "⇔" | "⟺" => Some(ExtArrowDir::DoubleLeftRight),
        _ => None,
    }
}

fn is_limit_target(node: &EqNode) -> bool {
    match node {
        EqNode::Symbol(s) => is_stacked_limit_glyph(s) || is_integral_glyph(s),
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. } => is_limit_target(body),
        _ => false,
    }
}

// ============================================================================
// OOXML OMML (<m:oMath>) Adapter
// ============================================================================

fn convert_omml_node(el: &XmlElement, depth: usize) -> EqNode {
    if depth >= MAX_PARSE_DEPTH {
        return EqNode::Symbol(String::new());
    }
    match el.local_name.as_str() {
        "oMathPara" | "oMath" | "e" | "num" | "den" | "sub" | "sup" | "deg" | "lim" | "fName" => {
            let items: Vec<EqNode> = el
                .children
                .iter()
                .filter(|c| !c.local_name.ends_with("Pr"))
                .map(|c| convert_omml_node(c, depth + 1))
                .filter(|n| !matches!(n, EqNode::Row(v) if v.is_empty()))
                .collect();
            collapse_row(items)
        }
        "r" => {
            let text = el
                .children
                .iter()
                .filter(|c| c.local_name == "t")
                .map(|c| c.text.as_str())
                .collect::<String>();
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return EqNode::Row(Vec::new());
            }
            let mut node = if let Some(func) = lookup_roman_function(trimmed) {
                EqNode::Styled {
                    style: EqFontStyle::Roman,
                    body: Box::new(EqNode::Symbol(func.to_string())),
                }
            } else {
                let normalized = if trimmed == "−" { "-" } else { trimmed };
                EqNode::Symbol(normalized.to_string())
            };
            if let Some(rpr) = el.child("rPr") {
                if let Some(scr) = rpr.child("scr").and_then(|s| s.attr("val")) {
                    let style = match scr {
                        "script" => Some(EqFontStyle::Calligraphic),
                        "fraktur" => Some(EqFontStyle::Fraktur),
                        "double-struck" => Some(EqFontStyle::Blackboard),
                        "sans-serif" => Some(EqFontStyle::SansSerif),
                        "monospace" => Some(EqFontStyle::Monospace),
                        _ => None,
                    };
                    if let Some(st) = style {
                        node = EqNode::Styled {
                            style: st,
                            body: Box::new(node),
                        };
                    }
                } else if let Some(sty) = rpr.child("sty").and_then(|s| s.attr("val")) {
                    let style = match sty {
                        "b" | "bi" => Some(EqFontStyle::Bold),
                        "p" => Some(EqFontStyle::Roman),
                        _ => None,
                    };
                    if let Some(st) = style {
                        node = EqNode::Styled {
                            style: st,
                            body: Box::new(node),
                        };
                    }
                }
                if rpr.child("nor").is_some() {
                    node = EqNode::Text(trimmed.to_string());
                }
            }
            node
        }
        "f" => {
            let num = el
                .child("num")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let den = el
                .child("den")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let no_bar = el
                .child("fPr")
                .and_then(|p| p.child("type"))
                .and_then(|t| t.attr("val"))
                == Some("noBar");
            if no_bar {
                EqNode::Atop(Box::new(num), Box::new(den))
            } else {
                EqNode::Frac(Box::new(num), Box::new(den))
            }
        }
        "rad" => {
            let body = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let deg_hidden = el
                .child("radPr")
                .and_then(|p| p.child("degHide"))
                .and_then(|d| d.attr("val"))
                .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            if deg_hidden {
                return EqNode::Sqrt(Box::new(body));
            }
            if let Some(deg_el) = el.child("deg") {
                let deg = convert_omml_node(deg_el, depth + 1);
                if !matches!(&deg, EqNode::Row(v) if v.is_empty())
                    && !matches!(&deg, EqNode::Symbol(s) if s.is_empty())
                {
                    return EqNode::Root(Box::new(deg), Box::new(body));
                }
            }
            EqNode::Sqrt(Box::new(body))
        }
        "sSub" => {
            let base = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let sub = el
                .child("sub")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            EqNode::SubSup {
                base: Box::new(base),
                sub: Some(Box::new(sub)),
                sup: None,
            }
        }
        "sSup" => {
            let base = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let sup = el
                .child("sup")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            EqNode::SubSup {
                base: Box::new(base),
                sub: None,
                sup: Some(Box::new(sup)),
            }
        }
        "sSubSup" => {
            let base = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let sub = el
                .child("sub")
                .map(|c| Box::new(convert_omml_node(c, depth + 1)));
            let sup = el
                .child("sup")
                .map(|c| Box::new(convert_omml_node(c, depth + 1)));
            EqNode::SubSup {
                base: Box::new(base),
                sub,
                sup,
            }
        }
        "sPre" => {
            let base = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let lsub = el
                .child("sub")
                .map(|c| Box::new(convert_omml_node(c, depth + 1)));
            let lsup = el
                .child("sup")
                .map(|c| Box::new(convert_omml_node(c, depth + 1)));
            EqNode::PreScript {
                base: Box::new(base),
                lsub,
                lsup,
            }
        }
        "nary" => {
            let chr = el
                .child("naryPr")
                .and_then(|p| p.child("chr"))
                .and_then(|c| c.attr("val"))
                .unwrap_or("∫");
            let from = el
                .child("sub")
                .map(|c| convert_omml_node(c, depth + 1))
                .filter(|n| !is_empty_eq_node(n))
                .map(Box::new);
            let to = el
                .child("sup")
                .map(|c| convert_omml_node(c, depth + 1))
                .filter(|n| !is_empty_eq_node(n))
                .map(Box::new);
            let op_node = EqNode::Limits {
                op: Box::new(EqNode::Symbol(chr.to_string())),
                from,
                to,
            };
            if let Some(body_el) = el.child("e") {
                let body = convert_omml_node(body_el, depth + 1);
                if !is_empty_eq_node(&body) {
                    return EqNode::Row(vec![op_node, body]);
                }
            }
            op_node
        }
        "d" => {
            let beg = el
                .child("dPr")
                .and_then(|p| p.child("begChr"))
                .and_then(|c| c.attr("val"))
                .unwrap_or("(");
            let end = el
                .child("dPr")
                .and_then(|p| p.child("endChr"))
                .and_then(|c| c.attr("val"))
                .unwrap_or(")");
            let sep = el
                .child("dPr")
                .and_then(|p| p.child("sepChr"))
                .and_then(|c| c.attr("val"))
                .unwrap_or("|");
            let es: Vec<&XmlElement> = el.children.iter().filter(|c| c.local_name == "e").collect();
            let mut items = Vec::new();
            for (idx, e_child) in es.iter().enumerate() {
                if idx > 0 {
                    items.push(EqNode::Symbol(sep.to_string()));
                }
                items.push(convert_omml_node(e_child, depth + 1));
            }
            EqNode::Delimited {
                left: normalize_mathml_delim(beg),
                right: normalize_mathml_delim(end),
                body: Box::new(collapse_row(items)),
            }
        }
        "m" => {
            let mut rows = Vec::new();
            for mr in el.children.iter().filter(|c| c.local_name == "mr") {
                let row: Vec<EqNode> = mr
                    .children
                    .iter()
                    .filter(|c| c.local_name == "e")
                    .map(|c| convert_omml_node(c, depth + 1))
                    .collect();
                rows.push(row);
            }
            let row_tags = vec![None; rows.len()];
            EqNode::Matrix {
                kind: MatrixKind::Plain,
                rows,
                col_aligns: Vec::new(),
                row_tags,
            }
        }
        "eqArr" => {
            let rows: Vec<Vec<EqNode>> = el
                .children
                .iter()
                .filter(|c| c.local_name == "e")
                .map(|c| vec![convert_omml_node(c, depth + 1)])
                .collect();
            let row_tags = vec![None; rows.len()];
            EqNode::Matrix {
                kind: MatrixKind::EqAlign,
                rows,
                col_aligns: Vec::new(),
                row_tags,
            }
        }
        "acc" => {
            let chr = el
                .child("accPr")
                .and_then(|p| p.child("chr"))
                .and_then(|c| c.attr("val"))
                .unwrap_or("^");
            let body = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let kind = mathml_over_accent(chr).unwrap_or(EqDecoration::Hat);
            EqNode::Decorated {
                kind,
                body: Box::new(body),
            }
        }
        "bar" => {
            let pos = el
                .child("barPr")
                .and_then(|p| p.child("pos"))
                .and_then(|c| c.attr("val"))
                .unwrap_or("top");
            let body = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let kind = if pos == "bot" {
                EqDecoration::Underline
            } else {
                EqDecoration::Overline
            };
            EqNode::Decorated {
                kind,
                body: Box::new(body),
            }
        }
        "groupChr" => {
            let chr = el
                .child("groupChrPr")
                .and_then(|p| p.child("chr"))
                .and_then(|c| c.attr("val"))
                .unwrap_or("\u{23DF}");
            let pos = el
                .child("groupChrPr")
                .and_then(|p| p.child("pos"))
                .and_then(|c| c.attr("val"))
                .unwrap_or("bot");
            let body = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let over = pos == "top" || chr == "\u{23DE}";
            EqNode::BraceAnnotation {
                over,
                body: Box::new(body),
                annotation: None,
            }
        }
        "limLow" => {
            let base = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let lim = el
                .child("lim")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            if is_limit_target(&base) {
                EqNode::Limits {
                    op: Box::new(base),
                    from: Some(Box::new(lim)),
                    to: None,
                }
            } else {
                EqNode::Rel {
                    op: Box::new(base),
                    over: None,
                    under: Some(Box::new(lim)),
                }
            }
        }
        "limUpp" => {
            let base = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let lim = el
                .child("lim")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            if is_limit_target(&base) {
                EqNode::Limits {
                    op: Box::new(base),
                    from: None,
                    to: Some(Box::new(lim)),
                }
            } else {
                EqNode::Rel {
                    op: Box::new(base),
                    over: Some(Box::new(lim)),
                    under: None,
                }
            }
        }
        "func" => {
            let fname = el
                .child("fName")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            let arg = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            EqNode::Row(vec![fname, arg])
        }
        "borderBox" => {
            let body = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            EqNode::Decorated {
                kind: EqDecoration::Box,
                body: Box::new(body),
            }
        }
        "box" => el
            .child("e")
            .map(|c| convert_omml_node(c, depth + 1))
            .unwrap_or_else(|| EqNode::Symbol(String::new())),
        "phant" => {
            let body = el
                .child("e")
                .map(|c| convert_omml_node(c, depth + 1))
                .unwrap_or_else(|| EqNode::Symbol(String::new()));
            EqNode::Phantom {
                kind: PhantomKind::Full,
                body: Box::new(body),
            }
        }
        _ => EqNode::Row(Vec::new()),
    }
}

fn is_empty_eq_node(node: &EqNode) -> bool {
    match node {
        EqNode::Symbol(s) => s.is_empty(),
        EqNode::Row(v) => v.is_empty(),
        _ => false,
    }
}

fn collapse_row(mut items: Vec<EqNode>) -> EqNode {
    if items.len() == 1
        && let Some(only) = items.pop()
    {
        only
    } else {
        EqNode::Row(items)
    }
}
