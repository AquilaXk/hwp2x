//! Clean-Room XeLaTeX / LuaLaTeX Document Exporter.
//!
//! Emits clean, compilable XeLaTeX documents with `kotex` Korean typesetting, exact
//! `geometry` margins from `PageDef`, `booktabs`/`multirow`/`multicolumn`/`tabularx`
//! merged tables, `amsmath` equations converted via [`crate::renderer::equation::parse_equation`],
//! `graphicx` images, `hyperref` links, `\footnote`s, and `fancyhdr` headers/footers.

use crate::interop::normalized_bin_ext;
use crate::model::{
    Alignment, CharShape, Document, FieldKind, HeadingKind, InlineControl, Paragraph, Section,
    Table, TableCell, UnderlineKind,
};
use crate::renderer::equation::{
    EqDecoration, EqFontStyle, EqNode, ExtArrowDir, MatrixColAlign, MatrixKind, PhantomKind,
    PileAlign, parse_equation,
};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Options controlling XeLaTeX / LuaLaTeX document export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatexOptions {
    /// LaTeX document class (default `"article"`).
    pub document_class: String,
    /// Base font size in points (`10`, `11`, or `12`; default `10`).
    pub font_size_pt: u8,
    /// Load `\usepackage{kotex}` for Korean typesetting (default `true`).
    pub use_kotex: bool,
    /// Optional explicit Latin main font for `fontspec` (`\setmainfont`).
    pub main_font: Option<String>,
    /// Optional explicit Hangul main font for `kotex` (`\setmainhangulfont`).
    pub hangul_font: Option<String>,
    /// Emit `\maketitle` when document title is non-empty (default `false`).
    pub include_title_block: bool,
    /// Directory prefix used in `\includegraphics{...}` paths (default `"images"`).
    pub image_dir: String,
}

impl Default for LatexOptions {
    fn default() -> Self {
        Self {
            document_class: "article".to_string(),
            font_size_pt: 10,
            use_kotex: true,
            main_font: None,
            hangul_font: None,
            include_title_block: false,
            image_dir: "images".to_string(),
        }
    }
}

/// Escape plain text for LaTeX prose mode.
pub(crate) fn escape_latex(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\textbackslash{}"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '$' => out.push_str("\\$"),
            '&' => out.push_str("\\&"),
            '%' => out.push_str("\\%"),
            '#' => out.push_str("\\#"),
            '_' => out.push_str("\\_"),
            '~' => out.push_str("\\textasciitilde{}"),
            '^' => out.push_str("\\textasciicircum{}"),
            '\u{00A0}' => out.push('~'),
            c => out.push(c),
        }
    }
    out
}

/// Escape URL string for `\href{url}{...}` (escaping `%`, `#`, `{`, `}`).
fn escape_latex_url(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for ch in url.chars() {
        match ch {
            '%' => out.push_str("\\%"),
            '#' => out.push_str("\\#"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            c => out.push(c),
        }
    }
    out
}

/// Convert a Hancom Equation Script string into `amsmath` LaTeX via [`parse_equation`].
pub fn equation_script_to_latex(script: &str) -> String {
    let ast = parse_equation(script);
    eq_node_to_latex(&ast)
}

fn eq_node_to_latex(node: &EqNode) -> String {
    match node {
        EqNode::Symbol(sym) => map_eq_symbol_to_latex(sym),
        EqNode::Text(t) => format!("\\text{{{}}}", escape_latex(t)),
        EqNode::Space { em } => {
            if *em >= 1.5 {
                "\\qquad ".to_string()
            } else if *em >= 0.8 {
                "\\quad ".to_string()
            } else if *em >= 0.25 {
                "\\;".to_string()
            } else {
                "\\,".to_string()
            }
        }
        EqNode::Row(items) => {
            let mut out = String::new();
            for item in items {
                let piece = eq_node_to_latex(item);
                if !out.is_empty() && !piece.is_empty() && needs_latex_space(&out, &piece) {
                    out.push(' ');
                }
                out.push_str(&piece);
            }
            out
        }
        EqNode::Frac(num, den) => {
            format!(
                "\\frac{{{}}}{{{}}}",
                eq_node_to_latex(num),
                eq_node_to_latex(den)
            )
        }
        EqNode::Atop(top, bot) => {
            format!(
                "\\genfrac{{}}{{}}{{0pt}}{{}}{{{}}}{{{}}}",
                eq_node_to_latex(top),
                eq_node_to_latex(bot)
            )
        }
        EqNode::Binom(n, k) => {
            format!(
                "\\binom{{{}}}{{{}}}",
                eq_node_to_latex(n),
                eq_node_to_latex(k)
            )
        }
        EqNode::Sqrt(body) => format!("\\sqrt{{{}}}", eq_node_to_latex(body)),
        EqNode::Root(idx, body) => {
            format!(
                "\\sqrt[{}]{{{}}}",
                eq_node_to_latex(idx),
                eq_node_to_latex(body)
            )
        }
        EqNode::SubSup { base, sub, sup } => {
            let mut s = eq_node_to_latex(base);
            if let Some(sb) = sub {
                s.push_str(&format!("_{{{}}}", eq_node_to_latex(sb)));
            }
            if let Some(sp) = sup {
                s.push_str(&format!("^{{{}}}", eq_node_to_latex(sp)));
            }
            s
        }
        EqNode::PreScript { base, lsub, lsup } => {
            let mut pre = String::from("{}");
            if let Some(sb) = lsub {
                pre.push_str(&format!("_{{{}}}", eq_node_to_latex(sb)));
            }
            if let Some(sp) = lsup {
                pre.push_str(&format!("^{{{}}}", eq_node_to_latex(sp)));
            }
            format!("{pre}{}", eq_node_to_latex(base))
        }
        EqNode::Limits { op, from, to } => {
            let mut s = eq_node_to_latex(op);
            if let Some(f) = from {
                s.push_str(&format!("_{{{}}}", eq_node_to_latex(f)));
            }
            if let Some(t) = to {
                s.push_str(&format!("^{{{}}}", eq_node_to_latex(t)));
            }
            s
        }
        EqNode::Rel { op, over, under } => {
            let mut s = eq_node_to_latex(op);
            if let Some(o) = over {
                s = format!("\\overset{{{}}}{{{s}}}", eq_node_to_latex(o));
            }
            if let Some(u) = under {
                s = format!("\\underset{{{}}}{{{s}}}", eq_node_to_latex(u));
            }
            s
        }
        EqNode::BraceAnnotation {
            over,
            body,
            annotation,
        } => {
            let cmd = if *over { "\\overbrace" } else { "\\underbrace" };
            let mut s = format!("{cmd}{{{}}}", eq_node_to_latex(body));
            if let Some(ann) = annotation {
                let op = if *over { '^' } else { '_' };
                s.push_str(&format!("{op}{{{}}}", eq_node_to_latex(ann)));
            }
            s
        }
        EqNode::ExtArrow { dir, over, under } => {
            let cmd = match dir {
                ExtArrowDir::Right | ExtArrowDir::DoubleRight => "\\xrightarrow",
                ExtArrowDir::Left | ExtArrowDir::DoubleLeft => "\\xleftarrow",
                ExtArrowDir::LeftRight | ExtArrowDir::DoubleLeftRight => "\\xleftrightarrow",
            };
            let under_s = under
                .as_deref()
                .map(|u| format!("[{}]", eq_node_to_latex(u)))
                .unwrap_or_default();
            let over_s = over.as_deref().map(eq_node_to_latex).unwrap_or_default();
            format!("{cmd}{under_s}{{{over_s}}}")
        }
        EqNode::Delimited { left, right, body } => {
            format!(
                "\\left{} {} \\right{}",
                map_delim(left),
                eq_node_to_latex(body),
                map_delim(right)
            )
        }
        EqNode::Matrix {
            kind,
            rows,
            col_aligns,
            row_tags,
        } => {
            let env = match kind {
                MatrixKind::Plain => "matrix",
                MatrixKind::Paren => "pmatrix",
                MatrixKind::Bracket => "bmatrix",
                MatrixKind::Brace => "Bmatrix",
                MatrixKind::Det => "vmatrix",
                MatrixKind::Cases => "cases",
                MatrixKind::EqAlign | MatrixKind::EqAlignNumbered => "aligned",
            };
            let use_array = !col_aligns.is_empty() && matches!(kind, MatrixKind::Plain);
            let mut out = if use_array {
                let spec: String = col_aligns
                    .iter()
                    .map(|a| match a {
                        MatrixColAlign::Left => 'l',
                        MatrixColAlign::Center => 'c',
                        MatrixColAlign::Right => 'r',
                    })
                    .collect();
                format!("\\begin{{array}}{{{spec}}}")
            } else {
                format!("\\begin{{{env}}}")
            };
            for (ri, row) in rows.iter().enumerate() {
                if ri > 0 {
                    out.push_str(" \\\\ ");
                }
                let cols: Vec<String> = row.iter().map(eq_node_to_latex).collect();
                out.push_str(&cols.join(" & "));
                if let Some(Some(tag)) = row_tags.get(ri)
                    && !tag.is_empty()
                {
                    out.push_str(&format!(" \\quad \\text{{{}}}", escape_latex(tag)));
                }
            }
            if use_array {
                out.push_str("\\end{array}");
            } else {
                out.push_str(&format!("\\end{{{env}}}"));
            }
            out
        }
        EqNode::Pile(items) => {
            let rows: Vec<String> = items.iter().map(eq_node_to_latex).collect();
            format!("\\begin{{array}}{{c}}{}\\end{{array}}", rows.join(" \\\\ "))
        }
        EqNode::AlignedPile { align, items } => {
            let c = match align {
                PileAlign::Left => 'l',
                PileAlign::Center => 'c',
                PileAlign::Right => 'r',
            };
            let rows: Vec<String> = items.iter().map(eq_node_to_latex).collect();
            format!(
                "\\begin{{array}}{{{c}}}{}\\end{{array}}",
                rows.join(" \\\\ ")
            )
        }
        EqNode::LongDiv(divisor, dividend) => {
            format!(
                "{} \\overline{{\\smash{{)}}\\,{}}}",
                eq_node_to_latex(divisor),
                eq_node_to_latex(dividend)
            )
        }
        EqNode::Ladder { rows, .. } => {
            let lines: Vec<String> = rows
                .iter()
                .map(|r| {
                    r.iter()
                        .map(eq_node_to_latex)
                        .collect::<Vec<_>>()
                        .join(" & ")
                })
                .collect();
            format!("\\begin{{matrix}}{}\\end{{matrix}}", lines.join(" \\\\ "))
        }
        EqNode::Benzene { substituents, .. } => {
            if substituents.is_empty() {
                "\\text{[Benzene]}".to_string()
            } else {
                let subs: Vec<String> = substituents
                    .iter()
                    .map(|(v, n)| format!("{v}:{}", eq_node_to_latex(n)))
                    .collect();
                format!("\\text{{[Benzene({})]}}", subs.join(", "))
            }
        }
        EqNode::ChemRing {
            sides,
            substituents,
            ..
        } => {
            if substituents.is_empty() {
                format!("\\text{{[Ring-{sides}]}}")
            } else {
                let subs: Vec<String> = substituents
                    .iter()
                    .map(|(v, n)| format!("{v}:{}", eq_node_to_latex(n)))
                    .collect();
                format!("\\text{{[Ring-{sides}({})]}}", subs.join(", "))
            }
        }
        EqNode::Decorated { kind, body } => {
            let inner = eq_node_to_latex(body);
            match kind {
                EqDecoration::Hat => format!("\\hat{{{inner}}}"),
                EqDecoration::Bar => format!("\\bar{{{inner}}}"),
                EqDecoration::Vec => format!("\\vec{{{inner}}}"),
                EqDecoration::Tilde => format!("\\tilde{{{inner}}}"),
                EqDecoration::Dot => format!("\\dot{{{inner}}}"),
                EqDecoration::Ddot => format!("\\ddot{{{inner}}}"),
                EqDecoration::Under | EqDecoration::Underline => format!("\\underline{{{inner}}}"),
                EqDecoration::Overline => format!("\\overline{{{inner}}}"),
                EqDecoration::Box => format!("\\boxed{{{inner}}}"),
                EqDecoration::Check => format!("\\check{{{inner}}}"),
                EqDecoration::Acute => format!("\\acute{{{inner}}}"),
                EqDecoration::Grave => format!("\\grave{{{inner}}}"),
                EqDecoration::Breve => format!("\\breve{{{inner}}}"),
                EqDecoration::Arch => format!("\\widehat{{{inner}}}"),
                EqDecoration::Dyad => format!("\\overleftrightarrow{{{inner}}}"),
                EqDecoration::Cancel => format!("\\not{{{inner}}}"),
                EqDecoration::Prime => format!("{inner}'"),
                EqDecoration::Dprime => format!("{inner}''"),
                EqDecoration::Tprime => format!("{inner}'''"),
            }
        }
        EqNode::Styled { style, body } => {
            let inner = eq_node_to_latex(body);
            match style {
                EqFontStyle::Default => inner,
                EqFontStyle::Bold => format!("\\mathbf{{{inner}}}"),
                EqFontStyle::Roman => format!("\\mathrm{{{inner}}}"),
                EqFontStyle::Italic => format!("\\mathit{{{inner}}}"),
                EqFontStyle::SansSerif => format!("\\mathsf{{{inner}}}"),
                EqFontStyle::Monospace => format!("\\mathtt{{{inner}}}"),
                EqFontStyle::Calligraphic => format!("\\mathcal{{{inner}}}"),
                EqFontStyle::Fraktur => format!("\\mathfrak{{{inner}}}"),
                EqFontStyle::Blackboard => format!("\\mathbb{{{inner}}}"),
            }
        }
        EqNode::Colored { color, body } => {
            format!(
                "\\textcolor[HTML]{{{:02X}{:02X}{:02X}}}{{{}}}",
                color.r,
                color.g,
                color.b,
                eq_node_to_latex(body)
            )
        }
        EqNode::Scaled { body, .. } => eq_node_to_latex(body),
        EqNode::Phantom { kind, body } => {
            let cmd = match kind {
                PhantomKind::Full => "\\phantom",
                PhantomKind::Horizontal => "\\hphantom",
                PhantomKind::Vertical => "\\vphantom",
            };
            format!("{cmd}{{{}}}", eq_node_to_latex(body))
        }
    }
}

fn needs_latex_space(prev: &str, next: &str) -> bool {
    if let (Some(last), Some(first)) = (prev.chars().last(), next.chars().next())
        && last.is_ascii_alphabetic()
        && first.is_ascii_alphanumeric()
    {
        // Avoid merging `\alpha` + `x` -> `\alphax`
        return true;
    }
    false
}

fn map_delim(d: &str) -> &str {
    match d.trim() {
        "" | "." => ".",
        "{" => "\\{",
        "}" => "\\}",
        "[" => "[",
        "]" => "]",
        "(" => "(",
        ")" => ")",
        "|" => "|",
        "||" | "‖" => "\\|",
        "⟨" | "<" => "\\langle",
        "⟩" | ">" => "\\rangle",
        "⌊" => "\\lfloor",
        "⌋" => "\\rfloor",
        "⌈" => "\\lceil",
        "⌉" => "\\rceil",
        other => other,
    }
}

fn map_eq_symbol_to_latex(sym: &str) -> String {
    match sym {
        "±" => "\\pm".to_string(),
        "∓" => "\\mp".to_string(),
        "×" => "\\times".to_string(),
        "÷" => "\\div".to_string(),
        "·" => "\\cdot".to_string(),
        "≤" => "\\le".to_string(),
        "≥" => "\\ge".to_string(),
        "≠" => "\\ne".to_string(),
        "≈" => "\\approx".to_string(),
        "≡" => "\\equiv".to_string(),
        "∞" => "\\infty".to_string(),
        "∑" => "\\sum".to_string(),
        "∏" => "\\prod".to_string(),
        "∫" => "\\int".to_string(),
        "∬" => "\\iint".to_string(),
        "∭" => "\\iiint".to_string(),
        "∮" => "\\oint".to_string(),
        "∂" => "\\partial".to_string(),
        "∇" => "\\nabla".to_string(),
        "→" => "\\to".to_string(),
        "←" => "\\leftarrow".to_string(),
        "↔" => "\\leftrightarrow".to_string(),
        "⇒" => "\\Rightarrow".to_string(),
        "⇐" => "\\Leftarrow".to_string(),
        "⇔" => "\\Leftrightarrow".to_string(),
        "∈" => "\\in".to_string(),
        "∉" => "\\notin".to_string(),
        "⊂" => "\\subset".to_string(),
        "⊃" => "\\supset".to_string(),
        "⊆" => "\\subseteq".to_string(),
        "⊇" => "\\supseteq".to_string(),
        "∪" => "\\cup".to_string(),
        "∩" => "\\cap".to_string(),
        "∅" => "\\emptyset".to_string(),
        "∀" => "\\forall".to_string(),
        "∃" => "\\exists".to_string(),
        "¬" => "\\neg".to_string(),
        "∧" => "\\land".to_string(),
        "∨" => "\\lor".to_string(),
        "⋯" => "\\cdots".to_string(),
        "…" => "\\ldots".to_string(),
        "⋮" => "\\vdots".to_string(),
        "⋱" => "\\ddots".to_string(),
        "α" => "\\alpha".to_string(),
        "β" => "\\beta".to_string(),
        "γ" => "\\gamma".to_string(),
        "δ" => "\\delta".to_string(),
        "ε" | "ϵ" => "\\epsilon".to_string(),
        "ζ" => "\\zeta".to_string(),
        "η" => "\\eta".to_string(),
        "θ" => "\\theta".to_string(),
        "ι" => "\\iota".to_string(),
        "κ" => "\\kappa".to_string(),
        "λ" => "\\lambda".to_string(),
        "μ" => "\\mu".to_string(),
        "ν" => "\\nu".to_string(),
        "ξ" => "\\xi".to_string(),
        "π" => "\\pi".to_string(),
        "ρ" => "\\rho".to_string(),
        "σ" => "\\sigma".to_string(),
        "τ" => "\\tau".to_string(),
        "υ" => "\\upsilon".to_string(),
        "φ" | "ϕ" => "\\phi".to_string(),
        "χ" => "\\chi".to_string(),
        "ψ" => "\\psi".to_string(),
        "ω" => "\\omega".to_string(),
        "Γ" => "\\Gamma".to_string(),
        "Δ" => "\\Delta".to_string(),
        "Θ" => "\\Theta".to_string(),
        "Λ" => "\\Lambda".to_string(),
        "Ξ" => "\\Xi".to_string(),
        "Π" => "\\Pi".to_string(),
        "Σ" => "\\Sigma".to_string(),
        "Φ" => "\\Phi".to_string(),
        "Ψ" => "\\Psi".to_string(),
        "Ω" => "\\Omega".to_string(),
        "sin" | "cos" | "tan" | "cot" | "sec" | "csc" | "arcsin" | "arccos" | "arctan" | "sinh"
        | "cosh" | "tanh" | "log" | "ln" | "exp" | "lim" | "max" | "min" | "sup" | "inf"
        | "det" | "gcd" | "deg" | "dim" | "hom" | "ker" | "arg" => {
            format!("\\{sym}")
        }
        "%" => "\\%".to_string(),
        "#" => "\\#".to_string(),
        "$" => "\\$".to_string(),
        "&" => "\\&".to_string(),
        other => other.to_string(),
    }
}

struct LatexEmitter<'a> {
    doc: &'a Document,
    opts: &'a LatexOptions,
}

impl<'a> LatexEmitter<'a> {
    fn emit_styled_text(&self, cs: &CharShape, raw_text: &str) -> String {
        let mut s = escape_latex(raw_text);
        if cs.underline != UnderlineKind::None {
            s = format!("\\uline{{{s}}}");
        }
        if cs.strikeout {
            s = format!("\\sout{{{s}}}");
        }
        if cs.italic {
            s = format!("\\textit{{{s}}}");
        }
        if cs.bold {
            s = format!("\\textbf{{{s}}}");
        }
        if cs.superscript {
            s = format!("\\textsuperscript{{{s}}}");
        } else if cs.subscript {
            s = format!("\\textsubscript{{{s}}}");
        }
        if cs.text_color != ColorRef::BLACK {
            s = format!(
                "\\textcolor[HTML]{{{:02X}{:02X}{:02X}}}{{{s}}}",
                cs.text_color.r, cs.text_color.g, cs.text_color.b
            );
        }
        if let Some(bg) = cs.shade_color {
            s = format!(
                "\\colorbox[HTML]{{{:02X}{:02X}{:02X}}}{{{s}}}",
                bg.r, bg.g, bg.b
            );
        }
        let pt = cs.base_size.to_pt();
        let base_pt = f64::from(self.opts.font_size_pt);
        if (pt - base_pt).abs() >= 1.5 && pt >= 5.0 {
            let lead = pt * 1.25;
            s = format!("{{\\fontsize{{{pt:.1}pt}}{{{lead:.1}pt}}\\selectfont {s}}}");
        }
        s
    }

    fn emit_inline_runs(&self, p: &Paragraph, allow_footnotes: bool) -> String {
        let mut out = String::new();
        for run in &p.runs {
            let cs = self.doc.doc_info.char_shape(run.char_shape_id);
            if !run.text.is_empty() {
                out.push_str(&self.emit_styled_text(&cs, &run.text));
            }
            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Tab => out.push_str("\\quad "),
                    InlineControl::LineBreak => out.push_str("\\\\\n"),
                    InlineControl::PageBreak => out.push_str("\n\\newpage\n"),
                    InlineControl::Field(f) => {
                        let display = if !f.text.is_empty() {
                            &f.text
                        } else if !f.instruction.is_empty() {
                            &f.instruction
                        } else {
                            &f.name
                        };
                        if f.kind == FieldKind::Hyperlink {
                            let url = f.command.split(';').next().unwrap_or(&f.command);
                            out.push_str(&format!(
                                "\\href{{{}}}{{{}}}",
                                escape_latex_url(url),
                                escape_latex(display)
                            ));
                        } else if !display.is_empty() {
                            out.push_str(&self.emit_styled_text(&cs, display));
                        }
                    }
                    InlineControl::Footnote(fn_obj) if allow_footnotes => {
                        let mut fn_tex = String::new();
                        for (i, fp) in fn_obj.paragraphs.iter().enumerate() {
                            if i > 0 {
                                fn_tex.push(' ');
                            }
                            fn_tex.push_str(&self.emit_inline_runs(fp, false));
                        }
                        out.push_str(&format!("\\footnote{{{fn_tex}}}"));
                    }
                    InlineControl::Picture(pic) => {
                        let ext = self
                            .doc
                            .doc_info
                            .bin_data
                            .iter()
                            .find(|b| b.id == pic.bin_item_id)
                            .map(normalized_bin_ext)
                            .unwrap_or_else(|| "png".to_string());
                        let w_mm = pic.width.to_mm().clamp(10.0, 160.0);
                        let dir = self.opts.image_dir.trim_end_matches('/');
                        let path = if dir.is_empty() {
                            format!("image_{}.{ext}", pic.bin_item_id)
                        } else {
                            format!("{dir}/image_{}.{ext}", pic.bin_item_id)
                        };
                        out.push_str(&format!("\\includegraphics[width={w_mm:.1}mm]{{{path}}}"));
                    }
                    InlineControl::Equation(eq) => {
                        let math = equation_script_to_latex(&eq.script);
                        out.push_str(&format!("${math}$"));
                    }
                    InlineControl::TextBox(tb) => {
                        for tp in &tb.paragraphs {
                            out.push_str(&self.emit_inline_runs(tp, false));
                        }
                    }
                    InlineControl::Shape(sh) => {
                        for sp in &sh.paragraphs {
                            out.push_str(&self.emit_inline_runs(sp, false));
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    fn emit_table(&self, tbl: &Table) -> String {
        let ncols = usize::from(tbl.col_count.max(1));
        let nrows = tbl.rows.len();
        let col_spec = "X".repeat(ncols);

        let mut out = String::new();
        out.push_str("\\begin{table}[htbp]\n\\centering\n");
        out.push_str(&format!(
            "\\begin{{tabularx}}{{\\textwidth}}{{{col_spec}}}\n\\toprule\n"
        ));

        // Track active multirow spans: remaining rows & col_span per column
        let mut active_vspan: Vec<u16> = vec![0; ncols];

        for r_idx in 0..nrows {
            let row = &tbl.rows[r_idx];
            let is_header = row.cells.iter().any(|c| c.is_header);
            let mut by_col: BTreeMap<usize, &TableCell> = BTreeMap::new();
            for cell in &row.cells {
                by_col.insert(cell.col as usize, cell);
            }

            let mut row_parts: Vec<String> = Vec::new();
            let mut c = 0usize;
            while c < ncols {
                if active_vspan[c] > 0 {
                    active_vspan[c] -= 1;
                    row_parts.push(String::new());
                    c += 1;
                    continue;
                }
                if let Some(&cell) = by_col.get(&c) {
                    let cs = usize::from(cell.col_span.max(1));
                    let rs = cell.row_span.max(1);
                    let bf = self.doc.doc_info.border_fill(cell.border_fill_id);
                    let mut content = cell
                        .paragraphs
                        .iter()
                        .map(|cp| self.emit_inline_runs(cp, false))
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" \\newline ");
                    if is_header && !content.is_empty() {
                        content = format!("\\textbf{{{content}}}");
                    }
                    if let Some(bg) = bf.background_color {
                        content = format!(
                            "\\cellcolor[HTML]{{{:02X}{:02X}{:02X}}}{content}",
                            bg.r, bg.g, bg.b
                        );
                    }
                    if rs > 1 {
                        content = format!("\\multirow{{{rs}}}{{*}}{{{content}}}");
                        for slot in active_vspan.iter_mut().take((c + cs).min(ncols)).skip(c) {
                            *slot = rs - 1;
                        }
                    }
                    if cs > 1 {
                        content = format!("\\multicolumn{{{cs}}}{{l}}{{{content}}}");
                    }
                    row_parts.push(content);
                    c += cs;
                } else {
                    row_parts.push(String::new());
                    c += 1;
                }
            }

            out.push_str(&row_parts.join(" & "));
            out.push_str(" \\\\\n");

            if is_header && r_idx + 1 < nrows {
                let next_is_header = tbl.rows[r_idx + 1].cells.iter().any(|c| c.is_header);
                if !next_is_header {
                    out.push_str("\\midrule\n");
                }
            }
        }

        out.push_str("\\bottomrule\n\\end{tabularx}\n\\end{table}\n\n");
        out
    }

    fn emit_section_body(&self, out: &mut String, sec: &Section) {
        let mut list_stack: Vec<HeadingKind> = Vec::new();
        let close_lists = |out: &mut String, stack: &mut Vec<HeadingKind>, target: usize| {
            while stack.len() > target {
                if let Some(kind) = stack.pop() {
                    out.push_str(if kind == HeadingKind::Number {
                        "\\end{enumerate}\n"
                    } else {
                        "\\end{itemize}\n"
                    });
                }
            }
        };

        for p in &sec.paragraphs {
            // Standalone table
            if p.runs.len() == 1
                && p.runs[0].text.is_empty()
                && let Some(InlineControl::Table(tbl)) = &p.runs[0].control
            {
                close_lists(out, &mut list_stack, 0);
                out.push_str(&self.emit_table(tbl));
                continue;
            }

            // Standalone equation -> display math \[ ... \]
            if p.runs.len() == 1
                && p.runs[0].text.is_empty()
                && let Some(InlineControl::Equation(eq)) = &p.runs[0].control
            {
                close_lists(out, &mut list_stack, 0);
                let math = equation_script_to_latex(&eq.script);
                out.push_str(&format!("\\[\n  {math}\n\\]\n\n"));
                continue;
            }

            let ps = self.doc.doc_info.para_shape(p.para_shape_id);
            if p.page_break || ps.page_break_before {
                close_lists(out, &mut list_stack, 0);
                out.push_str("\\newpage\n");
            }

            match ps.heading_kind {
                HeadingKind::Outline => {
                    close_lists(out, &mut list_stack, 0);
                    let cmd = match ps.heading_level {
                        0 => "\\section",
                        1 => "\\subsection",
                        2 => "\\subsubsection",
                        3 => "\\paragraph",
                        _ => "\\subparagraph",
                    };
                    let inner = self.emit_inline_runs(p, true);
                    out.push_str(&format!("{cmd}{{{inner}}}\n\n"));
                }
                HeadingKind::Bullet | HeadingKind::Number => {
                    let target_depth = (usize::from(ps.heading_level) + 1).min(4);
                    if list_stack.len() > target_depth {
                        close_lists(out, &mut list_stack, target_depth);
                    }
                    if list_stack.len() == target_depth
                        && list_stack.last().copied() != Some(ps.heading_kind)
                    {
                        close_lists(out, &mut list_stack, target_depth - 1);
                    }
                    while list_stack.len() < target_depth {
                        out.push_str(if ps.heading_kind == HeadingKind::Number {
                            "\\begin{enumerate}\n"
                        } else {
                            "\\begin{itemize}\n"
                        });
                        list_stack.push(ps.heading_kind);
                    }
                    let inner = self.emit_inline_runs(p, true);
                    out.push_str(&format!("  \\item {inner}\n"));
                }
                HeadingKind::None => {
                    close_lists(out, &mut list_stack, 0);
                    let inner = self.emit_inline_runs(p, true);
                    if !inner.trim().is_empty() {
                        match ps.alignment {
                            Alignment::Center => {
                                out.push_str(&format!(
                                    "\\begin{{center}}\n{inner}\n\\end{{center}}\n\n"
                                ));
                            }
                            Alignment::Right => {
                                out.push_str(&format!(
                                    "\\begin{{flushright}}\n{inner}\n\\end{{flushright}}\n\n"
                                ));
                            }
                            _ => {
                                out.push_str(&inner);
                                out.push_str("\n\n");
                            }
                        }
                    }
                    for tbl in p.tables() {
                        out.push_str(&self.emit_table(tbl));
                    }
                }
            }
        }

        close_lists(out, &mut list_stack, 0);
    }
}

/// Export an `hwp2x` [`Document`] into a clean, compilable XeLaTeX / LuaLaTeX source string.
pub fn export_latex(doc: &Document, opts: &LatexOptions) -> String {
    let emitter = LatexEmitter { doc, opts };
    let doc_class = if opts.document_class.trim().is_empty() {
        "article"
    } else {
        opts.document_class.trim()
    };
    let font_pt = opts.font_size_pt.clamp(8, 14);

    let first_sec = doc.sections.first();
    let pd = first_sec.map(|s| s.page_def).unwrap_or_default();
    let landscape_opt = if pd.landscape { ",landscape" } else { "" };

    let mut out = String::new();
    out.push_str("% Generated by hwp2x clean-room XeLaTeX exporter\n");
    out.push_str(&format!("\\documentclass[{font_pt}pt]{{{doc_class}}}\n"));

    if opts.use_kotex {
        out.push_str("\\usepackage{kotex}\n");
    }
    if opts.main_font.is_some() || opts.hangul_font.is_some() {
        out.push_str("\\usepackage{fontspec}\n");
        if let Some(mf) = &opts.main_font {
            out.push_str(&format!("\\setmainfont{{{}}}\n", escape_latex(mf)));
        }
        if let Some(hf) = &opts.hangul_font {
            out.push_str(&format!("\\setmainhangulfont{{{}}}\n", escape_latex(hf)));
        }
    }

    out.push_str(&format!(
        "\\usepackage[paperwidth={:.2}mm,paperheight={:.2}mm,left={:.2}mm,right={:.2}mm,\
         top={:.2}mm,bottom={:.2}mm,headsep={:.2}mm,footskip={:.2}mm{landscape_opt}]{{geometry}}\n",
        pd.width.to_mm(),
        pd.height.to_mm(),
        pd.margins.left.to_mm(),
        pd.margins.right.to_mm(),
        pd.margins.top.to_mm(),
        pd.margins.bottom.to_mm(),
        pd.header_margin.to_mm().max(4.0),
        pd.footer_margin.to_mm().max(4.0),
    ));

    out.push_str("\\usepackage{amsmath,amssymb}\n");
    out.push_str("\\usepackage{graphicx}\n");
    out.push_str("\\usepackage{booktabs,multirow,tabularx,colortbl}\n");
    out.push_str("\\usepackage[table]{xcolor}\n");
    out.push_str("\\usepackage[normalem]{ulem}\n");
    out.push_str("\\usepackage{fancyhdr}\n");
    out.push_str("\\usepackage[colorlinks=true,linkcolor=blue,urlcolor=blue]{hyperref}\n");

    // Headers / footers via fancyhdr
    let has_hf = first_sec
        .map(|s| !s.headers.is_empty() || !s.footers.is_empty())
        .unwrap_or(false);
    if has_hf && let Some(sec) = first_sec {
        out.push_str("\n\\pagestyle{fancy}\n\\fancyhf{}\n");
        if let Some(h) = sec.headers.first() {
            let htxt = h
                .paragraphs
                .iter()
                .map(|p| emitter.emit_inline_runs(p, false))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if !htxt.is_empty() {
                out.push_str(&format!("\\fancyhead[C]{{{htxt}}}\n"));
            }
        }
        if let Some(f) = sec.footers.first() {
            let ftxt = f
                .paragraphs
                .iter()
                .map(|p| emitter.emit_inline_runs(p, false))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if !ftxt.is_empty() {
                out.push_str(&format!("\\fancyfoot[C]{{{ftxt}}}\n"));
            }
        }
    }

    if !doc.summary.title.is_empty() {
        out.push_str(&format!(
            "\n\\title{{{}}}\n",
            escape_latex(&doc.summary.title)
        ));
    }
    if !doc.summary.author.is_empty() {
        out.push_str(&format!(
            "\\author{{{}}}\n",
            escape_latex(&doc.summary.author)
        ));
    }

    out.push_str("\n\\begin{document}\n\n");
    if opts.include_title_block && !doc.summary.title.is_empty() {
        out.push_str("\\maketitle\n\n");
    }

    for (idx, sec) in doc.sections.iter().enumerate() {
        if idx > 0 {
            out.push_str("\\newpage\n\n");
        }
        emitter.emit_section_body(&mut out, sec);
    }

    out.push_str("\\end{document}\n");
    out
}
