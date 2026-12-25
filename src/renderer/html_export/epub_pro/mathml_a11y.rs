//! Semantic MathML 3.0 / Core Serializer & ARIA 1.2 / DPUB-ARIA 1.1 Accessibility Engine.
//!
//! Provides two tightly integrated capabilities for print-faithful HTML5 & EPUB 3.3 publishing:
//! 1. **MathML 3.0 / Core Serializer** for Hancom Equation Script v6.0 ASTs
//!    ([`crate::renderer::equation::parse_equation`]): emits clean, tag-balanced `<math>`,
//!    `<mfrac>`, `<msqrt>`, `<mroot>`, `<msub>`, `<msup>`, `<msubsup>`, `<mmultiscripts>`,
//!    `<mtable>`, `<mover>`, `<munder>`, `<munderover>`, `<menclose>`, `<mstyle>`,
//!    `<mphantom>`, `<semantics>` + `<annotation>`, plus screen-reader speech `aria-label`
//!    and structural tag-balance validator.
//! 2. **ARIA 1.2 & DPUB-ARIA 1.1 Enrichment**:
//!    - Complete DPUB-ARIA role catalog (`doc-footnote`, `doc-endnote`, `doc-noteref`,
//!      `doc-backlink`, `doc-toc`, `doc-pagelist`, `doc-pagebreak`, `doc-chapter`, etc.)
//!    - Bidirectional footnote/endnote link registry & round-trip link verifier
//!    - 2D occupancy-aware accessible table analyzer computing `<th id scope="col|colgroup|row|rowgroup">`
//!      and `<td headers="...">` + `data-label` mobile reflow attributes across arbitrary
//!      `rowspan` / `colspan` merges
//!    - Accessible `<figure>` / `<figcaption>`, `<ruby>` / `<rt>` Dutmal, and landmark skip-links.

use super::{FootnoteRecord, TocEntry, escape_attr, escape_html, escape_xml};
use crate::model::{RubyPosition, RubyText, Table, TableCell, VerticalAlign};
use crate::renderer::equation::{
    BenzeneStyle, ChemRingStyle, EqDecoration, EqFontStyle, EqNode, ExtArrowDir, MatrixColAlign,
    MatrixKind, PhantomKind, PileAlign, lookup_math_symbol, lookup_roman_function,
    normalize_hancom_pua, parse_equation,
};
use crate::renderer::fast_fmt::{write_f2, write_hex_color};
use crate::units::ColorRef;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

// ============================================================================
// Part 1: Semantic MathML 3.0 / Core Serializer
// ============================================================================

/// MathML display layout mode (`block` vs `inline`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MathMlDisplay {
    #[default]
    Block,
    Inline,
}

impl MathMlDisplay {
    pub const fn as_attr(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Inline => "inline",
        }
    }
}

/// Configuration for Hancom Equation -> MathML 3.0 / Core serialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MathMlOptions {
    pub display: MathMlDisplay,
    /// Wrap presentation MathML in `<semantics>` with original Hancom script `<annotation>`.
    pub include_semantics_annotation: bool,
    /// Generate screen-reader `aria-label` and `alttext` attributes.
    pub include_aria_label: bool,
    /// Emit `xmlns="http://www.w3.org/1998/Math/MathML"` on root `<math>`.
    pub include_xmlns: bool,
    /// Optional explicit foreground color from [`crate::model::EquationObject`].
    pub base_color: Option<ColorRef>,
    /// CSS class prefix for wrapper classes.
    pub class_prefix: String,
    /// Emit strict XHTML self-closing syntax (`<mspace .../>`, `<mprescripts/>`).
    pub xhtml_compatible: bool,
}

impl Default for MathMlOptions {
    fn default() -> Self {
        Self {
            display: MathMlDisplay::Block,
            include_semantics_annotation: true,
            include_aria_label: true,
            include_xmlns: true,
            base_color: None,
            class_prefix: "hwp".to_string(),
            xhtml_compatible: true,
        }
    }
}

/// Parse a Hancom Equation Script v6.0 string and serialize it into semantic MathML 3.0 / Core.
pub fn serialize_hancom_equation_to_mathml(script: &str, opts: &MathMlOptions) -> String {
    let ast = parse_equation(script);
    serialize_eq_node_to_mathml(&ast, script, opts)
}

/// Serialize a parsed [`EqNode`] AST into semantic MathML 3.0 / Core.
pub fn serialize_eq_node_to_mathml(
    node: &EqNode,
    original_script: &str,
    opts: &MathMlOptions,
) -> String {
    let mut out = String::with_capacity(512);
    out.push_str("<math");
    if opts.include_xmlns {
        out.push_str(" xmlns=\"http://www.w3.org/1998/Math/MathML\"");
    }
    let _ = write!(out, " display=\"{}\"", opts.display.as_attr());

    let cls_suffix = match opts.display {
        MathMlDisplay::Block => "math-block",
        MathMlDisplay::Inline => "math-inline",
    };
    let _ = write!(
        out,
        " class=\"{}-{cls_suffix}\"",
        escape_attr(&opts.class_prefix)
    );

    if let Some(color) = opts.base_color
        && color != ColorRef::BLACK
    {
        out.push_str(" mathcolor=\"");
        write_hex_color(&mut out, color);
        out.push('"');
    }

    if opts.include_aria_label {
        let speech = equation_to_accessible_label(node);
        let label = if speech.trim().is_empty() {
            original_script.trim().to_string()
        } else {
            speech
        };
        let esc = escape_attr(&label);
        let _ = write!(out, " aria-label=\"{esc}\" alttext=\"{esc}\"");
    }

    out.push('>');

    if opts.include_semantics_annotation {
        out.push_str("<semantics>");
        emit_node(&mut out, node, opts);
        out.push_str("<annotation encoding=\"application/x-hancom-equation\">");
        out.push_str(&escape_xml(original_script));
        out.push_str("</annotation></semantics>");
    } else {
        emit_node(&mut out, node, opts);
    }

    out.push_str("</math>");
    out
}

/// Emit a node guaranteed to produce exactly ONE MathML element (wraps bare sequences in `<mrow>`).
fn emit_single_child(out: &mut String, node: &EqNode, opts: &MathMlOptions) {
    match node {
        EqNode::Row(items) if items.len() == 1 => emit_single_child(out, &items[0], opts),
        EqNode::Row(items) if items.is_empty() => out.push_str("<mrow></mrow>"),
        EqNode::Symbol(s) if s.trim().is_empty() => out.push_str("<mrow></mrow>"),
        _ => emit_node(out, node, opts),
    }
}

fn emit_node(out: &mut String, node: &EqNode, opts: &MathMlOptions) {
    match node {
        EqNode::Symbol(raw) => emit_symbol(out, raw),
        EqNode::Text(txt) => {
            out.push_str("<mtext>");
            out.push_str(&escape_xml(&normalize_hancom_pua(txt)));
            out.push_str("</mtext>");
        }
        EqNode::Space { em } => {
            let clamped = em.clamp(0.05, 6.0);
            out.push_str("<mspace width=\"");
            write_f2(out, clamped);
            out.push_str("em\"");
            if opts.xhtml_compatible {
                out.push_str("/>");
            } else {
                out.push('>');
                out.push_str("</mspace>");
            }
        }
        EqNode::Row(items) => {
            if items.is_empty() {
                out.push_str("<mrow></mrow>");
                return;
            }
            if items.len() == 1 {
                emit_node(out, &items[0], opts);
                return;
            }
            out.push_str("<mrow>");
            for item in items {
                emit_node(out, item, opts);
            }
            out.push_str("</mrow>");
        }
        EqNode::Frac(num, den) => {
            out.push_str("<mfrac>");
            emit_single_child(out, num, opts);
            emit_single_child(out, den, opts);
            out.push_str("</mfrac>");
        }
        EqNode::Atop(top, bot) => {
            out.push_str("<mfrac linethickness=\"0\">");
            emit_single_child(out, top, opts);
            emit_single_child(out, bot, opts);
            out.push_str("</mfrac>");
        }
        EqNode::Binom(top, bot) => {
            out.push_str(
                "<mrow><mo stretchy=\"true\" form=\"prefix\">(</mo><mfrac linethickness=\"0\">",
            );
            emit_single_child(out, top, opts);
            emit_single_child(out, bot, opts);
            out.push_str("</mfrac><mo stretchy=\"true\" form=\"postfix\">)</mo></mrow>");
        }
        EqNode::Sqrt(body) => {
            out.push_str("<msqrt>");
            emit_node(out, body, opts);
            out.push_str("</msqrt>");
        }
        EqNode::Root(index, body) => {
            // MathML <mroot> child order is strictly (base, index).
            out.push_str("<mroot>");
            emit_single_child(out, body, opts);
            emit_single_child(out, index, opts);
            out.push_str("</mroot>");
        }
        EqNode::SubSup { base, sub, sup } => match (sub.as_deref(), sup.as_deref()) {
            (Some(s), Some(p)) => {
                out.push_str("<msubsup>");
                emit_single_child(out, base, opts);
                emit_single_child(out, s, opts);
                emit_single_child(out, p, opts);
                out.push_str("</msubsup>");
            }
            (Some(s), None) => {
                out.push_str("<msub>");
                emit_single_child(out, base, opts);
                emit_single_child(out, s, opts);
                out.push_str("</msub>");
            }
            (None, Some(p)) => {
                out.push_str("<msup>");
                emit_single_child(out, base, opts);
                emit_single_child(out, p, opts);
                out.push_str("</msup>");
            }
            (None, None) => emit_single_child(out, base, opts),
        },
        EqNode::PreScript { base, lsub, lsup } => {
            out.push_str("<mmultiscripts>");
            emit_single_child(out, base, opts);
            if opts.xhtml_compatible {
                out.push_str("<mprescripts/>");
            } else {
                out.push_str("<mprescripts></mprescripts>");
            }
            if let Some(ls) = lsub.as_deref() {
                emit_single_child(out, ls, opts);
            } else if opts.xhtml_compatible {
                out.push_str("<none/>");
            } else {
                out.push_str("<none></none>");
            }
            if let Some(lp) = lsup.as_deref() {
                emit_single_child(out, lp, opts);
            } else if opts.xhtml_compatible {
                out.push_str("<none/>");
            } else {
                out.push_str("<none></none>");
            }
            out.push_str("</mmultiscripts>");
        }
        EqNode::Limits { op, from, to } => match (from.as_deref(), to.as_deref()) {
            (Some(f), Some(t)) => {
                out.push_str("<munderover>");
                emit_single_child(out, op, opts);
                emit_single_child(out, f, opts);
                emit_single_child(out, t, opts);
                out.push_str("</munderover>");
            }
            (Some(f), None) => {
                out.push_str("<munder>");
                emit_single_child(out, op, opts);
                emit_single_child(out, f, opts);
                out.push_str("</munder>");
            }
            (None, Some(t)) => {
                out.push_str("<mover>");
                emit_single_child(out, op, opts);
                emit_single_child(out, t, opts);
                out.push_str("</mover>");
            }
            (None, None) => emit_single_child(out, op, opts),
        },
        EqNode::Rel { op, over, under } => match (under.as_deref(), over.as_deref()) {
            (Some(u), Some(o)) => {
                out.push_str("<munderover>");
                emit_single_child(out, op, opts);
                emit_single_child(out, u, opts);
                emit_single_child(out, o, opts);
                out.push_str("</munderover>");
            }
            (Some(u), None) => {
                out.push_str("<munder>");
                emit_single_child(out, op, opts);
                emit_single_child(out, u, opts);
                out.push_str("</munder>");
            }
            (None, Some(o)) => {
                out.push_str("<mover>");
                emit_single_child(out, op, opts);
                emit_single_child(out, o, opts);
                out.push_str("</mover>");
            }
            (None, None) => emit_single_child(out, op, opts),
        },
        EqNode::BraceAnnotation {
            over,
            body,
            annotation,
        } => {
            let brace_glyph = if *over { "\u{23DE}" } else { "\u{23DF}" };
            let outer_tag = if *over { "mover" } else { "munder" };
            if let Some(ann) = annotation.as_deref() {
                let _ = write!(out, "<{outer_tag}><{outer_tag} accent=\"true\">");
                emit_single_child(out, body, opts);
                let _ = write!(
                    out,
                    "<mo stretchy=\"true\">{brace_glyph}</mo></{outer_tag}>"
                );
                emit_single_child(out, ann, opts);
                let _ = write!(out, "</{outer_tag}>");
            } else {
                let _ = write!(out, "<{outer_tag} accent=\"true\">");
                emit_single_child(out, body, opts);
                let _ = write!(
                    out,
                    "<mo stretchy=\"true\">{brace_glyph}</mo></{outer_tag}>"
                );
            }
        }
        EqNode::ExtArrow { dir, over, under } => {
            let arrow = match dir {
                ExtArrowDir::Right => "\u{2192}",
                ExtArrowDir::Left => "\u{2190}",
                ExtArrowDir::LeftRight => "\u{2194}",
                ExtArrowDir::DoubleRight => "\u{21D2}",
                ExtArrowDir::DoubleLeft => "\u{21D0}",
                ExtArrowDir::DoubleLeftRight => "\u{21D4}",
            };
            match (under.as_deref(), over.as_deref()) {
                (Some(u), Some(o)) => {
                    let _ = write!(out, "<munderover><mo stretchy=\"true\">{arrow}</mo>");
                    emit_single_child(out, u, opts);
                    emit_single_child(out, o, opts);
                    out.push_str("</munderover>");
                }
                (Some(u), None) => {
                    let _ = write!(out, "<munder><mo stretchy=\"true\">{arrow}</mo>");
                    emit_single_child(out, u, opts);
                    out.push_str("</munder>");
                }
                (None, Some(o)) => {
                    let _ = write!(out, "<mover><mo stretchy=\"true\">{arrow}</mo>");
                    emit_single_child(out, o, opts);
                    out.push_str("</mover>");
                }
                (None, None) => {
                    let _ = write!(out, "<mo stretchy=\"true\">{arrow}</mo>");
                }
            }
        }
        EqNode::Delimited { left, right, body } => {
            out.push_str("<mrow>");
            if let Some(ld) = resolve_delimiter(left) {
                let _ = write!(
                    out,
                    "<mo stretchy=\"true\" form=\"prefix\">{}</mo>",
                    escape_xml(ld)
                );
            }
            emit_single_child(out, body, opts);
            if let Some(rd) = resolve_delimiter(right) {
                let _ = write!(
                    out,
                    "<mo stretchy=\"true\" form=\"postfix\">{}</mo>",
                    escape_xml(rd)
                );
            }
            out.push_str("</mrow>");
        }
        EqNode::Matrix {
            kind,
            rows,
            col_aligns,
            row_tags,
        } => emit_matrix(out, *kind, rows, col_aligns, row_tags, opts),
        EqNode::Pile(items) => {
            out.push_str("<mtable columnalign=\"center\">");
            for item in items {
                out.push_str("<mtr><mtd>");
                emit_node(out, item, opts);
                out.push_str("</mtd></mtr>");
            }
            out.push_str("</mtable>");
        }
        EqNode::AlignedPile { align, items } => {
            let align_str = match align {
                PileAlign::Left => "left",
                PileAlign::Center => "center",
                PileAlign::Right => "right",
            };
            let _ = write!(out, "<mtable columnalign=\"{align_str}\">");
            for item in items {
                out.push_str("<mtr><mtd>");
                emit_node(out, item, opts);
                out.push_str("</mtd></mtr>");
            }
            out.push_str("</mtable>");
        }
        EqNode::LongDiv(divisor, dividend) => {
            out.push_str("<mrow>");
            emit_single_child(out, divisor, opts);
            out.push_str("<menclose notation=\"longdiv\">");
            emit_single_child(out, dividend, opts);
            out.push_str("</menclose></mrow>");
        }
        EqNode::Ladder { synthetic, rows } => {
            let cls = if *synthetic {
                "synthetic-division"
            } else {
                "ladder-division"
            };
            let _ = write!(out, "<mtable data-kind=\"{cls}\">");
            for row in rows {
                out.push_str("<mtr>");
                for cell in row {
                    out.push_str("<mtd>");
                    emit_node(out, cell, opts);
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
            let glyph = match style {
                BenzeneStyle::AlternatingBonds => "\u{232C}",
                BenzeneStyle::Circle => "\u{2B21}",
            };
            out.push_str("<mrow data-chem=\"benzene\"><mo>");
            out.push_str(glyph);
            out.push_str("</mo>");
            if !substituents.is_empty() {
                out.push_str("<mtext>[</mtext>");
                for (i, (vertex, sub)) in substituents.iter().enumerate() {
                    if i > 0 {
                        out.push_str("<mo>,</mo>");
                    }
                    let _ = write!(out, "<mn>{vertex}</mn><mo>-</mo>");
                    emit_single_child(out, sub, opts);
                }
                out.push_str("<mtext>]</mtext>");
            }
            out.push_str("</mrow>");
        }
        EqNode::ChemRing {
            sides,
            style,
            substituents,
        } => {
            let glyph = match (*sides, *style) {
                (6, ChemRingStyle::AlternatingBonds) => "\u{232C}",
                (6, _) => "\u{2B21}",
                (5, _) => "\u{2B20}",
                (4, _) => "\u{25A1}",
                (3, _) => "\u{25B3}",
                _ => "\u{2B21}",
            };
            let _ = write!(out, "<mrow data-chem=\"ring-{sides}\"><mo>{glyph}</mo>");
            if !substituents.is_empty() {
                out.push_str("<mtext>[</mtext>");
                for (i, (vertex, sub)) in substituents.iter().enumerate() {
                    if i > 0 {
                        out.push_str("<mo>,</mo>");
                    }
                    let _ = write!(out, "<mn>{vertex}</mn><mo>-</mo>");
                    emit_single_child(out, sub, opts);
                }
                out.push_str("<mtext>]</mtext>");
            }
            out.push_str("</mrow>");
        }
        EqNode::Decorated { kind, body } => emit_decorated(out, *kind, body, opts),
        EqNode::Styled { style, body } => {
            let mv = font_style_to_mathvariant(*style);
            let _ = write!(out, "<mstyle mathvariant=\"{mv}\">");
            emit_node(out, body, opts);
            out.push_str("</mstyle>");
        }
        EqNode::Colored { color, body } => {
            out.push_str("<mstyle mathcolor=\"");
            write_hex_color(out, *color);
            out.push_str("\">");
            emit_node(out, body, opts);
            out.push_str("</mstyle>");
        }
        EqNode::Scaled { scale, body } => {
            let pct = (scale * 100.0).clamp(25.0, 400.0);
            out.push_str("<mstyle style=\"font-size:");
            write_f2(out, pct);
            out.push_str("%\">");
            emit_node(out, body, opts);
            out.push_str("</mstyle>");
        }
        EqNode::Phantom { kind, body } => {
            let hint = match kind {
                PhantomKind::Full => "full",
                PhantomKind::Horizontal => "horizontal",
                PhantomKind::Vertical => "vertical",
            };
            let _ = write!(out, "<mphantom data-phantom=\"{hint}\">");
            emit_node(out, body, opts);
            out.push_str("</mphantom>");
        }
    }
}

fn emit_symbol(out: &mut String, raw: &str) {
    let normalized = normalize_hancom_pua(raw);
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return;
    }

    // 1. Numeric literal (digits, decimal point, comma)
    if is_numeric_literal(trimmed) {
        out.push_str("<mn>");
        out.push_str(&escape_xml(trimmed));
        out.push_str("</mn>");
        return;
    }

    // 2. Known Roman mathematical function (`sin`, `cos`, `lim`, `log`, etc.)
    if let Some(func_name) = lookup_roman_function(trimmed) {
        out.push_str("<mi mathvariant=\"normal\">");
        out.push_str(&escape_xml(func_name));
        out.push_str("</mi>");
        return;
    }

    // 3. Mapped Hancom keyword / operator symbol
    let resolved = lookup_math_symbol(trimmed).unwrap_or(trimmed);

    if is_math_operator(resolved) {
        // Use proper Unicode minus U+2212 for standalone ASCII '-'
        let glyph = if resolved == "-" {
            "\u{2212}"
        } else {
            resolved
        };
        out.push_str("<mo>");
        out.push_str(&escape_xml(glyph));
        out.push_str("</mo>");
        return;
    }

    // 4. Multi-character identifier -> upright normal variant per MathML Core spec
    if resolved.chars().count() > 1 {
        out.push_str("<mi mathvariant=\"normal\">");
        out.push_str(&escape_xml(resolved));
        out.push_str("</mi>");
    } else {
        out.push_str("<mi>");
        out.push_str(&escape_xml(resolved));
        out.push_str("</mi>");
    }
}

fn emit_matrix(
    out: &mut String,
    kind: MatrixKind,
    rows: &[Vec<EqNode>],
    col_aligns: &[MatrixColAlign],
    row_tags: &[Option<String>],
    opts: &MathMlOptions,
) {
    let (left_delim, right_delim) = match kind {
        MatrixKind::Plain | MatrixKind::EqAlign | MatrixKind::EqAlignNumbered => (None, None),
        MatrixKind::Paren => (Some("("), Some(")")),
        MatrixKind::Bracket => (Some("["), Some("]")),
        MatrixKind::Brace => (Some("{"), Some("}")),
        MatrixKind::Det => (Some("|"), Some("|")),
        MatrixKind::Cases => (Some("{"), None),
    };

    let wrapped = left_delim.is_some() || right_delim.is_some();
    if wrapped {
        out.push_str("<mrow>");
    }
    if let Some(ld) = left_delim {
        let _ = write!(
            out,
            "<mo stretchy=\"true\" form=\"prefix\">{}</mo>",
            escape_xml(ld)
        );
    }

    // Compute column alignment attribute
    let col_align_attr = if !col_aligns.is_empty() {
        col_aligns
            .iter()
            .map(|a| match a {
                MatrixColAlign::Left => "left",
                MatrixColAlign::Center => "center",
                MatrixColAlign::Right => "right",
            })
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        match kind {
            MatrixKind::Cases => "left left".to_string(),
            MatrixKind::EqAlign | MatrixKind::EqAlignNumbered => "right left".to_string(),
            _ => "center".to_string(),
        }
    };

    let _ = write!(out, "<mtable columnalign=\"{col_align_attr}\">");
    let mut auto_eq_num = 1usize;
    for (r_idx, row) in rows.iter().enumerate() {
        out.push_str("<mtr>");
        for cell in row {
            out.push_str("<mtd>");
            emit_node(out, cell, opts);
            out.push_str("</mtd>");
        }
        if matches!(kind, MatrixKind::EqAlignNumbered) {
            let tag_text = match row_tags.get(r_idx).and_then(|t| t.as_deref()) {
                Some("") => String::new(),
                Some(custom) => custom.to_string(),
                None => {
                    let s = format!("({auto_eq_num})");
                    auto_eq_num += 1;
                    s
                }
            };
            if !tag_text.is_empty() {
                let _ = write!(
                    out,
                    "<mtd columnalign=\"right\"><mtext>{}</mtext></mtd>",
                    escape_xml(&tag_text)
                );
            }
        }
        out.push_str("</mtr>");
    }
    out.push_str("</mtable>");

    if let Some(rd) = right_delim {
        let _ = write!(
            out,
            "<mo stretchy=\"true\" form=\"postfix\">{}</mo>",
            escape_xml(rd)
        );
    }
    if wrapped {
        out.push_str("</mrow>");
    }
}

fn emit_decorated(out: &mut String, kind: EqDecoration, body: &EqNode, opts: &MathMlOptions) {
    match kind {
        EqDecoration::Hat => emit_accent_over(out, body, "\u{005E}", opts),
        EqDecoration::Bar | EqDecoration::Overline => emit_accent_over(out, body, "\u{00AF}", opts),
        EqDecoration::Vec => emit_accent_over(out, body, "\u{2192}", opts),
        EqDecoration::Tilde => emit_accent_over(out, body, "\u{02DC}", opts),
        EqDecoration::Dot => emit_accent_over(out, body, "\u{02D9}", opts),
        EqDecoration::Ddot => emit_accent_over(out, body, "\u{00A8}", opts),
        EqDecoration::Check => emit_accent_over(out, body, "\u{02C7}", opts),
        EqDecoration::Acute => emit_accent_over(out, body, "\u{00B4}", opts),
        EqDecoration::Grave => emit_accent_over(out, body, "\u{0060}", opts),
        EqDecoration::Breve => emit_accent_over(out, body, "\u{02D8}", opts),
        EqDecoration::Arch => emit_accent_over(out, body, "\u{2322}", opts),
        EqDecoration::Dyad => emit_accent_over(out, body, "\u{2194}", opts),
        EqDecoration::Under | EqDecoration::Underline => {
            out.push_str("<munder accentunder=\"true\">");
            emit_single_child(out, body, opts);
            out.push_str("<mo stretchy=\"true\">\u{005F}</mo></munder>");
        }
        EqDecoration::Box => {
            out.push_str("<menclose notation=\"box\">");
            emit_single_child(out, body, opts);
            out.push_str("</menclose>");
        }
        EqDecoration::Cancel => {
            out.push_str("<menclose notation=\"updiagonalstrike\">");
            emit_single_child(out, body, opts);
            out.push_str("</menclose>");
        }
        EqDecoration::Prime => {
            out.push_str("<msup>");
            emit_single_child(out, body, opts);
            out.push_str("<mo>\u{2032}</mo></msup>");
        }
        EqDecoration::Dprime => {
            out.push_str("<msup>");
            emit_single_child(out, body, opts);
            out.push_str("<mo>\u{2033}</mo></msup>");
        }
        EqDecoration::Tprime => {
            out.push_str("<msup>");
            emit_single_child(out, body, opts);
            out.push_str("<mo>\u{2034}</mo></msup>");
        }
    }
}

fn emit_accent_over(out: &mut String, body: &EqNode, accent: &str, opts: &MathMlOptions) {
    out.push_str("<mover accent=\"true\">");
    emit_single_child(out, body, opts);
    let _ = write!(out, "<mo stretchy=\"true\">{accent}</mo></mover>");
}

const fn font_style_to_mathvariant(style: EqFontStyle) -> &'static str {
    match style {
        EqFontStyle::Default | EqFontStyle::Italic => "italic",
        EqFontStyle::Bold => "bold",
        EqFontStyle::Roman => "normal",
        EqFontStyle::SansSerif => "sans-serif",
        EqFontStyle::Monospace => "monospace",
        EqFontStyle::Calligraphic => "script",
        EqFontStyle::Fraktur => "fraktur",
        EqFontStyle::Blackboard => "double-struck",
    }
}

fn resolve_delimiter(delim: &str) -> Option<&str> {
    let trimmed = delim.trim();
    if trimmed.is_empty() || trimmed == "." {
        return None;
    }
    if let Some(mapped) = lookup_math_symbol(trimmed) {
        return Some(mapped);
    }
    Some(trimmed)
}

fn is_numeric_literal(s: &str) -> bool {
    let mut has_digit = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            has_digit = true;
        } else if ch == '.' || ch == ',' {
            continue;
        } else {
            return false;
        }
    }
    has_digit
}

fn is_math_operator(s: &str) -> bool {
    if matches!(
        s,
        "+" | "-"
            | "*"
            | "/"
            | "="
            | "<"
            | ">"
            | "!"
            | ","
            | ";"
            | ":"
            | "|"
            | "("
            | ")"
            | "["
            | "]"
            | "{"
            | "}"
            | "±"
            | "∓"
            | "×"
            | "÷"
            | "·"
            | "≠"
            | "≤"
            | "≥"
            | "≈"
            | "≡"
            | "∼"
            | "∝"
            | "∈"
            | "∉"
            | "⊂"
            | "⊃"
            | "⊆"
            | "⊇"
            | "∪"
            | "∩"
            | "∧"
            | "∨"
            | "¬"
            | "→"
            | "←"
            | "↔"
            | "⇒"
            | "⇐"
            | "⇔"
            | "∑"
            | "∏"
            | "∫"
            | "∬"
            | "∭"
            | "∮"
            | "∂"
            | "∇"
            | "∀"
            | "∃"
            | "∘"
            | "⊗"
            | "⊕"
            | "⊥"
            | "∥"
            | "⟨"
            | "⟩"
            | "⌊"
            | "⌋"
            | "⌈"
            | "⌉"
            | "‖"
            | "−"
    ) {
        return true;
    }
    if let Some(ch) = s.chars().next()
        && s.chars().count() == 1
    {
        let cp = ch as u32;
        return (0x2190..=0x22FF).contains(&cp) || (0x2A00..=0x2AFF).contains(&cp);
    }
    false
}

/// Generate a concise, screen-reader-friendly spoken representation of an [`EqNode`].
pub fn equation_to_accessible_label(node: &EqNode) -> String {
    let mut parts: Vec<String> = Vec::new();
    collect_speech(node, &mut parts);
    parts.join(" ")
}

fn collect_speech(node: &EqNode, out: &mut Vec<String>) {
    match node {
        EqNode::Symbol(s) => {
            let norm = normalize_hancom_pua(s);
            let sym = lookup_math_symbol(norm.trim()).unwrap_or(norm.trim());
            let spoken = match sym {
                "+" => "plus",
                "-" | "\u{2212}" => "minus",
                "=" => "equals",
                "±" => "plus or minus",
                "∓" => "minus or plus",
                "×" | "·" => "times",
                "÷" => "divided by",
                "≠" => "not equal to",
                "≤" => "less than or equal to",
                "≥" => "greater than or equal to",
                "<" => "less than",
                ">" => "greater than",
                "∑" => "sum",
                "∏" => "product",
                "∫" => "integral",
                "∞" => "infinity",
                "→" => "maps to",
                "⇒" => "implies",
                "⇔" => "if and only if",
                other => other,
            };
            if !spoken.is_empty() {
                out.push(spoken.to_string());
            }
        }
        EqNode::Text(t) => {
            if !t.trim().is_empty() {
                out.push(t.trim().to_string());
            }
        }
        EqNode::Space { .. } => {}
        EqNode::Row(items) => {
            for item in items {
                collect_speech(item, out);
            }
        }
        EqNode::Frac(num, den) => {
            out.push("fraction".to_string());
            collect_speech(num, out);
            out.push("over".to_string());
            collect_speech(den, out);
            out.push("end fraction".to_string());
        }
        EqNode::Atop(top, bot) | EqNode::Binom(top, bot) => {
            collect_speech(top, out);
            out.push("choose".to_string());
            collect_speech(bot, out);
        }
        EqNode::Sqrt(body) => {
            out.push("square root of".to_string());
            collect_speech(body, out);
            out.push("end root".to_string());
        }
        EqNode::Root(idx, body) => {
            out.push("root".to_string());
            collect_speech(idx, out);
            out.push("of".to_string());
            collect_speech(body, out);
            out.push("end root".to_string());
        }
        EqNode::SubSup { base, sub, sup } => {
            collect_speech(base, out);
            if let Some(s) = sub.as_deref() {
                out.push("subscript".to_string());
                collect_speech(s, out);
            }
            if let Some(p) = sup.as_deref() {
                out.push("to the power".to_string());
                collect_speech(p, out);
            }
        }
        EqNode::PreScript { base, lsub, lsup } => {
            if let Some(ls) = lsub.as_deref() {
                out.push("left subscript".to_string());
                collect_speech(ls, out);
            }
            if let Some(lp) = lsup.as_deref() {
                out.push("left superscript".to_string());
                collect_speech(lp, out);
            }
            collect_speech(base, out);
        }
        EqNode::Limits { op, from, to } => {
            collect_speech(op, out);
            if let Some(f) = from.as_deref() {
                out.push("from".to_string());
                collect_speech(f, out);
            }
            if let Some(t) = to.as_deref() {
                out.push("to".to_string());
                collect_speech(t, out);
            }
        }
        EqNode::Rel { op, over, under } => {
            collect_speech(op, out);
            if let Some(o) = over.as_deref() {
                out.push("with".to_string());
                collect_speech(o, out);
                out.push("above".to_string());
            }
            if let Some(u) = under.as_deref() {
                out.push("with".to_string());
                collect_speech(u, out);
                out.push("below".to_string());
            }
        }
        EqNode::BraceAnnotation {
            over,
            body,
            annotation,
        } => {
            out.push(if *over { "overbrace" } else { "underbrace" }.to_string());
            collect_speech(body, out);
            if let Some(a) = annotation.as_deref() {
                out.push("labeled".to_string());
                collect_speech(a, out);
            }
        }
        EqNode::ExtArrow { over, under, .. } => {
            out.push("arrow".to_string());
            if let Some(o) = over.as_deref() {
                out.push("above".to_string());
                collect_speech(o, out);
            }
            if let Some(u) = under.as_deref() {
                out.push("below".to_string());
                collect_speech(u, out);
            }
        }
        EqNode::Delimited { body, .. } => {
            out.push("grouped".to_string());
            collect_speech(body, out);
            out.push("end group".to_string());
        }
        EqNode::Matrix { rows, .. } => {
            let r_cnt = rows.len();
            let c_cnt = rows.iter().map(Vec::len).max().unwrap_or(0);
            out.push(format!("{r_cnt} by {c_cnt} matrix"));
            for (r_idx, row) in rows.iter().enumerate() {
                out.push(format!("row {}", r_idx + 1));
                for cell in row {
                    collect_speech(cell, out);
                }
            }
            out.push("end matrix".to_string());
        }
        EqNode::Pile(items) | EqNode::AlignedPile { items, .. } => {
            for item in items {
                collect_speech(item, out);
            }
        }
        EqNode::LongDiv(div, dv) => {
            collect_speech(dv, out);
            out.push("long divided by".to_string());
            collect_speech(div, out);
        }
        EqNode::Ladder { rows, .. } => {
            out.push(format!("division table with {} rows", rows.len()));
        }
        EqNode::Benzene { substituents, .. } => {
            out.push(format!(
                "benzene ring with {} substituents",
                substituents.len()
            ));
        }
        EqNode::ChemRing {
            sides,
            substituents,
            ..
        } => {
            out.push(format!(
                "{sides}-membered ring with {} substituents",
                substituents.len()
            ));
        }
        EqNode::Decorated { kind, body } => {
            let name = match kind {
                EqDecoration::Hat => "hat",
                EqDecoration::Bar | EqDecoration::Overline => "bar",
                EqDecoration::Vec => "vector",
                EqDecoration::Tilde => "tilde",
                EqDecoration::Dot => "dot",
                EqDecoration::Ddot => "double dot",
                EqDecoration::Under | EqDecoration::Underline => "underline",
                EqDecoration::Box => "boxed",
                EqDecoration::Check => "check",
                EqDecoration::Acute => "acute",
                EqDecoration::Grave => "grave",
                EqDecoration::Breve => "breve",
                EqDecoration::Arch => "arc",
                EqDecoration::Dyad => "dyad",
                EqDecoration::Cancel => "cancelled",
                EqDecoration::Prime => "prime",
                EqDecoration::Dprime => "double prime",
                EqDecoration::Tprime => "triple prime",
            };
            collect_speech(body, out);
            out.push(name.to_string());
        }
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. } => collect_speech(body, out),
        EqNode::Phantom { .. } => {}
    }
}

/// Structural validation report for serialized MathML XML.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MathMlValidationReport {
    pub is_valid: bool,
    pub root_is_math: bool,
    pub total_elements: usize,
    pub max_depth: usize,
    pub errors: Vec<String>,
}

/// Validate MathML 3.0 / Core XML tag balance, root `<math>`, and required child arity
/// (`mfrac`==2, `mroot`==2, `msub`==2, `msup`==2, `msubsup`==3, `munder`==2, `mover`==2, `munderover`==3).
pub fn validate_mathml_balance(xml: &str) -> MathMlValidationReport {
    let mut report = MathMlValidationReport::default();
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    // Stack entries: (tag_name, direct_child_element_count)
    let mut stack: Vec<(String, usize)> = Vec::new();
    let mut seen_root = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if let Some(parent) = stack.last_mut() {
                    parent.1 += 1;
                } else if !seen_root {
                    seen_root = true;
                    report.root_is_math = tag == "math";
                    if !report.root_is_math {
                        report
                            .errors
                            .push(format!("Expected root <math>, found <{tag}>"));
                    }
                } else {
                    report
                        .errors
                        .push(format!("Unexpected second root element <{tag}>"));
                }
                stack.push((tag, 0));
                report.total_elements += 1;
                if stack.len() > report.max_depth {
                    report.max_depth = stack.len();
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if let Some(parent) = stack.last_mut() {
                    parent.1 += 1;
                } else if !seen_root {
                    seen_root = true;
                    report.root_is_math = tag == "math";
                }
                report.total_elements += 1;
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                match stack.pop() {
                    Some((open_tag, child_count)) => {
                        if open_tag != tag {
                            report.errors.push(format!(
                                "Mismatched closing tag: opened <{open_tag}>, closed </{tag}>"
                            ));
                        } else if let Some(expected) = required_mathml_arity(&open_tag)
                            && child_count != expected
                        {
                            report.errors.push(format!(
                                "<{open_tag}> requires exactly {expected} child elements, found {child_count}"
                            ));
                        }
                    }
                    None => {
                        report
                            .errors
                            .push(format!("Unexpected closing tag </{tag}> with empty stack"));
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                report.errors.push(format!("XML parse error: {err}"));
                break;
            }
            _ => {}
        }
        buf.clear();
    }

    if !stack.is_empty() {
        for (unclosed, _) in stack {
            report.errors.push(format!("Unclosed tag <{unclosed}>"));
        }
    }
    if !seen_root {
        report.errors.push("Empty MathML payload".to_string());
    }

    report.is_valid = report.root_is_math && report.errors.is_empty();
    report
}

const fn required_mathml_arity(tag: &str) -> Option<usize> {
    match tag.as_bytes() {
        b"mfrac" | b"mroot" | b"msub" | b"msup" | b"munder" | b"mover" => Some(2),
        b"msubsup" | b"munderover" => Some(3),
        _ => None,
    }
}

// ============================================================================
// Part 2: ARIA 1.2 & DPUB-ARIA 1.1 Semantic Enrichment
// ============================================================================

/// W3C Digital Publishing WAI-ARIA 1.1 (`DPUB-ARIA`) role taxonomy mapped to both
/// `role="doc-..."` and `epub:type="..."`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DpubRole {
    DocAbstract,
    DocAcknowledgments,
    DocAppendix,
    DocBacklink,
    DocBibliography,
    DocChapter,
    DocColophon,
    DocConclusion,
    DocCover,
    DocDedication,
    DocEndnote,
    DocEndnotes,
    DocEpigraph,
    DocFootnote,
    DocForeword,
    DocGlossary,
    DocIndex,
    DocIntroduction,
    DocNoteref,
    DocNotice,
    DocPagebreak,
    DocPagelist,
    DocPart,
    DocPreface,
    DocPullquote,
    DocSubtitle,
    DocTip,
    DocToc,
}

impl DpubRole {
    /// Canonical ARIA `role="..."` attribute value.
    pub const fn as_aria_role(self) -> &'static str {
        match self {
            Self::DocAbstract => "doc-abstract",
            Self::DocAcknowledgments => "doc-acknowledgments",
            Self::DocAppendix => "doc-appendix",
            Self::DocBacklink => "doc-backlink",
            Self::DocBibliography => "doc-bibliography",
            Self::DocChapter => "doc-chapter",
            Self::DocColophon => "doc-colophon",
            Self::DocConclusion => "doc-conclusion",
            Self::DocCover => "doc-cover",
            Self::DocDedication => "doc-dedication",
            Self::DocEndnote => "doc-endnote",
            Self::DocEndnotes => "doc-endnotes",
            Self::DocEpigraph => "doc-epigraph",
            Self::DocFootnote => "doc-footnote",
            Self::DocForeword => "doc-foreword",
            Self::DocGlossary => "doc-glossary",
            Self::DocIndex => "doc-index",
            Self::DocIntroduction => "doc-introduction",
            Self::DocNoteref => "doc-noteref",
            Self::DocNotice => "doc-notice",
            Self::DocPagebreak => "doc-pagebreak",
            Self::DocPagelist => "doc-pagelist",
            Self::DocPart => "doc-part",
            Self::DocPreface => "doc-preface",
            Self::DocPullquote => "doc-pullquote",
            Self::DocSubtitle => "doc-subtitle",
            Self::DocTip => "doc-tip",
            Self::DocToc => "doc-toc",
        }
    }

    /// Canonical EPUB 3.3 Structural Semantics Vocabulary `epub:type="..."` value.
    pub const fn as_epub_type(self) -> &'static str {
        match self {
            Self::DocAbstract => "abstract",
            Self::DocAcknowledgments => "acknowledgments",
            Self::DocAppendix => "appendix",
            Self::DocBacklink => "backlink",
            Self::DocBibliography => "bibliography",
            Self::DocChapter => "chapter",
            Self::DocColophon => "colophon",
            Self::DocConclusion => "conclusion",
            Self::DocCover => "cover",
            Self::DocDedication => "dedication",
            Self::DocEndnote => "endnote",
            Self::DocEndnotes => "endnotes",
            Self::DocEpigraph => "epigraph",
            Self::DocFootnote => "footnote",
            Self::DocForeword => "foreword",
            Self::DocGlossary => "glossary",
            Self::DocIndex => "index",
            Self::DocIntroduction => "introduction",
            Self::DocNoteref => "noteref",
            Self::DocNotice => "notice",
            Self::DocPagebreak => "pagebreak",
            Self::DocPagelist => "page-list",
            Self::DocPart => "part",
            Self::DocPreface => "preface",
            Self::DocPullquote => "pullquote",
            Self::DocSubtitle => "subtitle",
            Self::DocTip => "tip",
            Self::DocToc => "toc",
        }
    }

    /// Format `role="doc-..."` plus optional `epub:type="..."` attribute fragment.
    pub fn format_attrs(self, include_epub_type: bool) -> String {
        if include_epub_type {
            format!(
                "role=\"{}\" epub:type=\"{}\"",
                self.as_aria_role(),
                self.as_epub_type()
            )
        } else {
            format!("role=\"{}\"", self.as_aria_role())
        }
    }
}

/// Bidirectional footnote & endnote registry managing matched `doc-noteref` <-> `doc-footnote`
/// / `doc-endnote` <-> `doc-backlink` IDs.
#[derive(Debug, Clone, Default)]
pub struct FootnoteRegistry {
    records: Vec<FootnoteRecord>,
    next_seq: usize,
}

impl FootnoteRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a footnote or endnote and return the inline HTML anchor (`role="doc-noteref"`).
    pub fn register_and_render_ref(
        &mut self,
        display_number: u16,
        is_endnote: bool,
        body_html: String,
        plain_text: String,
        class_prefix: &str,
        include_epub_type: bool,
    ) -> String {
        self.next_seq += 1;
        let seq = self.next_seq;
        let kind_tag = if is_endnote { "en" } else { "fn" };
        let ref_id = format!("noteref-{kind_tag}-{seq}");
        let note_id = format!("{kind_tag}-{seq}");

        self.records.push(FootnoteRecord {
            sequence: seq,
            display_number,
            is_endnote,
            ref_id: ref_id.clone(),
            note_id: note_id.clone(),
            body_html,
            plain_text,
        });

        let attrs = DpubRole::DocNoteref.format_attrs(include_epub_type);
        let label = if is_endnote {
            format!("Endnote {display_number}")
        } else {
            format!("Footnote {display_number}")
        };
        let pfx = escape_attr(class_prefix);
        format!(
            "<a id=\"{ref_id}\" href=\"#{note_id}\" class=\"{pfx}-noteref\" {attrs} aria-label=\"{}\" aria-describedby=\"{note_id}\"><sup>[{display_number}]</sup></a>",
            escape_attr(&label)
        )
    }

    pub fn records(&self) -> &[FootnoteRecord] {
        &self.records
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Render the complete DPUB-ARIA footnotes & endnotes `<section>` with bidirectional
    /// `role="doc-backlink"` return anchors.
    pub fn render_notes_section(&self, class_prefix: &str, include_epub_type: bool) -> String {
        if self.records.is_empty() {
            return String::new();
        }
        let pfx = escape_attr(class_prefix);
        let footnotes: Vec<&FootnoteRecord> =
            self.records.iter().filter(|r| !r.is_endnote).collect();
        let endnotes: Vec<&FootnoteRecord> = self.records.iter().filter(|r| r.is_endnote).collect();

        let mut out = String::with_capacity(512 + self.records.len() * 192);

        if !footnotes.is_empty() {
            let sec_attrs = if include_epub_type {
                "role=\"doc-endnotes\" epub:type=\"footnotes\""
            } else {
                "role=\"doc-endnotes\""
            };
            let _ = writeln!(
                out,
                "<section id=\"doc-footnotes\" class=\"{pfx}-footnotes\" {sec_attrs} aria-label=\"Footnotes\">"
            );
            out.push_str("  <h2 class=\"hwp-u-sr-only\">Footnotes</h2>\n");
            for rec in footnotes {
                append_note_aside(&mut out, rec, pfx.as_str(), include_epub_type);
            }
            out.push_str("</section>\n");
        }

        if !endnotes.is_empty() {
            let sec_attrs = DpubRole::DocEndnotes.format_attrs(include_epub_type);
            let _ = writeln!(
                out,
                "<section id=\"doc-endnotes\" class=\"{pfx}-footnotes\" {sec_attrs} aria-label=\"Endnotes\">"
            );
            out.push_str("  <h2>Endnotes</h2>\n");
            for rec in endnotes {
                append_note_aside(&mut out, rec, pfx.as_str(), include_epub_type);
            }
            out.push_str("</section>\n");
        }

        out
    }
}

fn append_note_aside(out: &mut String, rec: &FootnoteRecord, pfx: &str, include_epub_type: bool) {
    let note_role = if rec.is_endnote {
        DpubRole::DocEndnote
    } else {
        DpubRole::DocFootnote
    };
    let note_attrs = note_role.format_attrs(include_epub_type);
    let back_attrs = DpubRole::DocBacklink.format_attrs(include_epub_type);
    let _ = writeln!(
        out,
        "  <aside id=\"{}\" class=\"{pfx}-footnote-item\" {note_attrs}>",
        escape_attr(&rec.note_id)
    );
    let _ = write!(
        out,
        "    <span class=\"{pfx}-footnote-num\">[{}]</span> ",
        rec.display_number
    );
    out.push_str(&rec.body_html);
    let _ = writeln!(
        out,
        " <a href=\"#{}\" class=\"{pfx}-backlink\" {back_attrs} aria-label=\"Return to note reference {}\">&#8617;</a>",
        escape_attr(&rec.ref_id),
        rec.display_number
    );
    out.push_str("  </aside>\n");
}

/// Audit report verifying bidirectional DPUB-ARIA footnote/endnote link integrity in HTML/XHTML.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FootnoteLinkAudit {
    pub noteref_count: usize,
    pub footnote_count: usize,
    pub backlink_count: usize,
    pub missing_note_targets: Vec<String>,
    pub missing_backlink_targets: Vec<String>,
    pub notes_without_backlink: Vec<String>,
    pub is_complete_roundtrip: bool,
}

/// Inspect an HTML/XHTML string and verify that every `role="doc-noteref"` resolves to a
/// matching `role="doc-footnote"` or `role="doc-endnote"` ID, and every note contains a
/// `role="doc-backlink"` pointing back to the referencing `doc-noteref` ID.
pub fn verify_footnote_roundtrip(html: &str) -> FootnoteLinkAudit {
    let mut audit = FootnoteLinkAudit::default();
    let mut noteref_ids: BTreeSet<String> = BTreeSet::new();
    let mut noteref_targets: Vec<String> = Vec::new();
    let mut note_ids: BTreeSet<String> = BTreeSet::new();
    let mut backlink_targets: Vec<String> = Vec::new();
    let mut note_has_backlink: BTreeMap<String, bool> = BTreeMap::new();

    let mut active_note_id: Option<String> = None;

    // Lightweight attribute scanner that works on both HTML5 and strict XHTML5
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(rel_end) = html[i..].find('>')
        {
            let tag_slice = &html[i + 1..i + rel_end];
            let trimmed = tag_slice.trim();
            if trimmed.starts_with("/aside") || trimmed.starts_with("/li") {
                active_note_id = None;
            } else if !trimmed.starts_with('/')
                && !trimmed.starts_with('!')
                && !trimmed.starts_with('?')
            {
                let role = extract_html_attr(trimmed, "role");
                let id = extract_html_attr(trimmed, "id");
                let href = extract_html_attr(trimmed, "href");

                match role.as_deref() {
                    Some("doc-noteref") => {
                        audit.noteref_count += 1;
                        if let Some(rid) = id {
                            noteref_ids.insert(rid);
                        }
                        if let Some(h) = href
                            && let Some(target) = h.strip_prefix('#')
                        {
                            noteref_targets.push(target.to_string());
                        }
                    }
                    Some("doc-footnote") | Some("doc-endnote") => {
                        audit.footnote_count += 1;
                        if let Some(nid) = id {
                            note_ids.insert(nid.clone());
                            note_has_backlink.entry(nid.clone()).or_insert(false);
                            active_note_id = Some(nid);
                        }
                    }
                    Some("doc-backlink") => {
                        audit.backlink_count += 1;
                        if let Some(h) = href
                            && let Some(target) = h.strip_prefix('#')
                        {
                            backlink_targets.push(target.to_string());
                        }
                        if let Some(nid) = &active_note_id {
                            note_has_backlink.insert(nid.clone(), true);
                        }
                    }
                    _ => {}
                }
            }
            i += rel_end + 1;
            continue;
        }
        i += 1;
    }

    for target in &noteref_targets {
        if !note_ids.contains(target) {
            audit.missing_note_targets.push(target.clone());
        }
    }
    for target in &backlink_targets {
        if !noteref_ids.contains(target) {
            audit.missing_backlink_targets.push(target.clone());
        }
    }
    for (nid, has_bl) in &note_has_backlink {
        if !*has_bl {
            audit.notes_without_backlink.push(nid.clone());
        }
    }

    audit.is_complete_roundtrip = audit.noteref_count == audit.footnote_count
        && audit.backlink_count >= audit.footnote_count
        && audit.missing_note_targets.is_empty()
        && audit.missing_backlink_targets.is_empty()
        && audit.notes_without_backlink.is_empty();

    audit
}

fn extract_html_attr(tag_inner: &str, attr_name: &str) -> Option<String> {
    let pattern = format!("{attr_name}=\"");
    let mut search_from = 0;
    while let Some(pos) = tag_inner[search_from..].find(&pattern) {
        let abs = search_from + pos;
        let preceded_ok = abs == 0 || tag_inner.as_bytes()[abs - 1].is_ascii_whitespace();
        if preceded_ok {
            let val_start = abs + pattern.len();
            if let Some(val_end) = tag_inner[val_start..].find('"') {
                return Some(tag_inner[val_start..val_start + val_end].to_string());
            }
            return None;
        }
        search_from = abs + pattern.len();
    }
    None
}

// ============================================================================
// Part 3: Accessible Table Analyzer (<th scope> + <td headers> + rowspan/colspan)
// ============================================================================

/// Semantic header scope for HTML5 `<th>` elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeaderScope {
    Col,
    ColGroup,
    Row,
    RowGroup,
}

impl HeaderScope {
    pub const fn as_attr(self) -> &'static str {
        match self {
            Self::Col => "col",
            Self::ColGroup => "colgroup",
            Self::Row => "row",
            Self::RowGroup => "rowgroup",
        }
    }
}

/// Accessibility metadata computed for a single [`TableCell`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibleCellMeta {
    pub row_idx: usize,
    pub col_idx: usize,
    pub row_span: u16,
    pub col_span: u16,
    pub is_header: bool,
    pub header_id: Option<String>,
    pub scope: Option<HeaderScope>,
    /// Space-separated governing `<th id>` references for data cells (`headers="..."`).
    pub headers: Vec<String>,
    /// Human-readable column header label for mobile `data-label="..."` reflow.
    pub data_label: String,
}

/// Complete 2D accessibility analysis of a Hancom [`Table`].
#[derive(Debug, Clone)]
pub struct AccessibleTableAnalysis {
    pub table_id: u32,
    pub row_count: usize,
    pub col_count: usize,
    /// Number of leading rows belonging to `<thead>`.
    pub thead_row_count: usize,
    /// Per-row analyzed cells matching `table.rows[r].cells[i]`.
    pub row_cells: Vec<Vec<AccessibleCellMeta>>,
}

/// Analyze a [`Table`] using a 2D occupancy grid to assign deterministic `<th id>`,
/// `scope="col|colgroup|row|rowgroup"`, and `<td headers="...">` linking across arbitrary
/// `rowspan` and `colspan` merges.
pub fn analyze_accessible_table(table: &Table) -> AccessibleTableAnalysis {
    let row_count = table.rows.len();
    let col_count = usize::from(table.col_count.max(1));

    // Determine contiguous leading header rows (`<thead>`).
    let mut thead_row_count = 0usize;
    for row in &table.rows {
        if !row.cells.is_empty() && row.cells.iter().all(|c| c.is_header) {
            thead_row_count += 1;
        } else {
            break;
        }
    }
    if thead_row_count == 0 && row_count > 1 && table.repeat_header {
        // Fallback: if repeat_header is set and first row has text, treat row 0 as thead.
        if table
            .rows
            .first()
            .is_some_and(|r| r.cells.iter().any(|c| c.is_header))
        {
            thead_row_count = 1;
        }
    }
    // Never put the entire table inside <thead> if there are body rows; keep at least 1 row in tbody when >1 rows.
    if row_count > 1 && thead_row_count >= row_count {
        thead_row_count = 1;
    }

    // Track column header IDs and labels per column index, plus row header IDs per row index.
    let mut col_header_ids: Vec<Vec<String>> = vec![Vec::new(); col_count];
    let mut col_labels: Vec<String> = vec![String::new(); col_count];
    let mut row_header_ids: Vec<Vec<String>> = vec![Vec::new(); row_count];

    // 2D occupancy matrix to resolve logical (r, c) even if cell.col wasn't pre-populated accurately.
    let mut occupied: Vec<Vec<bool>> = vec![vec![false; col_count]; row_count];
    let mut placed_coords: Vec<Vec<(usize, usize, u16, u16)>> = Vec::with_capacity(row_count);

    for (r_idx, row) in table.rows.iter().enumerate() {
        let mut row_coords = Vec::with_capacity(row.cells.len());
        let mut cursor_col = 0usize;
        for cell in &row.cells {
            let cs = cell.col_span.max(1);
            let rs = cell.row_span.max(1);

            let mut target_col = usize::from(cell.col);
            if target_col >= col_count || occupied[r_idx][target_col] {
                while cursor_col < col_count && occupied[r_idx][cursor_col] {
                    cursor_col += 1;
                }
                target_col = cursor_col.min(col_count.saturating_sub(1));
            }
            cursor_col = target_col.saturating_add(usize::from(cs));

            let r_end = (r_idx + usize::from(rs)).min(row_count);
            let c_end = (target_col + usize::from(cs)).min(col_count);
            for occ_row in &mut occupied[r_idx..r_end] {
                for slot in &mut occ_row[target_col..c_end] {
                    *slot = true;
                }
            }
            row_coords.push((r_idx, target_col, rs, cs));
        }
        placed_coords.push(row_coords);
    }

    // Pass 1: Identify all header cells (`<th>`), assign IDs & scopes, and record column/row header maps.
    let mut raw_meta: Vec<Vec<AccessibleCellMeta>> = Vec::with_capacity(row_count);
    for (r_idx, row) in table.rows.iter().enumerate() {
        let in_thead = r_idx < thead_row_count;
        let mut metas = Vec::with_capacity(row.cells.len());

        for (c_pos, cell) in row.cells.iter().enumerate() {
            let (_, col_idx, rs, cs) = placed_coords[r_idx][c_pos];
            let is_col_header = in_thead || (r_idx == 0 && cell.is_header);
            let is_row_header = !is_col_header && cell.is_header && col_idx == 0;
            let is_header = is_col_header || is_row_header;

            let (header_id, scope) = if is_header {
                let hid = format!("tbl-{}-h-{r_idx}-{col_idx}", table.id);
                let sc = if is_col_header {
                    if cs > 1 {
                        HeaderScope::ColGroup
                    } else {
                        HeaderScope::Col
                    }
                } else if rs > 1 {
                    HeaderScope::RowGroup
                } else {
                    HeaderScope::Row
                };

                if is_col_header {
                    let text = cell.plain_text().trim().to_string();
                    for cc in col_idx..(col_idx + usize::from(cs)).min(col_count) {
                        col_header_ids[cc].push(hid.clone());
                        if !text.is_empty() {
                            if col_labels[cc].is_empty() {
                                col_labels[cc] = text.clone();
                            } else {
                                col_labels[cc].push_str(" / ");
                                col_labels[cc].push_str(&text);
                            }
                        }
                    }
                } else {
                    let r_end = (r_idx + usize::from(rs)).min(row_count);
                    for row_ids in &mut row_header_ids[r_idx..r_end] {
                        row_ids.push(hid.clone());
                    }
                }

                (Some(hid), Some(sc))
            } else {
                (None, None)
            };

            metas.push(AccessibleCellMeta {
                row_idx: r_idx,
                col_idx,
                row_span: rs,
                col_span: cs,
                is_header,
                header_id,
                scope,
                headers: Vec::new(),
                data_label: String::new(),
            });
        }
        raw_meta.push(metas);
    }

    // Pass 2: Attach governing `headers="..."` and `data-label="..."` to every data cell (`<td>`).
    for (r_idx, metas) in raw_meta.iter_mut().enumerate() {
        for meta in metas.iter_mut() {
            if meta.is_header {
                continue;
            }
            let mut linked: Vec<String> = Vec::new();
            let c_end = (meta.col_idx + usize::from(meta.col_span)).min(col_count);
            for col_ids in &col_header_ids[meta.col_idx..c_end] {
                for hid in col_ids {
                    if !linked.contains(hid) {
                        linked.push(hid.clone());
                    }
                }
            }
            let r_end = (r_idx + usize::from(meta.row_span)).min(row_count);
            for row_ids in &row_header_ids[r_idx..r_end] {
                for hid in row_ids {
                    if !linked.contains(hid) {
                        linked.push(hid.clone());
                    }
                }
            }
            meta.headers = linked;
            if let Some(lbl) = col_labels.get(meta.col_idx) {
                meta.data_label = lbl.clone();
            }
        }
    }

    AccessibleTableAnalysis {
        table_id: table.id,
        row_count,
        col_count,
        thead_row_count,
        row_cells: raw_meta,
    }
}

/// Options for rendering an accessible HTML5/XHTML5 table.
#[derive(Debug, Clone)]
pub struct AccessibleTableRenderOptions<'a> {
    pub class_prefix: &'a str,
    pub caption: Option<&'a str>,
    pub use_grid_subgrid: bool,
    pub enable_mobile_reflow: bool,
    pub table_border_class: Option<&'a str>,
}

/// Render an accessible `<table>` using [`analyze_accessible_table`], delegating cell inner
/// HTML rendering and border class lookup to caller-supplied closures.
pub fn render_accessible_table<FCell, FBorder>(
    out: &mut String,
    table: &Table,
    opts: &AccessibleTableRenderOptions<'_>,
    mut render_cell_body: FCell,
    mut border_class_for: FBorder,
) where
    FCell: FnMut(&mut String, &TableCell),
    FBorder: FnMut(u16) -> Option<String>,
{
    let analysis = analyze_accessible_table(table);
    let pfx = escape_attr(opts.class_prefix);

    let _ = writeln!(out, "<div class=\"{pfx}-table-wrap\">");

    let mut tbl_classes = format!("{pfx}-table");
    if opts.use_grid_subgrid {
        // Subgrid works cleanly on regular grids without rowspans; keep border-collapse table semantics for complex rowspans.
        let has_rowspan = table
            .rows
            .iter()
            .any(|r| r.cells.iter().any(|c| c.row_span > 1));
        if !has_rowspan {
            let _ = write!(tbl_classes, " {pfx}-table-grid");
        }
    }
    if opts.enable_mobile_reflow {
        let _ = write!(tbl_classes, " {pfx}-table-reflow");
    }
    if let Some(bf_cls) = opts.table_border_class {
        let _ = write!(tbl_classes, " {}", escape_attr(bf_cls));
    }

    let _ = writeln!(
        out,
        "  <table id=\"table-{}\" class=\"{tbl_classes}\" role=\"table\" aria-rowcount=\"{}\" aria-colcount=\"{}\" style=\"--hwp-cols:{};\">",
        table.id, analysis.row_count, analysis.col_count, analysis.col_count
    );

    if let Some(cap) = opts.caption
        && !cap.trim().is_empty()
    {
        let _ = writeln!(out, "    <caption>{}</caption>", escape_html(cap.trim()));
    }

    if analysis.thead_row_count > 0 {
        out.push_str("    <thead>\n");
        for r_idx in 0..analysis.thead_row_count {
            emit_table_row(
                out,
                &table.rows[r_idx].cells,
                &analysis.row_cells[r_idx],
                r_idx,
                &mut render_cell_body,
                &mut border_class_for,
            );
        }
        out.push_str("    </thead>\n");
    }

    if analysis.thead_row_count < table.rows.len() {
        out.push_str("    <tbody>\n");
        for r_idx in analysis.thead_row_count..table.rows.len() {
            emit_table_row(
                out,
                &table.rows[r_idx].cells,
                &analysis.row_cells[r_idx],
                r_idx,
                &mut render_cell_body,
                &mut border_class_for,
            );
        }
        out.push_str("    </tbody>\n");
    }

    out.push_str("  </table>\n</div>\n");
}

fn emit_table_row<FCell, FBorder>(
    out: &mut String,
    cells: &[TableCell],
    metas: &[AccessibleCellMeta],
    row_idx: usize,
    render_cell_body: &mut FCell,
    border_class_for: &mut FBorder,
) where
    FCell: FnMut(&mut String, &TableCell),
    FBorder: FnMut(u16) -> Option<String>,
{
    let _ = writeln!(out, "      <tr aria-rowindex=\"{}\">", row_idx + 1);
    for (cell, meta) in cells.iter().zip(metas.iter()) {
        let tag = if meta.is_header { "th" } else { "td" };
        let _ = write!(out, "        <{tag}");

        if let Some(hid) = &meta.header_id {
            let _ = write!(out, " id=\"{}\"", escape_attr(hid));
        }
        if let Some(scope) = meta.scope {
            let _ = write!(out, " scope=\"{}\"", scope.as_attr());
        }
        if !meta.is_header && !meta.headers.is_empty() {
            let joined = meta.headers.join(" ");
            let _ = write!(out, " headers=\"{}\"", escape_attr(&joined));
        }
        if !meta.is_header && !meta.data_label.is_empty() {
            let _ = write!(out, " data-label=\"{}\"", escape_attr(&meta.data_label));
        }
        if meta.col_span > 1 {
            let _ = write!(out, " colspan=\"{}\"", meta.col_span);
        }
        if meta.row_span > 1 {
            let _ = write!(out, " rowspan=\"{}\"", meta.row_span);
        }
        let _ = write!(out, " aria-colindex=\"{}\"", meta.col_idx + 1);

        if let Some(bf_cls) = border_class_for(cell.border_fill_id) {
            let _ = write!(out, " class=\"{}\"", escape_attr(&bf_cls));
        }

        if let Some(formula) = &cell.formula
            && !formula.trim().is_empty()
        {
            let _ = write!(out, " data-formula=\"{}\"", escape_attr(formula.trim()));
        }

        // Inline style for vertical alignment & Grid/Subgrid span custom properties
        let valign = match cell.vertical_align {
            VerticalAlign::Top => "top",
            VerticalAlign::Center => "middle",
            VerticalAlign::Bottom => "bottom",
        };
        let _ = write!(
            out,
            " style=\"vertical-align:{valign};--cell-colspan:{};--cell-rowspan:{};\"",
            meta.col_span, meta.row_span
        );

        out.push('>');
        render_cell_body(out, cell);
        let _ = writeln!(out, "</{tag}>");
    }
    out.push_str("      </tr>\n");
}

// ============================================================================
// Part 4: Figure, Pagebreak, Ruby/Dutmal, Skip Links & TOC Nav Helpers
// ============================================================================

/// Wrap visual or mathematical content inside an accessible `<figure>` with `<figcaption>`.
pub fn render_accessible_figure(
    figure_id: &str,
    inner_html: &str,
    caption: Option<&str>,
    class_prefix: &str,
) -> String {
    let pfx = escape_attr(class_prefix);
    let fid = escape_attr(figure_id);
    let mut out = String::with_capacity(inner_html.len() + 160);
    if let Some(cap) = caption
        && !cap.trim().is_empty()
    {
        let cap_id = format!("{fid}-caption");
        let _ = writeln!(
            out,
            "<figure id=\"{fid}\" class=\"{pfx}-figure\" role=\"figure\" aria-labelledby=\"{cap_id}\">"
        );
        out.push_str("  ");
        out.push_str(inner_html);
        out.push('\n');
        let _ = writeln!(
            out,
            "  <figcaption id=\"{cap_id}\" class=\"{pfx}-figcaption\">{}</figcaption>",
            escape_html(cap.trim())
        );
        out.push_str("</figure>\n");
    } else {
        let _ = writeln!(
            out,
            "<figure id=\"{fid}\" class=\"{pfx}-figure\" role=\"figure\">"
        );
        out.push_str("  ");
        out.push_str(inner_html);
        out.push('\n');
        out.push_str("</figure>\n");
    }
    out
}

/// Emit a DPUB-ARIA print-correspondence pagebreak marker (`role="doc-pagebreak"`).
pub fn render_pagebreak_marker(
    page_number: usize,
    class_prefix: &str,
    include_epub_type: bool,
) -> String {
    let attrs = DpubRole::DocPagebreak.format_attrs(include_epub_type);
    let pfx = escape_attr(class_prefix);
    format!(
        "<span id=\"page-{page_number}\" class=\"{pfx}-pagebreak\" {attrs} aria-label=\"Page {page_number}\" data-page=\"{page_number}\"></span>"
    )
}

/// Render Hancom Dutmal (`덧말` / [`RubyText`]) into semantic HTML5 `<ruby>` / `<rt>` markup.
pub fn render_ruby_dutmal(ruby: &RubyText) -> String {
    let pos_css = match ruby.pos_type {
        RubyPosition::Bottom => " style=\"ruby-position:under;\"",
        RubyPosition::Top | RubyPosition::Center => " style=\"ruby-position:over;\"",
    };
    format!(
        "<ruby{pos_css}>{}<rp>(</rp><rt>{}</rt><rp>)</rp></ruby>",
        escape_html(&ruby.main_text),
        escape_html(&ruby.ruby_text)
    )
}

/// Emit WCAG 2.1 bypass block skip-links for keyboard & screen-reader users.
pub fn render_skip_links(class_prefix: &str, has_toc: bool) -> String {
    let pfx = escape_attr(class_prefix);
    let mut out = String::with_capacity(256);
    let _ = writeln!(
        out,
        "<nav class=\"{pfx}-skip-links\" aria-label=\"Skip navigation\">"
    );
    let _ = writeln!(
        out,
        "  <a class=\"{pfx}-skip-link\" href=\"#main-content\">Skip to main content</a>"
    );
    if has_toc {
        let _ = writeln!(
            out,
            "  <a class=\"{pfx}-skip-link\" href=\"#toc-nav\">Skip to table of contents</a>"
        );
    }
    out.push_str("</nav>\n");
    out
}

/// Emit a semantic nested `<nav role="doc-toc">` table of contents list from [`TocEntry`] items.
pub fn render_toc_nav(
    entries: &[TocEntry],
    class_prefix: &str,
    include_epub_type: bool,
    href_prefix: Option<&str>,
) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let pfx = escape_attr(class_prefix);
    let attrs = DpubRole::DocToc.format_attrs(include_epub_type);
    let mut out = String::with_capacity(256 + entries.len() * 80);
    let _ = writeln!(
        out,
        "<nav id=\"toc-nav\" class=\"{pfx}-toc\" {attrs} aria-label=\"Table of Contents\">"
    );
    out.push_str("  <ol>\n");
    for entry in entries {
        let target = if let Some(chapter_href) = &entry.chapter_href {
            if let Some(base) = href_prefix {
                format!("{base}{chapter_href}#{}", entry.id)
            } else {
                format!("{chapter_href}#{}", entry.id)
            }
        } else {
            format!("#{}", entry.id)
        };
        let level_clamped = entry.level.clamp(1, 6);
        let _ = writeln!(
            out,
            "    <li class=\"{pfx}-toc-l{level_clamped}\" data-level=\"{level_clamped}\"><a href=\"{}\">{}</a></li>",
            escape_attr(&target),
            escape_html(&entry.title)
        );
    }
    out.push_str("  </ol>\n</nav>\n");
    out
}
