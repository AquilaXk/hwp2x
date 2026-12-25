//! Complete bidirectional Hancom EqEdit v6.0 <-> `amsmath` LaTeX math converter.
//!
//! Provides:
//! - [`eqedit_to_latex`] / [`ast_to_latex`]: converts the full Hancom Equation Script v6.0 AST
//!   to idiomatic `amsmath` LaTeX.
//! - [`latex_to_eqedit`] / [`latex_to_ast`]: dedicated recursive-descent LaTeX math parser
//!   emitting clean Hancom EqEdit v6.0 script (with `MAX_PARSE_DEPTH = 64` recursion guard).

use crate::renderer::equation::bridge::{
    ast_to_eqedit, color_to_latex_spec, extract_roman_function,
};
use crate::renderer::equation::symbols::{
    is_integral_glyph, is_stacked_limit_glyph, lookup_math_symbol, lookup_negated_symbol,
    lookup_roman_function, parse_eq_color,
};
use crate::renderer::equation::{
    BenzeneStyle, ChemRingStyle, EqDecoration, EqFontStyle, EqNode, ExtArrowDir, MAX_PARSE_DEPTH,
    MatrixColAlign, MatrixKind, PhantomKind, PileAlign, parse_equation,
};
use crate::units::ColorRef;

// ============================================================================
// EqEdit -> LaTeX
// ============================================================================

/// Convert a Hancom Equation Script v6.0 string into idiomatic `amsmath` LaTeX math.
pub fn eqedit_to_latex(script: &str) -> String {
    let ast = parse_equation(script);
    ast_to_latex(&ast)
}

/// Convert a parsed [`EqNode`] AST into idiomatic `amsmath` LaTeX math.
pub fn ast_to_latex(node: &EqNode) -> String {
    match node {
        EqNode::Symbol(s) => symbol_to_latex(s),
        EqNode::Text(t) => format!("\\text{{{}}}", escape_latex_text(t)),
        EqNode::Space { em } => {
            let v = *em;
            if v < 0.0 {
                "\\!".to_string()
            } else if (v - 2.0).abs() < 0.25 {
                "\\qquad".to_string()
            } else if (v - 1.0).abs() < 0.2 {
                "\\quad".to_string()
            } else if (v - 0.5).abs() < 0.1 {
                "\\enspace".to_string()
            } else if (v - 0.278).abs() < 0.03 {
                "\\;".to_string()
            } else if (v - 0.222).abs() < 0.02 {
                "\\:".to_string()
            } else if (v - 0.167).abs() < 0.04 {
                "\\,".to_string()
            } else {
                "\\ ".to_string()
            }
        }
        EqNode::Row(items) => join_latex_row(items),
        EqNode::Frac(num, den) => {
            format!("\\frac{{{}}}{{{}}}", ast_to_latex(num), ast_to_latex(den))
        }
        EqNode::Atop(num, den) => {
            format!(
                "\\genfrac{{}}{{}}{{0pt}}{{}}{{{}}}{{{}}}",
                ast_to_latex(num),
                ast_to_latex(den)
            )
        }
        EqNode::Binom(top, bot) => {
            format!("\\binom{{{}}}{{{}}}", ast_to_latex(top), ast_to_latex(bot))
        }
        EqNode::Sqrt(body) => format!("\\sqrt{{{}}}", ast_to_latex(body)),
        EqNode::Root(deg, body) => {
            format!("\\sqrt[{}]{{{}}}", ast_to_latex(deg), ast_to_latex(body))
        }
        EqNode::SubSup { base, sub, sup } => {
            let mut out = wrap_latex_script_base(base);
            if let Some(s) = sub {
                out.push_str(&format!("_{{{}}}", ast_to_latex(s)));
            }
            if let Some(p) = sup {
                out.push_str(&format!("^{{{}}}", ast_to_latex(p)));
            }
            out
        }
        EqNode::PreScript { base, lsub, lsup } => {
            let mut out = "{}".to_string();
            if let Some(s) = lsub {
                out.push_str(&format!("_{{{}}}", ast_to_latex(s)));
            }
            if let Some(p) = lsup {
                out.push_str(&format!("^{{{}}}", ast_to_latex(p)));
            }
            out.push_str(&wrap_latex_script_base(base));
            out
        }
        EqNode::Limits { op, from, to } => {
            let mut out = ast_to_latex(op);
            if !is_natural_latex_limit_op(op) {
                out.push_str("\\limits");
            }
            if let Some(f) = from {
                out.push_str(&format!("_{{{}}}", ast_to_latex(f)));
            }
            if let Some(t) = to {
                out.push_str(&format!("^{{{}}}", ast_to_latex(t)));
            }
            out
        }
        EqNode::Rel { op, over, under } => {
            let base = ast_to_latex(op);
            match (over, under) {
                (Some(ov), Some(un)) => format!(
                    "\\overset{{{}}}{{\\underset{{{}}}{{{}}}}}",
                    ast_to_latex(ov),
                    ast_to_latex(un),
                    base
                ),
                (Some(ov), None) => format!("\\overset{{{}}}{{{}}}", ast_to_latex(ov), base),
                (None, Some(un)) => format!("\\underset{{{}}}{{{}}}", ast_to_latex(un), base),
                (None, None) => base,
            }
        }
        EqNode::BraceAnnotation {
            over,
            body,
            annotation,
        } => {
            let cmd = if *over { "\\overbrace" } else { "\\underbrace" };
            match annotation {
                Some(ann) if *over => {
                    format!("{cmd}{{{}}}^{{{}}}", ast_to_latex(body), ast_to_latex(ann))
                }
                Some(ann) => {
                    format!("{cmd}{{{}}}_{{{}}}", ast_to_latex(body), ast_to_latex(ann))
                }
                None => format!("{cmd}{{{}}}", ast_to_latex(body)),
            }
        }
        EqNode::ExtArrow { dir, over, under } => {
            let cmd = match dir {
                ExtArrowDir::Right => "\\xrightarrow",
                ExtArrowDir::Left => "\\xleftarrow",
                ExtArrowDir::LeftRight => "\\xleftrightarrow",
                ExtArrowDir::DoubleRight => "\\xRightarrow",
                ExtArrowDir::DoubleLeft => "\\xLeftarrow",
                ExtArrowDir::DoubleLeftRight => "\\xLeftrightarrow",
            };
            let mut out = cmd.to_string();
            if let Some(un) = under {
                out.push_str(&format!("[{}]", ast_to_latex(un)));
            }
            let top = over.as_deref().map(ast_to_latex).unwrap_or_default();
            out.push_str(&format!("{{{top}}}"));
            out
        }
        EqNode::Delimited { left, right, body } => format!(
            "\\left{} {} \\right{}",
            latex_delim(left),
            ast_to_latex(body),
            latex_delim(right)
        ),
        EqNode::Matrix {
            kind,
            rows,
            col_aligns,
            row_tags,
        } => {
            let (env, align_spec) = match kind {
                MatrixKind::Plain if !col_aligns.is_empty() => {
                    let spec: String = col_aligns
                        .iter()
                        .map(|a| match a {
                            MatrixColAlign::Left => 'l',
                            MatrixColAlign::Center => 'c',
                            MatrixColAlign::Right => 'r',
                        })
                        .collect();
                    ("array", Some(spec))
                }
                MatrixKind::Plain => ("matrix", None),
                MatrixKind::Paren => ("pmatrix", None),
                MatrixKind::Bracket => ("bmatrix", None),
                MatrixKind::Brace => ("Bmatrix", None),
                MatrixKind::Det => ("vmatrix", None),
                MatrixKind::Cases => ("cases", None),
                MatrixKind::EqAlign => ("aligned", None),
                MatrixKind::EqAlignNumbered => ("align", None),
            };
            let mut rendered_rows = Vec::with_capacity(rows.len());
            for (r_idx, row) in rows.iter().enumerate() {
                let mut line = row.iter().map(ast_to_latex).collect::<Vec<_>>().join(" & ");
                if let Some(Some(tag)) = row_tags.get(r_idx) {
                    if tag.is_empty() {
                        line.push_str(" \\notag");
                    } else {
                        let inner = tag
                            .strip_prefix('(')
                            .and_then(|s| s.strip_suffix(')'))
                            .unwrap_or(tag);
                        line.push_str(&format!(" \\tag{{{inner}}}"));
                    }
                }
                rendered_rows.push(line);
            }
            if let Some(spec) = align_spec {
                format!(
                    "\\begin{{{env}}}{{{spec}}} {} \\end{{{env}}}",
                    rendered_rows.join(" \\\\ ")
                )
            } else {
                format!(
                    "\\begin{{{env}}} {} \\end{{{env}}}",
                    rendered_rows.join(" \\\\ ")
                )
            }
        }
        EqNode::Pile(items) => {
            let body = items
                .iter()
                .map(ast_to_latex)
                .collect::<Vec<_>>()
                .join(" \\\\ ");
            format!("\\begin{{gathered}} {body} \\end{{gathered}}")
        }
        EqNode::AlignedPile { align, items } => {
            let col = match align {
                PileAlign::Center => 'c',
                PileAlign::Left => 'l',
                PileAlign::Right => 'r',
            };
            let body = items
                .iter()
                .map(ast_to_latex)
                .collect::<Vec<_>>()
                .join(" \\\\ ");
            format!("\\begin{{array}}{{{col}}} {body} \\end{{array}}")
        }
        EqNode::LongDiv(divisor, dividend) => format!(
            "\\longdiv{{{}}}{{{}}}",
            ast_to_latex(divisor),
            ast_to_latex(dividend)
        ),
        EqNode::Ladder { rows, .. } => {
            let rendered_rows: Vec<String> = rows
                .iter()
                .map(|r| r.iter().map(ast_to_latex).collect::<Vec<_>>().join(" & "))
                .collect();
            format!(
                "\\begin{{matrix}} {} \\end{{matrix}}",
                rendered_rows.join(" \\\\ ")
            )
        }
        EqNode::Benzene {
            style,
            substituents,
        } => {
            let mut parts = Vec::new();
            if *style == BenzeneStyle::Circle {
                parts.push("circle".to_string());
            }
            for (idx, sub) in substituents {
                parts.push(format!("{idx}={}", ast_to_latex(sub)));
            }
            format!("\\text{{benzene({})}}", parts.join(", "))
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
            let mut parts = vec![format!("{sides}"), style_str.to_string()];
            for (idx, sub) in substituents {
                parts.push(format!("{idx}={}", ast_to_latex(sub)));
            }
            format!("\\text{{ring({})}}", parts.join(", "))
        }
        EqNode::Decorated { kind, body } => match kind {
            EqDecoration::Prime => format!("{}'", wrap_latex_script_base(body)),
            EqDecoration::Dprime => format!("{}''", wrap_latex_script_base(body)),
            EqDecoration::Tprime => format!("{}'''", wrap_latex_script_base(body)),
            EqDecoration::Arch => format!("\\overset{{\\frown}}{{{}}}", ast_to_latex(body)),
            _ => {
                let inner = ast_to_latex(body);
                let is_wide = is_multi_token_body(body);
                let cmd = match kind {
                    EqDecoration::Hat => {
                        if is_wide {
                            "\\widehat"
                        } else {
                            "\\hat"
                        }
                    }
                    EqDecoration::Bar => "\\bar",
                    EqDecoration::Vec => "\\vec",
                    EqDecoration::Tilde => {
                        if is_wide {
                            "\\widetilde"
                        } else {
                            "\\tilde"
                        }
                    }
                    EqDecoration::Dot => "\\dot",
                    EqDecoration::Ddot => "\\ddot",
                    EqDecoration::Under | EqDecoration::Underline => "\\underline",
                    EqDecoration::Overline => "\\overline",
                    EqDecoration::Box => "\\boxed",
                    EqDecoration::Check => "\\check",
                    EqDecoration::Acute => "\\acute",
                    EqDecoration::Grave => "\\grave",
                    EqDecoration::Breve => "\\breve",
                    EqDecoration::Dyad => "\\overleftrightarrow",
                    EqDecoration::Cancel => "\\cancel",
                    EqDecoration::Arch
                    | EqDecoration::Prime
                    | EqDecoration::Dprime
                    | EqDecoration::Tprime => unreachable!(),
                };
                format!("{cmd}{{{inner}}}")
            }
        },
        EqNode::Styled { style, body } => {
            if let Some(func) = extract_roman_function(node) {
                return roman_function_to_latex(func).to_string();
            }
            let cmd = match style {
                EqFontStyle::Default => return ast_to_latex(body),
                EqFontStyle::Bold => "\\mathbf",
                EqFontStyle::Roman => "\\mathrm",
                EqFontStyle::Italic => "\\mathit",
                EqFontStyle::SansSerif => "\\mathsf",
                EqFontStyle::Monospace => "\\mathtt",
                EqFontStyle::Calligraphic => "\\mathcal",
                EqFontStyle::Fraktur => "\\mathfrak",
                EqFontStyle::Blackboard => "\\mathbb",
            };
            format!("{cmd}{{{}}}", ast_to_latex(body))
        }
        EqNode::Colored { color, body } => {
            let inner = ast_to_latex(body);
            match color_to_latex_spec(*color) {
                (Some(name), _) => format!("\\textcolor{{{name}}}{{{inner}}}"),
                (None, hex) => format!("\\textcolor[HTML]{{{hex}}}{{{inner}}}"),
            }
        }
        EqNode::Scaled { scale, body } => {
            format!("\\scalebox{{{:.2}}}{{{}}}", scale, ast_to_latex(body))
        }
        EqNode::Phantom { kind, body } => {
            let cmd = match kind {
                PhantomKind::Full => "\\phantom",
                PhantomKind::Horizontal => "\\hphantom",
                PhantomKind::Vertical => "\\vphantom",
            };
            format!("{cmd}{{{}}}", ast_to_latex(body))
        }
    }
}

fn is_natural_latex_limit_op(node: &EqNode) -> bool {
    match node {
        EqNode::Symbol(s) => is_stacked_limit_glyph(s) || is_integral_glyph(s),
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. } => is_natural_latex_limit_op(body),
        _ => false,
    }
}

fn is_multi_token_body(node: &EqNode) -> bool {
    match node {
        EqNode::Row(items) => items.len() > 1,
        EqNode::Symbol(s) => s.chars().count() > 1,
        _ => false,
    }
}

fn wrap_latex_script_base(node: &EqNode) -> String {
    let rendered = ast_to_latex(node);
    match node {
        EqNode::Symbol(_) => rendered,
        EqNode::Styled { .. } if extract_roman_function(node).is_some() => rendered,
        EqNode::Row(items) if items.is_empty() => "{}".to_string(),
        _ => format!("{{{rendered}}}"),
    }
}

fn join_latex_row(items: &[EqNode]) -> String {
    let mut out = String::new();
    for item in items {
        let part = ast_to_latex(item);
        if part.is_empty() {
            continue;
        }
        if !out.is_empty() {
            let needs_space = needs_latex_separator(&out, &part);
            if needs_space {
                out.push(' ');
            }
        }
        out.push_str(&part);
    }
    out
}

fn needs_latex_separator(prev: &str, next: &str) -> bool {
    let prev_last = prev.chars().last().unwrap_or(' ');
    let next_first = next.chars().next().unwrap_or(' ');
    if prev_last.is_whitespace() || next_first.is_whitespace() {
        return false;
    }
    // Always put a space after a trailing LaTeX control word if followed by a letter.
    if ends_with_latex_control_word(prev) && next_first.is_ascii_alphabetic() {
        return true;
    }
    // Add readable spacing around binary/relational operators and after commas.
    let prev_is_space_after = matches!(prev_last, '+' | '-' | '=' | '<' | '>' | ',');
    let next_is_space_before = matches!(next_first, '+' | '-' | '=' | '<' | '>');
    if prev_is_space_after || next_is_space_before {
        return true;
    }
    // Space between two commands or between an identifier and a command.
    if next_first == '\\' && !matches!(prev_last, '{' | '(' | '[' | '_' | '^') {
        return true;
    }
    if prev_last.is_ascii_alphanumeric() && next_first.is_ascii_alphanumeric() {
        return true;
    }
    false
}

fn ends_with_latex_control_word(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes[bytes.len() - 1].is_ascii_alphabetic() {
        return false;
    }
    let mut i = bytes.len();
    while i > 0 && bytes[i - 1].is_ascii_alphabetic() {
        i -= 1;
    }
    i > 0 && bytes[i - 1] == b'\\'
}

fn escape_latex_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\textbackslash{}"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '%' => out.push_str("\\%"),
            '$' => out.push_str("\\$"),
            '#' => out.push_str("\\#"),
            '&' => out.push_str("\\&"),
            '_' => out.push_str("\\_"),
            '^' => out.push_str("\\^{}"),
            '~' => out.push_str("\\~{}"),
            other => out.push(other),
        }
    }
    out
}

fn latex_delim(d: &str) -> &'static str {
    match d {
        "(" => "(",
        ")" => ")",
        "[" => "[",
        "]" => "]",
        "{" | "\\{" | "lbrace" => "\\{",
        "}" | "\\}" | "rbrace" => "\\}",
        "|" | "vert" => "|",
        "||" | "‖" | "dvert" | "\\|" => "\\|",
        "langle" | "⟨" => "\\langle",
        "rangle" | "⟩" => "\\rangle",
        "lfloor" | "⌊" => "\\lfloor",
        "rfloor" | "⌋" => "\\rfloor",
        "lceil" | "⌈" => "\\lceil",
        "rceil" | "⌉" => "\\rceil",
        "/" => "/",
        "\\" | "backslash" => "\\backslash",
        "." | "" => ".",
        _ => ".",
    }
}

fn roman_function_to_latex(func: &str) -> &'static str {
    match func {
        "sin" => "\\sin",
        "cos" => "\\cos",
        "tan" => "\\tan",
        "cot" => "\\cot",
        "sec" => "\\sec",
        "csc" => "\\csc",
        "arcsin" => "\\arcsin",
        "arccos" => "\\arccos",
        "arctan" => "\\arctan",
        "sinh" => "\\sinh",
        "cosh" => "\\cosh",
        "tanh" => "\\tanh",
        "coth" => "\\coth",
        "log" => "\\log",
        "ln" => "\\ln",
        "lg" => "\\lg",
        "exp" => "\\exp",
        "det" => "\\det",
        "dim" => "\\dim",
        "gcd" => "\\gcd",
        "lcm" => "\\operatorname{lcm}",
        "hom" => "\\hom",
        "ker" => "\\ker",
        "arg" => "\\arg",
        "max" => "\\max",
        "min" => "\\min",
        "sup" => "\\sup",
        "mod" => "\\bmod",
        "lim" => "\\lim",
        "Lim" => "\\operatorname{Lim}",
        "lim sup" => "\\limsup",
        "lim inf" => "\\liminf",
        "Pr" => "\\Pr",
        _ => "\\operatorname{fn}",
    }
}

fn symbol_to_latex(sym: &str) -> String {
    if let Some(cmd) = unicode_to_latex_command(sym) {
        return cmd.to_string();
    }
    match sym {
        "lim" => "\\lim".to_string(),
        "Lim" => "\\operatorname{Lim}".to_string(),
        "lim sup" => "\\limsup".to_string(),
        "lim inf" => "\\liminf".to_string(),
        "{" => "\\{".to_string(),
        "}" => "\\}".to_string(),
        "%" => "\\%".to_string(),
        "#" => "\\#".to_string(),
        "$" => "\\$".to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn unicode_to_latex_command(sym: &str) -> Option<&'static str> {
    match sym {
        // Greek uppercase
        "Α" => Some("\\Alpha"),
        "Β" => Some("\\Beta"),
        "Γ" => Some("\\Gamma"),
        "Δ" => Some("\\Delta"),
        "Ε" => Some("\\Epsilon"),
        "Ζ" => Some("\\Zeta"),
        "Η" => Some("\\Eta"),
        "Θ" => Some("\\Theta"),
        "Ι" => Some("\\Iota"),
        "Κ" => Some("\\Kappa"),
        "Λ" => Some("\\Lambda"),
        "Μ" => Some("\\Mu"),
        "Ν" => Some("\\Nu"),
        "Ξ" => Some("\\Xi"),
        "Ο" => Some("\\Omicron"),
        "Π" => Some("\\Pi"),
        "Ρ" => Some("\\Rho"),
        "Σ" => Some("\\Sigma"),
        "Τ" => Some("\\Tau"),
        "Υ" => Some("\\Upsilon"),
        "Φ" => Some("\\Phi"),
        "Χ" => Some("\\Chi"),
        "Ψ" => Some("\\Psi"),
        "Ω" => Some("\\Omega"),

        // Greek lowercase + variants
        "α" => Some("\\alpha"),
        "β" => Some("\\beta"),
        "γ" => Some("\\gamma"),
        "δ" => Some("\\delta"),
        "ε" | "ϵ" => Some("\\epsilon"),
        "ζ" => Some("\\zeta"),
        "η" => Some("\\eta"),
        "θ" => Some("\\theta"),
        "ϑ" => Some("\\vartheta"),
        "ι" => Some("\\iota"),
        "κ" | "ϰ" => Some("\\kappa"),
        "λ" => Some("\\lambda"),
        "μ" => Some("\\mu"),
        "ν" => Some("\\nu"),
        "ξ" => Some("\\xi"),
        "ο" => Some("\\omicron"),
        "π" => Some("\\pi"),
        "ϖ" => Some("\\varpi"),
        "ρ" => Some("\\rho"),
        "ϱ" => Some("\\varrho"),
        "σ" => Some("\\sigma"),
        "ς" => Some("\\varsigma"),
        "τ" => Some("\\tau"),
        "υ" => Some("\\upsilon"),
        "φ" | "ϕ" => Some("\\phi"),
        "χ" => Some("\\chi"),
        "ψ" => Some("\\psi"),
        "ω" => Some("\\omega"),

        // Big operators & integrals
        "∑" => Some("\\sum"),
        "∏" => Some("\\prod"),
        "∐" => Some("\\coprod"),
        "∫" => Some("\\int"),
        "∬" => Some("\\iint"),
        "∭" => Some("\\iiint"),
        "∮" => Some("\\oint"),
        "∯" => Some("\\oiint"),
        "∰" => Some("\\oiiint"),
        "⋃" => Some("\\bigcup"),
        "⋂" => Some("\\bigcap"),
        "⨆" => Some("\\bigsqcup"),
        "⨁" => Some("\\bigoplus"),
        "⨂" => Some("\\bigotimes"),
        "⋁" => Some("\\bigvee"),
        "⋀" => Some("\\bigwedge"),

        // Binary & arithmetic operators
        "−" => Some("-"),
        "±" => Some("\\pm"),
        "∓" => Some("\\mp"),
        "×" => Some("\\times"),
        "·" => Some("\\cdot"),
        "÷" => Some("\\div"),
        "∗" => Some("\\ast"),
        "⋆" => Some("\\star"),
        "∘" => Some("\\circ"),
        "•" => Some("\\bullet"),
        "⊕" => Some("\\oplus"),
        "⊖" => Some("\\ominus"),
        "⊗" => Some("\\otimes"),
        "⊘" => Some("\\oslash"),
        "⊙" => Some("\\odot"),
        "†" => Some("\\dagger"),
        "‡" => Some("\\ddagger"),
        "⨿" => Some("\\amalg"),
        "≀" => Some("\\wr"),
        "∖" => Some("\\setminus"),
        "◇" => Some("\\diamond"),
        "△" => Some("\\triangle"),
        "▽" => Some("\\triangledown"),

        // Relations
        "≠" => Some("\\neq"),
        "≤" => Some("\\leq"),
        "≥" => Some("\\geq"),
        "≈" => Some("\\approx"),
        "≡" => Some("\\equiv"),
        "∼" => Some("\\sim"),
        "≃" => Some("\\simeq"),
        "≅" => Some("\\cong"),
        "∝" => Some("\\propto"),
        "≪" => Some("\\ll"),
        "≫" => Some("\\gg"),
        "≺" => Some("\\prec"),
        "≻" => Some("\\succ"),
        "≼" => Some("\\preceq"),
        "≽" => Some("\\succeq"),
        "⊥" => Some("\\perp"),
        "⊤" => Some("\\top"),
        "∥" => Some("\\parallel"),
        "∣" => Some("\\mid"),
        "∤" => Some("\\nmid"),
        "⊨" => Some("\\models"),
        "⊢" => Some("\\vdash"),
        "⊣" => Some("\\dashv"),
        "≍" => Some("\\asymp"),
        "≐" => Some("\\doteq"),
        "⋈" => Some("\\bowtie"),
        "⌣" => Some("\\smile"),
        "⌢" => Some("\\frown"),

        // Negated relations
        "≮" => Some("\\nless"),
        "≯" => Some("\\ngtr"),
        "≰" => Some("\\nleq"),
        "≱" => Some("\\ngeq"),
        "∌" => Some("\\not\\ni"),
        "⊄" => Some("\\not\\subset"),
        "⊅" => Some("\\not\\supset"),
        "≢" => Some("\\not\\equiv"),
        "≉" => Some("\\not\\approx"),
        "≁" => Some("\\nsim"),
        "≄" => Some("\\not\\simeq"),
        "≇" => Some("\\ncong"),
        "∦" => Some("\\nparallel"),

        // Set theory & logic
        "∀" => Some("\\forall"),
        "∃" => Some("\\exists"),
        "∄" => Some("\\nexists"),
        "∈" => Some("\\in"),
        "∉" => Some("\\notin"),
        "∋" => Some("\\ni"),
        "⊂" => Some("\\subset"),
        "⊃" => Some("\\supset"),
        "⊆" => Some("\\subseteq"),
        "⊇" => Some("\\supseteq"),
        "⊈" => Some("\\nsubseteq"),
        "⊉" => Some("\\nsupseteq"),
        "⊏" => Some("\\sqsubset"),
        "⊐" => Some("\\sqsupset"),
        "⊑" => Some("\\sqsubseteq"),
        "⊒" => Some("\\sqsupseteq"),
        "∪" => Some("\\cup"),
        "∩" => Some("\\cap"),
        "⊔" => Some("\\sqcup"),
        "⊓" => Some("\\sqcap"),
        "∅" => Some("\\emptyset"),
        "¬" => Some("\\neg"),
        "∧" => Some("\\land"),
        "∨" => Some("\\lor"),
        "∴" => Some("\\therefore"),
        "∵" => Some("\\because"),

        // Arrows
        "→" => Some("\\to"),
        "←" => Some("\\leftarrow"),
        "↔" => Some("\\leftrightarrow"),
        "⇒" => Some("\\Rightarrow"),
        "⇐" => Some("\\Leftarrow"),
        "⇔" => Some("\\Leftrightarrow"),
        "↑" => Some("\\uparrow"),
        "↓" => Some("\\downarrow"),
        "↕" => Some("\\updownarrow"),
        "⇑" => Some("\\Uparrow"),
        "⇓" => Some("\\Downarrow"),
        "⇕" => Some("\\Updownarrow"),
        "↦" => Some("\\mapsto"),
        "↗" => Some("\\nearrow"),
        "↘" => Some("\\searrow"),
        "↙" => Some("\\swarrow"),
        "↖" => Some("\\nwarrow"),
        "↩" => Some("\\hookleftarrow"),
        "↪" => Some("\\hookrightarrow"),
        "⇀" => Some("\\rightharpoonup"),
        "⇁" => Some("\\rightharpoondown"),
        "↼" => Some("\\leftharpoonup"),
        "↽" => Some("\\leftharpoondown"),
        "⟶" => Some("\\longrightarrow"),
        "⟵" => Some("\\longleftarrow"),
        "⟷" => Some("\\longleftrightarrow"),
        "⟹" => Some("\\Longrightarrow"),
        "⟸" => Some("\\Longleftarrow"),
        "⟺" => Some("\\Longleftrightarrow"),

        // Calculus, geometry & misc
        "∞" => Some("\\infty"),
        "∂" => Some("\\partial"),
        "∇" => Some("\\nabla"),
        "ℵ" => Some("\\aleph"),
        "ℏ" => Some("\\hbar"),
        "ℓ" => Some("\\ell"),
        "℘" => Some("\\wp"),
        "ℜ" => Some("\\Re"),
        "ℑ" => Some("\\Im"),
        "∠" => Some("\\angle"),
        "∡" => Some("\\measuredangle"),
        "∢" => Some("\\sphericalangle"),
        "◁" => Some("\\triangleleft"),
        "▷" => Some("\\triangleright"),
        "□" => Some("\\square"),
        "◊" => Some("\\lozenge"),
        "°" => Some("\\degree"),
        "′" => Some("\\prime"),
        "″" => Some("\\prime\\prime"),
        "‴" => Some("\\prime\\prime\\prime"),
        "⋯" => Some("\\cdots"),
        "…" => Some("\\ldots"),
        "⋮" => Some("\\vdots"),
        "⋱" => Some("\\ddots"),
        "⟨" => Some("\\langle"),
        "⟩" => Some("\\rangle"),
        "⌊" => Some("\\lfloor"),
        "⌋" => Some("\\rfloor"),
        "⌈" => Some("\\lceil"),
        "⌉" => Some("\\rceil"),
        "‖" => Some("\\|"),
        "♭" => Some("\\flat"),
        "♮" => Some("\\natural"),
        "♯" => Some("\\sharp"),
        "♣" => Some("\\clubsuit"),
        "♢" => Some("\\diamondsuit"),
        "♡" => Some("\\heartsuit"),
        "♠" => Some("\\spadesuit"),
        "✓" => Some("\\checkmark"),
        "Å" => Some("\\text{\\AA}"),
        "℃" => Some("\\text{℃}"),
        "℉" => Some("\\text{℉}"),
        _ => None,
    }
}

// ============================================================================
// LaTeX -> EqEdit (Dedicated Recursive-Descent LaTeX Math Parser)
// ============================================================================

/// Convert a LaTeX math expression into clean Hancom Equation Script v6.0.
pub fn latex_to_eqedit(latex: &str) -> String {
    let ast = latex_to_ast(latex);
    ast_to_eqedit(&ast)
}

/// Parse a LaTeX math expression into an [`EqNode`] AST using a dedicated recursive-descent parser.
pub fn latex_to_ast(latex: &str) -> EqNode {
    let stripped = strip_math_delimiters(latex.trim());
    let tokens = tokenize_latex(stripped);
    let mut parser = LatexParser {
        tokens: &tokens,
        pos: 0,
    };
    parser.parse_group(LatexStop::Eof, 0)
}

fn strip_math_delimiters(s: &str) -> &str {
    if let Some(inner) = s.strip_prefix("$$").and_then(|t| t.strip_suffix("$$")) {
        return inner.trim();
    }
    if let Some(inner) = s.strip_prefix("\\[").and_then(|t| t.strip_suffix("\\]")) {
        return inner.trim();
    }
    if let Some(inner) = s.strip_prefix("\\(").and_then(|t| t.strip_suffix("\\)")) {
        return inner.trim();
    }
    if s.len() >= 2 && s.starts_with('$') && s.ends_with('$') && !s[1..s.len() - 1].contains('$') {
        return s[1..s.len() - 1].trim();
    }
    s
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LatexTok {
    Command(String), // e.g., "frac", "alpha", "\\", "{", "}", ",", " "
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Caret,
    Underscore,
    Ampersand,
    Tilde,
    Space,
    Prime(u8), // 1 = ', 2 = '', 3 = '''
    Number(String),
    Char(char),
}

fn tokenize_latex(input: &str) -> Vec<LatexTok> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            tokens.push(LatexTok::Space);
            continue;
        }
        // TeX line comment `%...\n`
        if c == '%' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '\\' {
            i += 1;
            if i >= chars.len() {
                break;
            }
            let next = chars[i];
            if next.is_ascii_alphabetic() {
                let start = i;
                while i < chars.len() && chars[i].is_ascii_alphabetic() {
                    i += 1;
                }
                // Optional starred command name like `\operatorname*`
                if i < chars.len() && chars[i] == '*' {
                    let word: String = chars[start..i].iter().collect();
                    if matches!(word.as_str(), "operatorname" | "tag" | "hspace" | "vspace") {
                        i += 1;
                    }
                }
                let cmd: String = chars[start..i].iter().collect();
                tokens.push(LatexTok::Command(cmd));
            } else {
                tokens.push(LatexTok::Command(next.to_string()));
                i += 1;
            }
            continue;
        }
        match c {
            '{' => {
                tokens.push(LatexTok::LBrace);
                i += 1;
            }
            '}' => {
                tokens.push(LatexTok::RBrace);
                i += 1;
            }
            '[' => {
                tokens.push(LatexTok::LBracket);
                i += 1;
            }
            ']' => {
                tokens.push(LatexTok::RBracket);
                i += 1;
            }
            '^' => {
                tokens.push(LatexTok::Caret);
                i += 1;
            }
            '_' => {
                tokens.push(LatexTok::Underscore);
                i += 1;
            }
            '&' => {
                tokens.push(LatexTok::Ampersand);
                i += 1;
            }
            '~' => {
                tokens.push(LatexTok::Tilde);
                i += 1;
            }
            '\'' => {
                let mut count = 0u8;
                while i < chars.len() && chars[i] == '\'' && count < 3 {
                    count += 1;
                    i += 1;
                }
                tokens.push(LatexTok::Prime(count));
            }
            '0'..='9' => {
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                let num: String = chars[start..i].iter().collect();
                tokens.push(LatexTok::Number(num));
            }
            other => {
                tokens.push(LatexTok::Char(other));
                i += 1;
            }
        }
    }
    tokens
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LatexStop {
    Eof,
    RBrace,
    RBracket,
    RightCmd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InfixOp {
    Over,
    Atop,
    Choose,
}

struct LatexParser<'a> {
    tokens: &'a [LatexTok],
    pos: usize,
}

impl<'a> LatexParser<'a> {
    fn skip_spaces(&mut self) {
        while matches!(self.tokens.get(self.pos), Some(LatexTok::Space)) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<&'a LatexTok> {
        let mut idx = self.pos;
        while matches!(self.tokens.get(idx), Some(LatexTok::Space)) {
            idx += 1;
        }
        self.tokens.get(idx)
    }

    fn bump(&mut self) -> Option<&'a LatexTok> {
        self.skip_spaces();
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn bump_raw(&mut self) -> Option<&'a LatexTok> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn parse_group(&mut self, stop: LatexStop, depth: usize) -> EqNode {
        if depth >= MAX_PARSE_DEPTH {
            return EqNode::Symbol(String::new());
        }
        let mut items: Vec<EqNode> = Vec::new();
        let mut infix: Option<(InfixOp, Vec<EqNode>)> = None;
        let mut active_color: Option<ColorRef> = None;

        while let Some(tok) = self.peek() {
            match (stop, tok) {
                (LatexStop::RBrace, LatexTok::RBrace) => {
                    self.bump();
                    break;
                }
                (LatexStop::RBracket, LatexTok::RBracket) => {
                    self.bump();
                    break;
                }
                (LatexStop::RightCmd, LatexTok::Command(c)) if c == "right" => {
                    self.bump();
                    break;
                }
                _ => {}
            }

            // Handle TeX infix operators (`\over`, `\atop`, `\choose`)
            if let LatexTok::Command(c) = tok {
                let op = match c.as_str() {
                    "over" => Some(InfixOp::Over),
                    "atop" => Some(InfixOp::Atop),
                    "choose" => Some(InfixOp::Choose),
                    _ => None,
                };
                if let Some(kind) = op {
                    self.bump();
                    let left = std::mem::take(&mut items);
                    infix = Some((kind, left));
                    continue;
                }
                // Scoped color switch: `{\color{red} x + y}`
                if c == "color" {
                    self.bump();
                    let spec = self.parse_raw_color_arg();
                    active_color = parse_latex_color(&spec);
                    continue;
                }
                // Ignore pure layout/style switches that have no AST equivalent
                if matches!(
                    c.as_str(),
                    "displaystyle"
                        | "textstyle"
                        | "scriptstyle"
                        | "scriptscriptstyle"
                        | "limits"
                        | "nolimits"
                        | "mathopen"
                        | "mathclose"
                        | "mathord"
                        | "mathbin"
                        | "mathrel"
                        | "mathop"
                        | "mathpunct"
                        | "allowbreak"
                        | "nonumber"
                        | "notag"
                        | "hline"
                ) {
                    self.bump();
                    continue;
                }
            }

            let start_pos = self.pos;
            let node = self.parse_atom_with_scripts(depth + 1);

            // Detect prescript pattern: `{}_{sub}^{sup} base`
            if let EqNode::SubSup {
                ref base,
                ref sub,
                ref sup,
            } = node
                && is_empty_node(base)
                && (sub.is_some() || sup.is_some())
                && self.has_prescript_target(stop)
            {
                let target = self.parse_atom_with_scripts(depth + 1);
                let lsub = sub.clone();
                let lsup = sup.clone();
                // If target itself had postfix SubSup, attach PreScript to its base
                let combined = match target {
                    EqNode::SubSup {
                        base: tbase,
                        sub: tsub,
                        sup: tsup,
                    } => EqNode::SubSup {
                        base: Box::new(EqNode::PreScript {
                            base: tbase,
                            lsub,
                            lsup,
                        }),
                        sub: tsub,
                        sup: tsup,
                    },
                    other => EqNode::PreScript {
                        base: Box::new(other),
                        lsub,
                        lsup,
                    },
                };
                items.push(combined);
                continue;
            }

            items.push(node);
            if self.pos == start_pos {
                self.bump();
                break;
            }
        }

        let body = if let Some((kind, left_items)) = infix {
            let num = collapse_row(left_items);
            let den = collapse_row(items);
            match kind {
                InfixOp::Over => EqNode::Frac(Box::new(num), Box::new(den)),
                InfixOp::Atop => EqNode::Atop(Box::new(num), Box::new(den)),
                InfixOp::Choose => EqNode::Binom(Box::new(num), Box::new(den)),
            }
        } else {
            collapse_row(items)
        };

        if let Some(color) = active_color {
            EqNode::Colored {
                color,
                body: Box::new(body),
            }
        } else {
            body
        }
    }

    fn has_prescript_target(&self, stop: LatexStop) -> bool {
        match self.peek() {
            None => false,
            Some(LatexTok::RBrace) if stop == LatexStop::RBrace => false,
            Some(LatexTok::RBracket) if stop == LatexStop::RBracket => false,
            Some(LatexTok::Command(c)) if stop == LatexStop::RightCmd && c == "right" => false,
            Some(LatexTok::Ampersand) => false,
            Some(LatexTok::Command(c)) if c == "\\" || c == "end" => false,
            _ => true,
        }
    }

    fn parse_atom_with_scripts(&mut self, depth: usize) -> EqNode {
        if depth >= MAX_PARSE_DEPTH {
            return EqNode::Symbol(String::new());
        }
        let mut base = self.parse_atom(depth + 1);
        let mut force_limits = false;

        // Postfix primes (`'`, `''`, `'''`)
        while let Some(&LatexTok::Prime(n)) = self.peek() {
            self.bump();
            let kind = match n {
                1 => EqDecoration::Prime,
                2 => EqDecoration::Dprime,
                _ => EqDecoration::Tprime,
            };
            base = EqNode::Decorated {
                kind,
                body: Box::new(base),
            };
        }

        let mut sub: Option<Box<EqNode>> = None;
        let mut sup: Option<Box<EqNode>> = None;

        while let Some(tok) = self.peek() {
            match tok {
                LatexTok::Command(c) if c == "limits" => {
                    self.bump();
                    force_limits = true;
                }
                LatexTok::Command(c) if c == "nolimits" => {
                    self.bump();
                    force_limits = false;
                }
                LatexTok::Underscore => {
                    self.bump();
                    let arg = self.parse_arg(depth + 1);
                    sub = Some(Box::new(arg));
                }
                LatexTok::Caret => {
                    self.bump();
                    let arg = self.parse_arg(depth + 1);
                    sup = Some(Box::new(arg));
                }
                _ => break,
            }
        }

        // Convert `\overbrace{body}^{ann}` and `\underbrace{body}_{ann}` directly into BraceAnnotation
        if let EqNode::BraceAnnotation {
            over,
            body,
            annotation: None,
        } = base
        {
            if over && sup.is_some() && sub.is_none() {
                return EqNode::BraceAnnotation {
                    over: true,
                    body,
                    annotation: sup,
                };
            }
            if !over && sub.is_some() && sup.is_none() {
                return EqNode::BraceAnnotation {
                    over: false,
                    body,
                    annotation: sub,
                };
            }
            base = EqNode::BraceAnnotation {
                over,
                body,
                annotation: None,
            };
        }

        // Convert `x^{\prime}` into `EqDecoration::Prime`
        if sub.is_none()
            && let Some(ref s) = sup
            && let Some(prime_kind) = extract_prime_decoration(s)
        {
            return EqNode::Decorated {
                kind: prime_kind,
                body: Box::new(base),
            };
        }

        if sub.is_some() || sup.is_some() {
            if force_limits || is_stacked_or_integral_limit(&base) {
                EqNode::Limits {
                    op: Box::new(base),
                    from: sub,
                    to: sup,
                }
            } else {
                EqNode::SubSup {
                    base: Box::new(base),
                    sub,
                    sup,
                }
            }
        } else {
            base
        }
    }

    fn parse_arg(&mut self, depth: usize) -> EqNode {
        if depth >= MAX_PARSE_DEPTH {
            return EqNode::Symbol(String::new());
        }
        match self.peek() {
            Some(LatexTok::LBrace) => {
                self.bump();
                self.parse_group(LatexStop::RBrace, depth + 1)
            }
            _ => self.parse_atom(depth + 1),
        }
    }

    fn parse_optional_bracket_arg(&mut self, depth: usize) -> Option<EqNode> {
        if matches!(self.peek(), Some(LatexTok::LBracket)) {
            self.bump();
            Some(self.parse_group(LatexStop::RBracket, depth + 1))
        } else {
            None
        }
    }

    fn parse_raw_braced_text(&mut self) -> String {
        if matches!(self.peek(), Some(LatexTok::LBrace)) {
            self.bump();
            let mut out = String::new();
            let mut brace_depth = 1usize;
            while let Some(tok) = self.bump_raw() {
                match tok {
                    LatexTok::LBrace => {
                        brace_depth += 1;
                        out.push('{');
                    }
                    LatexTok::RBrace => {
                        brace_depth -= 1;
                        if brace_depth == 0 {
                            break;
                        }
                        out.push('}');
                    }
                    LatexTok::LBracket => out.push('['),
                    LatexTok::RBracket => out.push(']'),
                    LatexTok::Caret => out.push('^'),
                    LatexTok::Underscore => out.push('_'),
                    LatexTok::Ampersand => out.push('&'),
                    LatexTok::Tilde | LatexTok::Space => out.push(' '),
                    LatexTok::Prime(n) => {
                        for _ in 0..*n {
                            out.push('\'');
                        }
                    }
                    LatexTok::Number(n) => out.push_str(n),
                    LatexTok::Char(c) => out.push(*c),
                    LatexTok::Command(c) => match c.as_str() {
                        "{" | "}" | "%" | "$" | "#" | "&" | "_" => out.push_str(c),
                        " " | "," | ";" | ":" => out.push(' '),
                        "textbackslash" => out.push('\\'),
                        "AA" => out.push('Å'),
                        other => {
                            if let Some(sym) = lookup_latex_symbol(other) {
                                out.push_str(sym);
                            } else {
                                out.push_str(other);
                            }
                        }
                    },
                }
            }
            out
        } else {
            match self.bump() {
                Some(LatexTok::Char(c)) => c.to_string(),
                Some(LatexTok::Number(n)) => n.clone(),
                Some(LatexTok::Command(c)) => c.clone(),
                _ => String::new(),
            }
        }
    }

    fn parse_raw_bracket_text(&mut self) -> Option<String> {
        if !matches!(self.peek(), Some(LatexTok::LBracket)) {
            return None;
        }
        self.bump();
        let mut out = String::new();
        let mut depth = 1usize;
        while let Some(tok) = self.bump_raw() {
            match tok {
                LatexTok::LBracket => {
                    depth += 1;
                    out.push('[');
                }
                LatexTok::RBracket => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(']');
                }
                LatexTok::Space => out.push(' '),
                LatexTok::Char(c) => out.push(*c),
                LatexTok::Number(n) => out.push_str(n),
                LatexTok::Command(c) => out.push_str(c),
                _ => {}
            }
        }
        Some(out)
    }

    fn parse_raw_color_arg(&mut self) -> String {
        let model = self.parse_raw_bracket_text();
        let val = self.parse_raw_braced_text();
        if let Some(m) = model
            && m.eq_ignore_ascii_case("HTML")
            && !val.starts_with('#')
        {
            return format!("#{val}");
        }
        val
    }

    fn parse_delimiter_token(&mut self) -> String {
        match self.bump() {
            Some(LatexTok::Char(c)) => c.to_string(),
            Some(LatexTok::LBracket) => "[".to_string(),
            Some(LatexTok::RBracket) => "]".to_string(),
            Some(LatexTok::LBrace) => "{".to_string(),
            Some(LatexTok::RBrace) => "}".to_string(),
            Some(LatexTok::Command(c)) => match c.as_str() {
                "{" | "lbrace" => "{".to_string(),
                "}" | "rbrace" => "}".to_string(),
                "|" | "Vert" | "lVert" | "rVert" => "||".to_string(),
                "vert" | "lvert" | "rvert" => "|".to_string(),
                "langle" => "langle".to_string(),
                "rangle" => "rangle".to_string(),
                "lfloor" => "lfloor".to_string(),
                "rfloor" => "rfloor".to_string(),
                "lceil" => "lceil".to_string(),
                "rceil" => "rceil".to_string(),
                "backslash" => "\\".to_string(),
                other => other.to_string(),
            },
            _ => ".".to_string(),
        }
    }

    fn parse_atom(&mut self, depth: usize) -> EqNode {
        if depth >= MAX_PARSE_DEPTH {
            return EqNode::Symbol(String::new());
        }
        let Some(tok) = self.bump() else {
            return EqNode::Symbol(String::new());
        };
        match tok {
            LatexTok::LBrace => self.parse_group(LatexStop::RBrace, depth + 1),
            LatexTok::RBrace | LatexTok::Space => EqNode::Symbol(String::new()),
            LatexTok::LBracket => EqNode::Symbol("[".to_string()),
            LatexTok::RBracket => EqNode::Symbol("]".to_string()),
            LatexTok::Tilde => EqNode::Space { em: 0.25 },
            LatexTok::Number(n) => EqNode::Symbol(n.clone()),
            LatexTok::Char(c) => EqNode::Symbol(c.to_string()),
            LatexTok::Ampersand => EqNode::Symbol("&".to_string()),
            LatexTok::Caret => {
                // Stray `^` without base: treat as superscript on empty base
                let sup = self.parse_arg(depth + 1);
                EqNode::SubSup {
                    base: Box::new(EqNode::Symbol(String::new())),
                    sub: None,
                    sup: Some(Box::new(sup)),
                }
            }
            LatexTok::Underscore => {
                let sub = self.parse_arg(depth + 1);
                EqNode::SubSup {
                    base: Box::new(EqNode::Symbol(String::new())),
                    sub: Some(Box::new(sub)),
                    sup: None,
                }
            }
            LatexTok::Prime(n) => {
                let glyph = match n {
                    1 => "′",
                    2 => "″",
                    _ => "‴",
                };
                EqNode::Symbol(glyph.to_string())
            }
            LatexTok::Command(cmd) => self.parse_command(cmd, depth + 1),
        }
    }

    fn parse_command(&mut self, cmd: &str, depth: usize) -> EqNode {
        if depth >= MAX_PARSE_DEPTH {
            return EqNode::Symbol(String::new());
        }
        match cmd {
            // Fractions & binomials
            "frac" | "dfrac" | "cfrac" => {
                let num = self.parse_arg(depth + 1);
                let den = self.parse_arg(depth + 1);
                EqNode::Frac(Box::new(num), Box::new(den))
            }
            "tfrac" => {
                let num = self.parse_arg(depth + 1);
                let den = self.parse_arg(depth + 1);
                EqNode::Scaled {
                    scale: 0.82,
                    body: Box::new(EqNode::Frac(Box::new(num), Box::new(den))),
                }
            }
            "binom" | "dbinom" | "tbinom" => {
                let top = self.parse_arg(depth + 1);
                let bot = self.parse_arg(depth + 1);
                EqNode::Binom(Box::new(top), Box::new(bot))
            }
            "genfrac" => {
                let left = self.parse_raw_braced_text();
                let right = self.parse_raw_braced_text();
                let thickness = self.parse_raw_braced_text();
                let _style = self.parse_raw_braced_text();
                let num = self.parse_arg(depth + 1);
                let den = self.parse_arg(depth + 1);
                let is_zero_thickness =
                    thickness.trim().starts_with('0') && !thickness.trim().starts_with("0.");
                let core = if is_zero_thickness {
                    if left.trim() == "(" && right.trim() == ")" {
                        return EqNode::Binom(Box::new(num), Box::new(den));
                    }
                    EqNode::Atop(Box::new(num), Box::new(den))
                } else {
                    EqNode::Frac(Box::new(num), Box::new(den))
                };
                if !left.trim().is_empty() || !right.trim().is_empty() {
                    EqNode::Delimited {
                        left: if left.trim().is_empty() {
                            ".".to_string()
                        } else {
                            left.trim().to_string()
                        },
                        right: if right.trim().is_empty() {
                            ".".to_string()
                        } else {
                            right.trim().to_string()
                        },
                        body: Box::new(core),
                    }
                } else {
                    core
                }
            }

            // Roots
            "sqrt" => {
                if let Some(deg) = self.parse_optional_bracket_arg(depth + 1) {
                    let body = self.parse_arg(depth + 1);
                    EqNode::Root(Box::new(deg), Box::new(body))
                } else {
                    let body = self.parse_arg(depth + 1);
                    EqNode::Sqrt(Box::new(body))
                }
            }

            // Environments (`\begin{...} ... \end{...}`)
            "begin" => self.parse_environment(depth + 1),

            // Auto-sizing delimiters (`\left ... \right`)
            "left" => {
                let left = self.parse_delimiter_token();
                let body = self.parse_group(LatexStop::RightCmd, depth + 1);
                let right = self.parse_delimiter_token();
                EqNode::Delimited {
                    left,
                    right,
                    body: Box::new(body),
                }
            }
            "middle" => {
                let d = self.parse_delimiter_token();
                EqNode::Symbol(d)
            }
            "big" | "Big" | "bigg" | "Bigg" | "bigl" | "bigr" | "Bigl" | "Bigr" | "biggl"
            | "biggr" | "Biggl" | "Biggr" | "bigm" | "Bigm" | "biggm" | "Biggm" => {
                let d = self.parse_delimiter_token();
                EqNode::Scaled {
                    scale: 1.35,
                    body: Box::new(EqNode::Symbol(d)),
                }
            }

            // Overbrace & underbrace
            "overbrace" => {
                let body = self.parse_arg(depth + 1);
                EqNode::BraceAnnotation {
                    over: true,
                    body: Box::new(body),
                    annotation: None,
                }
            }
            "underbrace" => {
                let body = self.parse_arg(depth + 1);
                EqNode::BraceAnnotation {
                    over: false,
                    body: Box::new(body),
                    annotation: None,
                }
            }

            // Stacked relations (`\overset`, `\underset`, `\stackrel`)
            "overset" | "stackrel" => {
                let top = self.parse_arg(depth + 1);
                let op = self.parse_arg(depth + 1);
                // Recognize `\overset{\frown}{AB}` -> `EqDecoration::Arch`
                if matches!(&top, EqNode::Symbol(s) if s == "⌢") {
                    return EqNode::Decorated {
                        kind: EqDecoration::Arch,
                        body: Box::new(op),
                    };
                }
                // Merge nested `\overset{top}{\underset{bot}{op}}`
                if let EqNode::Rel {
                    op: inner_op,
                    over: None,
                    under,
                } = op
                {
                    EqNode::Rel {
                        op: inner_op,
                        over: Some(Box::new(top)),
                        under,
                    }
                } else {
                    EqNode::Rel {
                        op: Box::new(op),
                        over: Some(Box::new(top)),
                        under: None,
                    }
                }
            }
            "underset" => {
                let bot = self.parse_arg(depth + 1);
                let op = self.parse_arg(depth + 1);
                if let EqNode::Rel {
                    op: inner_op,
                    over,
                    under: None,
                } = op
                {
                    EqNode::Rel {
                        op: inner_op,
                        over,
                        under: Some(Box::new(bot)),
                    }
                } else {
                    EqNode::Rel {
                        op: Box::new(op),
                        over: None,
                        under: Some(Box::new(bot)),
                    }
                }
            }

            // Extensible arrows (`\xrightarrow`, `\xleftarrow`, ...)
            "xrightarrow" | "xleftarrow" | "xleftrightarrow" | "xRightarrow" | "xLeftarrow"
            | "xLeftrightarrow" => {
                let dir = match cmd {
                    "xleftarrow" => ExtArrowDir::Left,
                    "xleftrightarrow" => ExtArrowDir::LeftRight,
                    "xRightarrow" => ExtArrowDir::DoubleRight,
                    "xLeftarrow" => ExtArrowDir::DoubleLeft,
                    "xLeftrightarrow" => ExtArrowDir::DoubleLeftRight,
                    _ => ExtArrowDir::Right,
                };
                let under = self.parse_optional_bracket_arg(depth + 1).map(Box::new);
                let over_node = self.parse_arg(depth + 1);
                let over = if is_empty_node(&over_node) {
                    None
                } else {
                    Some(Box::new(over_node))
                };
                EqNode::ExtArrow { dir, over, under }
            }

            // Prescripts (`\prescript{sup}{sub}{base}`)
            "prescript" => {
                let lsup_node = self.parse_arg(depth + 1);
                let lsub_node = self.parse_arg(depth + 1);
                let base = self.parse_arg(depth + 1);
                EqNode::PreScript {
                    base: Box::new(base),
                    lsub: if is_empty_node(&lsub_node) {
                        None
                    } else {
                        Some(Box::new(lsub_node))
                    },
                    lsup: if is_empty_node(&lsup_node) {
                        None
                    } else {
                        Some(Box::new(lsup_node))
                    },
                }
            }

            // Long division
            "longdiv" => {
                let divisor = self.parse_arg(depth + 1);
                let dividend = self.parse_arg(depth + 1);
                EqNode::LongDiv(Box::new(divisor), Box::new(dividend))
            }

            // Decorations & accents
            "hat" | "widehat" => self.wrap_decoration(EqDecoration::Hat, depth),
            "bar" => self.wrap_decoration(EqDecoration::Bar, depth),
            "vec" | "overrightarrow" => self.wrap_decoration(EqDecoration::Vec, depth),
            "tilde" | "widetilde" => self.wrap_decoration(EqDecoration::Tilde, depth),
            "dot" => self.wrap_decoration(EqDecoration::Dot, depth),
            "ddot" => self.wrap_decoration(EqDecoration::Ddot, depth),
            "underline" => self.wrap_decoration(EqDecoration::Underline, depth),
            "overline" => self.wrap_decoration(EqDecoration::Overline, depth),
            "boxed" => self.wrap_decoration(EqDecoration::Box, depth),
            "check" => self.wrap_decoration(EqDecoration::Check, depth),
            "acute" => self.wrap_decoration(EqDecoration::Acute, depth),
            "grave" => self.wrap_decoration(EqDecoration::Grave, depth),
            "breve" => self.wrap_decoration(EqDecoration::Breve, depth),
            "overleftrightarrow" => self.wrap_decoration(EqDecoration::Dyad, depth),
            "cancel" | "bcancel" | "xcancel" => self.wrap_decoration(EqDecoration::Cancel, depth),

            // Negation (`\not =`, `\not\in`, ...)
            "not" => {
                let inner = self.parse_atom(depth + 1);
                if let EqNode::Symbol(ref s) = inner
                    && let Some(neg) = lookup_negated_symbol(s)
                {
                    EqNode::Symbol(neg.to_string())
                } else {
                    EqNode::Decorated {
                        kind: EqDecoration::Cancel,
                        body: Box::new(inner),
                    }
                }
            }

            // Font styles
            "mathbf" | "boldsymbol" | "bm" | "bf" => self.wrap_style(EqFontStyle::Bold, depth),
            "mathrm" | "rm" => self.wrap_style(EqFontStyle::Roman, depth),
            "mathit" | "it" => self.wrap_style(EqFontStyle::Italic, depth),
            "mathsf" | "sf" => self.wrap_style(EqFontStyle::SansSerif, depth),
            "mathtt" | "tt" => self.wrap_style(EqFontStyle::Monospace, depth),
            "mathcal" | "mathscr" => self.wrap_style(EqFontStyle::Calligraphic, depth),
            "mathfrak" => self.wrap_style(EqFontStyle::Fraktur, depth),
            "mathbb" => self.wrap_style(EqFontStyle::Blackboard, depth),

            // Text & custom operators
            "text" | "textrm" | "mbox" | "hbox" => {
                let text = self.parse_raw_braced_text();
                EqNode::Text(text)
            }
            "textbf" => {
                let text = self.parse_raw_braced_text();
                EqNode::Styled {
                    style: EqFontStyle::Bold,
                    body: Box::new(EqNode::Text(text)),
                }
            }
            "textit" => {
                let text = self.parse_raw_braced_text();
                EqNode::Styled {
                    style: EqFontStyle::Italic,
                    body: Box::new(EqNode::Text(text)),
                }
            }
            "operatorname" | "operatorname*" => {
                let name = self.parse_raw_braced_text();
                if let Some(roman) = lookup_roman_function(&name) {
                    EqNode::Styled {
                        style: EqFontStyle::Roman,
                        body: Box::new(EqNode::Symbol(roman.to_string())),
                    }
                } else {
                    EqNode::Styled {
                        style: EqFontStyle::Roman,
                        body: Box::new(EqNode::Symbol(name)),
                    }
                }
            }

            // Colors
            "textcolor" => {
                let spec = self.parse_raw_color_arg();
                let color = parse_latex_color(&spec).unwrap_or(ColorRef::BLACK);
                let body = self.parse_arg(depth + 1);
                EqNode::Colored {
                    color,
                    body: Box::new(body),
                }
            }

            // Scaling
            "scalebox" => {
                let factor_str = self.parse_raw_braced_text();
                let _vfactor = self.parse_optional_bracket_arg(depth + 1);
                let factor = factor_str
                    .trim()
                    .parse::<f64>()
                    .unwrap_or(1.0)
                    .clamp(0.25, 4.0);
                let body = self.parse_arg(depth + 1);
                EqNode::Scaled {
                    scale: factor,
                    body: Box::new(body),
                }
            }

            // Phantoms
            "phantom" => EqNode::Phantom {
                kind: PhantomKind::Full,
                body: Box::new(self.parse_arg(depth + 1)),
            },
            "hphantom" => EqNode::Phantom {
                kind: PhantomKind::Horizontal,
                body: Box::new(self.parse_arg(depth + 1)),
            },
            "vphantom" => EqNode::Phantom {
                kind: PhantomKind::Vertical,
                body: Box::new(self.parse_arg(depth + 1)),
            },

            // Spacing commands
            "," | "thinspace" => EqNode::Space { em: 0.167 },
            ":" | "medspace" => EqNode::Space { em: 0.222 },
            ";" | "thickspace" => EqNode::Space { em: 0.278 },
            "!" | "negthinspace" => EqNode::Space { em: -0.167 },
            " " => EqNode::Space { em: 0.25 },
            "enspace" => EqNode::Space { em: 0.5 },
            "quad" => EqNode::Space { em: 1.0 },
            "qquad" => EqNode::Space { em: 2.0 },

            // Escaped literal characters
            "{" => EqNode::Symbol("{".to_string()),
            "}" => EqNode::Symbol("}".to_string()),
            "|" => EqNode::Symbol("‖".to_string()),
            "%" => EqNode::Symbol("%".to_string()),
            "$" => EqNode::Symbol("$".to_string()),
            "#" => EqNode::Symbol("#".to_string()),
            "&" => EqNode::Symbol("&".to_string()),
            "_" => EqNode::Symbol("_".to_string()),

            // Special LaTeX synonyms not already in lookup_math_symbol
            "bmod" | "mod" => EqNode::Styled {
                style: EqFontStyle::Roman,
                body: Box::new(EqNode::Symbol("mod".to_string())),
            },
            "pmod" => {
                let arg = self.parse_arg(depth + 1);
                EqNode::Delimited {
                    left: "(".to_string(),
                    right: ")".to_string(),
                    body: Box::new(EqNode::Row(vec![
                        EqNode::Styled {
                            style: EqFontStyle::Roman,
                            body: Box::new(EqNode::Symbol("mod".to_string())),
                        },
                        arg,
                    ])),
                }
            }

            // General symbol / Roman function lookup
            other => {
                if let Some(sym) = lookup_latex_symbol(other) {
                    EqNode::Symbol(sym.to_string())
                } else if let Some(func) = lookup_roman_function(other) {
                    EqNode::Styled {
                        style: EqFontStyle::Roman,
                        body: Box::new(EqNode::Symbol(func.to_string())),
                    }
                } else {
                    EqNode::Symbol(other.to_string())
                }
            }
        }
    }

    fn wrap_decoration(&mut self, kind: EqDecoration, depth: usize) -> EqNode {
        let body = self.parse_arg(depth + 1);
        EqNode::Decorated {
            kind,
            body: Box::new(body),
        }
    }

    fn wrap_style(&mut self, style: EqFontStyle, depth: usize) -> EqNode {
        let body = self.parse_arg(depth + 1);
        EqNode::Styled {
            style,
            body: Box::new(body),
        }
    }

    fn parse_environment(&mut self, depth: usize) -> EqNode {
        let env_name = self.parse_raw_braced_text();
        let trimmed = env_name.trim();

        let mut col_aligns = Vec::new();
        if trimmed == "array" {
            let spec = self.parse_raw_braced_text();
            for ch in spec.chars() {
                match ch.to_ascii_lowercase() {
                    'l' => col_aligns.push(MatrixColAlign::Left),
                    'c' => col_aligns.push(MatrixColAlign::Center),
                    'r' => col_aligns.push(MatrixColAlign::Right),
                    _ => {}
                }
            }
        }

        let mut rows: Vec<Vec<EqNode>> = Vec::new();
        let mut row_tags: Vec<Option<String>> = Vec::new();
        let mut cur_row: Vec<EqNode> = Vec::new();
        let mut cur_cell: Vec<EqNode> = Vec::new();
        let mut cur_tag: Option<String> = None;

        while let Some(tok) = self.peek() {
            if depth >= MAX_PARSE_DEPTH {
                break;
            }
            match tok {
                LatexTok::Command(c) if c == "end" => {
                    self.bump();
                    let _ = self.parse_raw_braced_text();
                    break;
                }
                LatexTok::Command(c) if c == "\\" => {
                    self.bump();
                    // Optional row-spacing argument like `\\[4pt]`
                    let _ = self.parse_raw_bracket_text();
                    cur_row.push(collapse_row(std::mem::take(&mut cur_cell)));
                    rows.push(std::mem::take(&mut cur_row));
                    row_tags.push(cur_tag.take());
                }
                LatexTok::Ampersand => {
                    self.bump();
                    cur_row.push(collapse_row(std::mem::take(&mut cur_cell)));
                }
                LatexTok::Command(c) if c == "tag" || c == "tag*" => {
                    self.bump();
                    let raw = self.parse_raw_braced_text();
                    let t = raw.trim();
                    cur_tag = Some(if t.starts_with('(') && t.ends_with(')') {
                        t.to_string()
                    } else {
                        format!("({t})")
                    });
                }
                LatexTok::Command(c) if c == "notag" || c == "nonumber" => {
                    self.bump();
                    cur_tag = Some(String::new());
                }
                LatexTok::Command(c) if c == "hline" => {
                    self.bump();
                }
                _ => {
                    let start_pos = self.pos;
                    cur_cell.push(self.parse_atom_with_scripts(depth + 1));
                    if self.pos == start_pos {
                        self.bump();
                        break;
                    }
                }
            }
        }

        if !cur_cell.is_empty() || !cur_row.is_empty() {
            cur_row.push(collapse_row(cur_cell));
            rows.push(cur_row);
            row_tags.push(cur_tag.take());
        }

        // Single-column gather / gathered maps to Pile; single-column array maps to AlignedPile!
        if matches!(trimmed, "gather" | "gather*" | "gathered")
            && rows.iter().all(|r| r.len() <= 1)
            && row_tags.iter().all(Option::is_none)
        {
            let items = rows.into_iter().flatten().collect();
            return EqNode::Pile(items);
        }
        if trimmed == "array"
            && col_aligns.len() == 1
            && rows.iter().all(|r| r.len() <= 1)
            && row_tags.iter().all(Option::is_none)
        {
            let align = match col_aligns[0] {
                MatrixColAlign::Left => PileAlign::Left,
                MatrixColAlign::Center => PileAlign::Center,
                MatrixColAlign::Right => PileAlign::Right,
            };
            let items = rows.into_iter().flatten().collect();
            return EqNode::AlignedPile { align, items };
        }

        let kind = match trimmed {
            "pmatrix" => MatrixKind::Paren,
            "bmatrix" => MatrixKind::Bracket,
            "Bmatrix" => MatrixKind::Brace,
            "vmatrix" | "Vmatrix" => MatrixKind::Det,
            "cases" | "dcases" | "rcases" => MatrixKind::Cases,
            "aligned" | "align*" | "eqnarray*" | "split" => MatrixKind::EqAlign,
            "align" | "eqnarray" => MatrixKind::EqAlignNumbered,
            _ => MatrixKind::Plain,
        };

        if trimmed == "Vmatrix" {
            // Double-bar determinant `|| M ||`
            return EqNode::Delimited {
                left: "||".to_string(),
                right: "||".to_string(),
                body: Box::new(EqNode::Matrix {
                    kind: MatrixKind::Plain,
                    rows,
                    col_aligns,
                    row_tags,
                }),
            };
        }

        EqNode::Matrix {
            kind,
            rows,
            col_aligns,
            row_tags,
        }
    }
}

fn lookup_latex_symbol(cmd: &str) -> Option<&'static str> {
    if let Some(sym) = lookup_math_symbol(cmd) {
        return Some(sym);
    }
    match cmd {
        "to" => Some("→"),
        "gets" => Some("←"),
        "land" | "wedge" => Some("∧"),
        "lor" | "vee" => Some("∨"),
        "lnot" | "neg" => Some("¬"),
        "le" | "leq" | "leqslant" => Some("≤"),
        "ge" | "geq" | "geqslant" => Some("≥"),
        "ne" | "neq" => Some("≠"),
        "nless" => Some("≮"),
        "ngtr" => Some("≯"),
        "nleq" => Some("≰"),
        "ngeq" => Some("≱"),
        "nsim" => Some("≁"),
        "ncong" => Some("≇"),
        "nparallel" => Some("∦"),
        "dots" | "ldots" | "dotsc" | "dotsb" | "dotsm" | "dotsi" => Some("…"),
        "Vert" | "lVert" | "rVert" => Some("‖"),
        "vert" | "lvert" | "rvert" => Some("|"),
        "backslash" => Some("∖"),
        "coloneqq" => Some("≔"),
        "eqqcolon" => Some("≕"),
        "rightleftharpoons" => Some("⇌"),
        "leftrightharpoons" => Some("⇋"),
        "leadsto" => Some("⇝"),
        "twoheadrightarrow" => Some("↠"),
        "twoheadleftarrow" => Some("↞"),
        "longmapsto" => Some("⟼"),
        "implies" => Some("⇒"),
        "impliedby" => Some("⇐"),
        "iff" => Some("⇔"),
        "circ" => Some("∘"),
        "blacksquare" => Some("■"),
        "blacktriangle" => Some("▲"),
        "S" => Some("§"),
        "P" => Some("¶"),
        "pounds" => Some("£"),
        "yen" => Some("¥"),
        "euro" => Some("€"),
        "inf" => Some("inf"),
        _ => None,
    }
}

fn parse_latex_color(spec: &str) -> Option<ColorRef> {
    parse_eq_color(spec)
}

fn is_empty_node(node: &EqNode) -> bool {
    match node {
        EqNode::Symbol(s) => s.is_empty(),
        EqNode::Row(items) => items.is_empty(),
        _ => false,
    }
}

fn is_stacked_or_integral_limit(node: &EqNode) -> bool {
    match node {
        EqNode::Symbol(s) => is_stacked_limit_glyph(s) || is_integral_glyph(s),
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. } => is_stacked_or_integral_limit(body),
        _ => false,
    }
}

fn extract_prime_decoration(node: &EqNode) -> Option<EqDecoration> {
    match node {
        EqNode::Symbol(s) => match s.as_str() {
            "′" => Some(EqDecoration::Prime),
            "″" => Some(EqDecoration::Dprime),
            "‴" => Some(EqDecoration::Tprime),
            _ => None,
        },
        EqNode::Row(items) if !items.is_empty() => {
            let mut count = 0usize;
            for item in items {
                match item {
                    EqNode::Symbol(s) if s == "′" => count += 1,
                    EqNode::Symbol(s) if s == "″" => count += 2,
                    EqNode::Symbol(s) if s == "‴" => count += 3,
                    _ => return None,
                }
            }
            match count {
                1 => Some(EqDecoration::Prime),
                2 => Some(EqDecoration::Dprime),
                3 => Some(EqDecoration::Tprime),
                _ => None,
            }
        }
        _ => None,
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
