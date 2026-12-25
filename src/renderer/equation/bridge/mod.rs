//! Bidirectional LaTeX / W3C Presentation MathML 3.0 / OOXML OMML <-> Hancom EqEdit v6.0
//! converter, pure-Rust OpenType `MATH` table parser & optical glyph assembly engine,
//! and chemical formula / molecular ring `VectorPath` layout (Wave 14).
//!
//! 100% deterministic and WASM-safe (zero wall-clock or OS I/O dependencies).

pub mod chemistry;
pub mod latex;
pub mod mathml;
pub mod ot_math;

#[cfg(test)]
mod tests;

use crate::renderer::equation::{
    BenzeneStyle, ChemRingStyle, EqDecoration, EqFontStyle, EqNode, ExtArrowDir, MatrixColAlign,
    MatrixKind, PhantomKind, PileAlign,
};
use crate::units::ColorRef;

pub use chemistry::{
    BondOrder, ChemExpression, ChemLabelPos, ChemNode, ChemOp, MolecularRingLayout,
    MolecularRingSpec, ReactionArrowKind, RingSubstituent, RingTemplate, chem_to_eqedit,
    chem_to_latex, chem_to_mathml, layout_eq_node_ring, layout_molecular_ring,
    parse_chem_expression, ring_to_paint_ops,
};
pub use latex::{ast_to_latex, eqedit_to_latex, latex_to_ast, latex_to_eqedit};
pub use mathml::{
    MathDisplayMode, ast_to_mathml, eqedit_to_mathml, eqedit_to_mathml_inline,
    eqedit_to_mathml_with_display, mathml_to_ast, mathml_to_eqedit, omml_to_ast, omml_to_eqedit,
};
pub use ot_math::{
    AssembledGlyph, GlyphAssembly, GlyphPartPlacement, GlyphPartRecord, MathConstants,
    MathGlyphConstruction, MathGlyphInfo, MathGlyphVariantRecord, MathKern, MathKernCorner,
    MathKernInfoRecord, MathTable, MathVariants, OpticalSelection, extract_math_table_from_sfnt,
};

/// Map a Unicode math glyph back to its canonical Hancom EqEdit v6.0 keyword.
pub(crate) fn unicode_to_eqedit_keyword(sym: &str) -> Option<&'static str> {
    match sym {
        // Greek uppercase
        "Α" => Some("Alpha"),
        "Β" => Some("Beta"),
        "Γ" => Some("Gamma"),
        "Δ" => Some("Delta"),
        "Ε" => Some("Epsilon"),
        "Ζ" => Some("Zeta"),
        "Η" => Some("Eta"),
        "Θ" => Some("Theta"),
        "Ι" => Some("Iota"),
        "Κ" => Some("Kappa"),
        "Λ" => Some("Lambda"),
        "Μ" => Some("Mu"),
        "Ν" => Some("Nu"),
        "Ξ" => Some("Xi"),
        "Ο" => Some("Omicron"),
        "Π" => Some("Pi"),
        "Ρ" => Some("Rho"),
        "Σ" => Some("Sigma"),
        "Τ" => Some("Tau"),
        "Υ" => Some("Upsilon"),
        "Φ" => Some("Phi"),
        "Χ" => Some("Chi"),
        "Ψ" => Some("Psi"),
        "Ω" => Some("Omega"),

        // Greek lowercase + variants
        "α" => Some("alpha"),
        "β" => Some("beta"),
        "γ" => Some("gamma"),
        "δ" => Some("delta"),
        "ε" | "ϵ" => Some("epsilon"),
        "ζ" => Some("zeta"),
        "η" => Some("eta"),
        "θ" => Some("theta"),
        "ϑ" => Some("vartheta"),
        "ι" => Some("iota"),
        "κ" | "ϰ" => Some("kappa"),
        "λ" => Some("lambda"),
        "μ" => Some("mu"),
        "ν" => Some("nu"),
        "ξ" => Some("xi"),
        "ο" => Some("omicron"),
        "π" => Some("pi"),
        "ϖ" => Some("varpi"),
        "ρ" => Some("rho"),
        "ϱ" => Some("varrho"),
        "σ" => Some("sigma"),
        "ς" => Some("varsigma"),
        "τ" => Some("tau"),
        "υ" => Some("upsilon"),
        "φ" | "ϕ" => Some("phi"),
        "χ" => Some("chi"),
        "ψ" => Some("psi"),
        "ω" => Some("omega"),

        // Big operators & integrals
        "∑" => Some("SUM"),
        "∏" => Some("PROD"),
        "∐" => Some("COPROD"),
        "∫" => Some("INT"),
        "∬" => Some("DINT"),
        "∭" => Some("TINT"),
        "∮" => Some("OINT"),
        "∯" => Some("ODINT"),
        "∰" => Some("OTINT"),
        "⋃" => Some("BIGCUP"),
        "⋂" => Some("BIGCAP"),
        "⨆" => Some("BIGSQCUP"),
        "⨁" => Some("BIGOPLUS"),
        "⨂" => Some("BIGOTIMES"),
        "⋁" => Some("BIGVEE"),
        "⋀" => Some("BIGWEDGE"),

        // Binary & arithmetic operators
        "−" => Some("-"),
        "±" => Some("+-"),
        "∓" => Some("-+"),
        "×" => Some("times"),
        "·" => Some("cdot"),
        "÷" => Some("div"),
        "∗" => Some("ast"),
        "⋆" => Some("star"),
        "∘" => Some("circ"),
        "•" => Some("bullet"),
        "⊕" => Some("oplus"),
        "⊖" => Some("ominus"),
        "⊗" => Some("otimes"),
        "⊘" => Some("oslash"),
        "⊙" => Some("odot"),
        "†" => Some("dagger"),
        "‡" => Some("ddagger"),
        "⨿" => Some("amalg"),
        "≀" => Some("wr"),
        "∖" => Some("setminus"),
        "◇" => Some("diamond"),
        "△" => Some("triangle"),
        "▽" => Some("triangledown"),

        // Relations
        "≠" => Some("!="),
        "≤" => Some("<="),
        "≥" => Some(">="),
        "≈" => Some("approx"),
        "≡" => Some("equiv"),
        "∼" => Some("sim"),
        "≃" => Some("simeq"),
        "≅" => Some("cong"),
        "∝" => Some("propto"),
        "≪" => Some("ll"),
        "≫" => Some("gg"),
        "≺" => Some("prec"),
        "≻" => Some("succ"),
        "≼" => Some("preceq"),
        "≽" => Some("succeq"),
        "⊥" => Some("perp"),
        "⊤" => Some("top"),
        "∥" => Some("parallel"),
        "∣" => Some("mid"),
        "∤" => Some("nmid"),
        "⊨" => Some("models"),
        "⊢" => Some("vdash"),
        "⊣" => Some("dashv"),
        "≍" => Some("asymp"),
        "≐" => Some("doteq"),
        "⋈" => Some("bowtie"),
        "⌣" => Some("smile"),
        "⌢" => Some("frown"),

        // Negated relations
        "≮" => Some("NOT <"),
        "≯" => Some("NOT >"),
        "≰" => Some("NOT <="),
        "≱" => Some("NOT >="),
        "∌" => Some("NOT ni"),
        "⊄" => Some("NOT subset"),
        "⊅" => Some("NOT supset"),
        "≢" => Some("NOT equiv"),
        "≉" => Some("NOT approx"),
        "≁" => Some("NOT sim"),
        "≄" => Some("NOT simeq"),
        "≇" => Some("NOT cong"),
        "∦" => Some("NOT parallel"),

        // Set theory & logic
        "∀" => Some("forall"),
        "∃" => Some("exists"),
        "∄" => Some("nexists"),
        "∈" => Some("in"),
        "∉" => Some("notin"),
        "∋" => Some("ni"),
        "⊂" => Some("subset"),
        "⊃" => Some("supset"),
        "⊆" => Some("subseteq"),
        "⊇" => Some("supseteq"),
        "⊈" => Some("nsubseteq"),
        "⊉" => Some("nsupseteq"),
        "⊏" => Some("sqsubset"),
        "⊐" => Some("sqsupset"),
        "⊑" => Some("sqsubseteq"),
        "⊒" => Some("sqsupseteq"),
        "∪" => Some("cup"),
        "∩" => Some("cap"),
        "⊔" => Some("sqcup"),
        "⊓" => Some("sqcap"),
        "∅" => Some("emptyset"),
        "¬" => Some("neg"),
        "∧" => Some("land"),
        "∨" => Some("lor"),
        "∴" => Some("therefore"),
        "∵" => Some("because"),

        // Arrows
        "→" => Some("->"),
        "←" => Some("<-"),
        "↔" => Some("<->"),
        "⇒" => Some("=>"),
        "⇐" => Some("Leftarrow"),
        "⇔" => Some("<=>"),
        "↑" => Some("uparrow"),
        "↓" => Some("downarrow"),
        "↕" => Some("updownarrow"),
        "⇑" => Some("Uparrow"),
        "⇓" => Some("Downarrow"),
        "⇕" => Some("Updownarrow"),
        "↦" => Some("mapsto"),
        "↗" => Some("nearrow"),
        "↘" => Some("searrow"),
        "↙" => Some("swarrow"),
        "↖" => Some("nwarrow"),
        "↩" => Some("hookleftarrow"),
        "↪" => Some("hookrightarrow"),
        "⇀" => Some("rightharpoonup"),
        "⇁" => Some("rightharpoondown"),
        "↼" => Some("leftharpoonup"),
        "↽" => Some("leftharpoondown"),
        "⟶" => Some("longrightarrow"),
        "⟵" => Some("longleftarrow"),
        "⟷" => Some("longleftrightarrow"),
        "⟹" => Some("Longrightarrow"),
        "⟸" => Some("Longleftarrow"),
        "⟺" => Some("Longleftrightarrow"),

        // Calculus, geometry & misc
        "∞" => Some("inf"),
        "∂" => Some("partial"),
        "∇" => Some("nabla"),
        "ℵ" => Some("aleph"),
        "ℏ" => Some("hbar"),
        "ℓ" => Some("ell"),
        "℘" => Some("wp"),
        "ℜ" => Some("Re"),
        "ℑ" => Some("Im"),
        "∠" => Some("angle"),
        "∡" => Some("measuredangle"),
        "∢" => Some("sphericalangle"),
        "◁" => Some("triangleleft"),
        "▷" => Some("triangleright"),
        "□" => Some("square"),
        "◊" => Some("lozenge"),
        "°" => Some("degree"),
        "′" => Some("prime"),
        "″" => Some("dprime"),
        "‴" => Some("tprime"),
        "⋯" => Some("cdots"),
        "…" => Some("ldots"),
        "⋮" => Some("vdots"),
        "⋱" => Some("ddots"),
        "⟨" => Some("langle"),
        "⟩" => Some("rangle"),
        "⌊" => Some("lfloor"),
        "⌋" => Some("rfloor"),
        "⌈" => Some("lceil"),
        "⌉" => Some("rceil"),
        "‖" => Some("dvert"),
        "♭" => Some("flat"),
        "♮" => Some("natural"),
        "♯" => Some("sharp"),
        "♣" => Some("clubsuit"),
        "♢" => Some("diamondsuit"),
        "♡" => Some("heartsuit"),
        "♠" => Some("spadesuit"),
        "✓" => Some("checkmark"),
        "Å" => Some("angstrom"),
        "℃" => Some("celsius"),
        "℉" => Some("fahrenheit"),
        "{" => Some("lbrace"),
        "}" => Some("rbrace"),
        _ => None,
    }
}

/// Map a [`ColorRef`] to a canonical Hancom EqEdit color name when it matches a preset,
/// or `#RRGGBB` otherwise.
pub(crate) fn color_to_eqedit_spec(color: ColorRef) -> String {
    match (color.r, color.g, color.b) {
        (0, 0, 0) => "BLACK".to_string(),
        (255, 255, 255) => "WHITE".to_string(),
        (220, 38, 38) | (255, 0, 0) => "RED".to_string(),
        (22, 163, 74) | (0, 128, 0) => "GREEN".to_string(),
        (37, 99, 235) | (0, 0, 255) => "BLUE".to_string(),
        (234, 179, 8) | (255, 255, 0) => "YELLOW".to_string(),
        (6, 182, 212) | (0, 255, 255) => "CYAN".to_string(),
        (217, 70, 239) | (255, 0, 255) => "MAGENTA".to_string(),
        (249, 115, 22) | (255, 165, 0) => "ORANGE".to_string(),
        (147, 51, 234) | (128, 0, 128) => "PURPLE".to_string(),
        (107, 114, 128) | (128, 128, 128) => "GRAY".to_string(),
        (192, 192, 192) => "SILVER".to_string(),
        (146, 64, 14) | (165, 42, 42) => "BROWN".to_string(),
        (236, 72, 153) => "PINK".to_string(),
        (30, 58, 138) | (0, 0, 128) => "NAVY".to_string(),
        (13, 148, 136) | (0, 128, 128) => "TEAL".to_string(),
        (127, 29, 29) => "MAROON".to_string(),
        (101, 163, 13) => "OLIVE".to_string(),
        _ => color.to_css_hex(),
    }
}

/// Map a [`ColorRef`] to a canonical LaTeX `xcolor` specification.
pub(crate) fn color_to_latex_spec(color: ColorRef) -> (Option<&'static str>, String) {
    match (color.r, color.g, color.b) {
        (0, 0, 0) => (Some("black"), "black".to_string()),
        (255, 255, 255) => (Some("white"), "white".to_string()),
        (220, 38, 38) | (255, 0, 0) => (Some("red"), "red".to_string()),
        (22, 163, 74) | (0, 128, 0) => (Some("green"), "green".to_string()),
        (37, 99, 235) | (0, 0, 255) => (Some("blue"), "blue".to_string()),
        (234, 179, 8) | (255, 255, 0) => (Some("yellow"), "yellow".to_string()),
        (6, 182, 212) | (0, 255, 255) => (Some("cyan"), "cyan".to_string()),
        (217, 70, 239) | (255, 0, 255) => (Some("magenta"), "magenta".to_string()),
        (249, 115, 22) | (255, 165, 0) => (Some("orange"), "orange".to_string()),
        (147, 51, 234) | (128, 0, 128) => (Some("purple"), "purple".to_string()),
        (107, 114, 128) | (128, 128, 128) => (Some("gray"), "gray".to_string()),
        (146, 64, 14) | (165, 42, 42) => (Some("brown"), "brown".to_string()),
        (236, 72, 153) => (Some("pink"), "pink".to_string()),
        (13, 148, 136) | (0, 128, 128) => (Some("teal"), "teal".to_string()),
        (101, 163, 13) => (Some("olive"), "olive".to_string()),
        _ => (
            None,
            format!("{:02X}{:02X}{:02X}", color.r, color.g, color.b),
        ),
    }
}

/// Format a Roman function name if `node` represents a standard upright function.
pub(crate) fn extract_roman_function(node: &EqNode) -> Option<&'static str> {
    match node {
        EqNode::Symbol(s) => match s.as_str() {
            "lim" => Some("lim"),
            "Lim" => Some("Lim"),
            "lim sup" => Some("lim sup"),
            "lim inf" => Some("lim inf"),
            _ => None,
        },
        EqNode::Styled {
            style: EqFontStyle::Roman,
            body,
        } => {
            if let EqNode::Symbol(s) = body.as_ref() {
                match s.as_str() {
                    "sin" => Some("sin"),
                    "cos" => Some("cos"),
                    "tan" => Some("tan"),
                    "cot" => Some("cot"),
                    "sec" => Some("sec"),
                    "csc" => Some("csc"),
                    "arcsin" => Some("arcsin"),
                    "arccos" => Some("arccos"),
                    "arctan" => Some("arctan"),
                    "sinh" => Some("sinh"),
                    "cosh" => Some("cosh"),
                    "tanh" => Some("tanh"),
                    "coth" => Some("coth"),
                    "log" => Some("log"),
                    "ln" => Some("ln"),
                    "lg" => Some("lg"),
                    "exp" => Some("exp"),
                    "det" => Some("det"),
                    "dim" => Some("dim"),
                    "gcd" => Some("gcd"),
                    "lcm" => Some("lcm"),
                    "hom" => Some("hom"),
                    "ker" => Some("ker"),
                    "arg" => Some("arg"),
                    "max" => Some("max"),
                    "min" => Some("min"),
                    "sup" => Some("sup"),
                    "mod" => Some("mod"),
                    "lim" => Some("lim"),
                    "Lim" => Some("Lim"),
                    "lim sup" => Some("lim sup"),
                    "lim inf" => Some("lim inf"),
                    "Pr" => Some("Pr"),
                    _ => None,
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

fn eqedit_needs_braces(node: &EqNode) -> bool {
    match node {
        EqNode::Symbol(s) => {
            s.is_empty()
                || s.contains(' ')
                || unicode_to_eqedit_keyword(s).is_some_and(|kw| kw.contains(' '))
        }
        EqNode::Text(_) => false,
        _ => true,
    }
}

fn wrap_eqedit_arg(node: &EqNode) -> String {
    let rendered = ast_to_eqedit(node);
    if eqedit_needs_braces(node) {
        format!("{{{rendered}}}")
    } else {
        rendered
    }
}

fn eqedit_delim(d: &str) -> String {
    match d {
        "{" | "\\{" | "lbrace" => "{".to_string(),
        "}" | "\\}" | "rbrace" => "}".to_string(),
        "‖" | "||" | "dvert" | "\\|" => "||".to_string(),
        "⟨" | "langle" => "langle".to_string(),
        "⟩" | "rangle" => "rangle".to_string(),
        "⌊" | "lfloor" => "lfloor".to_string(),
        "⌋" | "rfloor" => "rfloor".to_string(),
        "⌈" | "lceil" => "lceil".to_string(),
        "⌉" | "rceil" => "rceil".to_string(),
        "|" | "vert" => "|".to_string(),
        "" => ".".to_string(),
        other => other.to_string(),
    }
}

fn format_col_aligns(col_aligns: &[MatrixColAlign]) -> String {
    col_aligns
        .iter()
        .map(|a| match a {
            MatrixColAlign::Left => 'l',
            MatrixColAlign::Center => 'c',
            MatrixColAlign::Right => 'r',
        })
        .collect()
}

/// Serialize an [`EqNode`] AST into clean, canonical Hancom Equation Script v6.0.
pub fn ast_to_eqedit(node: &EqNode) -> String {
    match node {
        EqNode::Symbol(s) => {
            if let Some(kw) = unicode_to_eqedit_keyword(s) {
                kw.to_string()
            } else if s == "lim sup" {
                "limsup".to_string()
            } else if s == "lim inf" {
                "liminf".to_string()
            } else {
                s.clone()
            }
        }
        EqNode::Text(t) => {
            let escaped = t.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\"")
        }
        EqNode::Space { em } => {
            let v = *em;
            if v < 0.0 {
                "NEGSPACE".to_string()
            } else if (v - 2.0).abs() < 0.25 {
                "QQUAD".to_string()
            } else if (v - 1.0).abs() < 0.2 {
                "QUAD".to_string()
            } else if (v - 0.5).abs() < 0.1 {
                "ENSPACE".to_string()
            } else if (v - 0.167).abs() < 0.04 {
                "`".to_string()
            } else {
                "~".to_string()
            }
        }
        EqNode::Row(items) => {
            let parts: Vec<String> = items
                .iter()
                .map(ast_to_eqedit)
                .filter(|s| !s.is_empty())
                .collect();
            parts.join(" ")
        }
        EqNode::Frac(num, den) => {
            format!("{{{}}} OVER {{{}}}", ast_to_eqedit(num), ast_to_eqedit(den))
        }
        EqNode::Atop(num, den) => {
            format!("{{{}}} ATOP {{{}}}", ast_to_eqedit(num), ast_to_eqedit(den))
        }
        EqNode::Binom(top, bot) => {
            format!(
                "{{{}}} CHOOSE {{{}}}",
                ast_to_eqedit(top),
                ast_to_eqedit(bot)
            )
        }
        EqNode::Sqrt(body) => format!("SQRT {{{}}}", ast_to_eqedit(body)),
        EqNode::Root(deg, body) => {
            format!(
                "ROOT {{{}}} OF {{{}}}",
                ast_to_eqedit(deg),
                ast_to_eqedit(body)
            )
        }
        EqNode::SubSup { base, sub, sup } => {
            let mut out = wrap_eqedit_arg(base);
            if let Some(s) = sub {
                out.push('_');
                out.push_str(&format!("{{{}}}", ast_to_eqedit(s)));
            }
            if let Some(p) = sup {
                out.push('^');
                out.push_str(&format!("{{{}}}", ast_to_eqedit(p)));
            }
            out
        }
        EqNode::PreScript { base, lsub, lsup } => {
            let mut parts = Vec::new();
            if let Some(s) = lsub {
                parts.push(format!("LSUB {{{}}}", ast_to_eqedit(s)));
            }
            if let Some(p) = lsup {
                parts.push(format!("LSUP {{{}}}", ast_to_eqedit(p)));
            }
            parts.push(wrap_eqedit_arg(base));
            parts.join(" ")
        }
        EqNode::Limits { op, from, to } => {
            let mut parts = vec![ast_to_eqedit(op)];
            if let Some(f) = from {
                parts.push(format!("FROM {{{}}}", ast_to_eqedit(f)));
            }
            if let Some(t) = to {
                parts.push(format!("TO {{{}}}", ast_to_eqedit(t)));
            }
            parts.join(" ")
        }
        EqNode::Rel { op, over, under } => match (over, under) {
            (Some(ov), Some(un)) => format!(
                "REL {{{}}} {{{}}} {{{}}}",
                ast_to_eqedit(op),
                ast_to_eqedit(ov),
                ast_to_eqedit(un)
            ),
            (Some(ov), None) => format!(
                "BUILDREL {{{}}} {{{}}}",
                ast_to_eqedit(op),
                ast_to_eqedit(ov)
            ),
            (None, Some(un)) => format!(
                "UNDERSET {{{}}} {{{}}}",
                ast_to_eqedit(un),
                ast_to_eqedit(op)
            ),
            (None, None) => ast_to_eqedit(op),
        },
        EqNode::BraceAnnotation {
            over,
            body,
            annotation,
        } => {
            let kw = if *over { "OVERBRACE" } else { "UNDERBRACE" };
            match annotation {
                Some(ann) if *over => {
                    format!(
                        "{kw} {{{}}}^{{{}}}",
                        ast_to_eqedit(body),
                        ast_to_eqedit(ann)
                    )
                }
                Some(ann) => {
                    format!(
                        "{kw} {{{}}}_{{{}}}",
                        ast_to_eqedit(body),
                        ast_to_eqedit(ann)
                    )
                }
                None => format!("{kw} {{{}}}", ast_to_eqedit(body)),
            }
        }
        EqNode::ExtArrow { dir, over, under } => {
            let head = match dir {
                ExtArrowDir::Right => "XRIGHTARROW",
                ExtArrowDir::Left => "XLEFTARROW",
                ExtArrowDir::LeftRight => "XLEFTRIGHTARROW",
                ExtArrowDir::DoubleRight => "XARROW =>",
                ExtArrowDir::DoubleLeft => "XARROW <-",
                ExtArrowDir::DoubleLeftRight => "XARROW <=>",
            };
            let mut out = head.to_string();
            if let Some(un) = under {
                out.push_str(&format!(" [{}]", ast_to_eqedit(un)));
            }
            if let Some(ov) = over {
                out.push_str(&format!(" {{{}}}", ast_to_eqedit(ov)));
            } else {
                out.push_str(" {}");
            }
            out
        }
        EqNode::Delimited { left, right, body } => format!(
            "LEFT {} {} RIGHT {}",
            eqedit_delim(left),
            ast_to_eqedit(body),
            eqedit_delim(right)
        ),
        EqNode::Matrix {
            kind,
            rows,
            col_aligns,
            row_tags,
        } => {
            let kw = match kind {
                MatrixKind::Plain => "MATRIX",
                MatrixKind::Paren => "PMATRIX",
                MatrixKind::Bracket => "BMATRIX",
                MatrixKind::Brace => "CMATRIX",
                MatrixKind::Det => "DMATRIX",
                MatrixKind::Cases => "CASES",
                MatrixKind::EqAlign => "EQALIGN",
                MatrixKind::EqAlignNumbered => "EQALIGNN",
            };
            let align_part = if !col_aligns.is_empty() {
                format!(" [{}]", format_col_aligns(col_aligns))
            } else {
                String::new()
            };
            let mut rendered_rows = Vec::with_capacity(rows.len());
            for (r_idx, row) in rows.iter().enumerate() {
                let mut row_str = row
                    .iter()
                    .map(ast_to_eqedit)
                    .collect::<Vec<_>>()
                    .join(" & ");
                if let Some(Some(tag)) = row_tags.get(r_idx) {
                    if tag.is_empty() {
                        row_str.push_str(" NOTAG");
                    } else {
                        let inner = tag
                            .strip_prefix('(')
                            .and_then(|s| s.strip_suffix(')'))
                            .unwrap_or(tag);
                        row_str.push_str(&format!(" TAG {{{inner}}}"));
                    }
                }
                rendered_rows.push(row_str);
            }
            format!("{kw}{align_part} {{ {} }}", rendered_rows.join(" # "))
        }
        EqNode::Pile(items) => {
            let body = items
                .iter()
                .map(ast_to_eqedit)
                .collect::<Vec<_>>()
                .join(" # ");
            format!("PILE {{ {body} }}")
        }
        EqNode::AlignedPile { align, items } => {
            let kw = match align {
                PileAlign::Center => "PILE",
                PileAlign::Left => "LPILE",
                PileAlign::Right => "RPILE",
            };
            let body = items
                .iter()
                .map(ast_to_eqedit)
                .collect::<Vec<_>>()
                .join(" # ");
            format!("{kw} {{ {body} }}")
        }
        EqNode::LongDiv(divisor, dividend) => format!(
            "LONGDIV {{{}}} {{{}}}",
            ast_to_eqedit(divisor),
            ast_to_eqedit(dividend)
        ),
        EqNode::Ladder { synthetic, rows } => {
            let kw = if *synthetic { "SLADDER" } else { "LADDER" };
            let rendered_rows: Vec<String> = rows
                .iter()
                .map(|r| r.iter().map(ast_to_eqedit).collect::<Vec<_>>().join(" & "))
                .collect();
            format!("{kw} {{ {} }}", rendered_rows.join(" # "))
        }
        EqNode::Benzene {
            style,
            substituents,
        } => {
            let mut entries = Vec::new();
            if *style == BenzeneStyle::Circle {
                entries.push("CIRCLE".to_string());
            }
            for (idx, sub) in substituents {
                entries.push(format!("{idx} = {}", ast_to_eqedit(sub)));
            }
            format!("BENZENE {{ {} }}", entries.join(" # "))
        }
        EqNode::ChemRing {
            sides,
            style,
            substituents,
        } => {
            let mut entries = vec![sides.to_string()];
            match style {
                ChemRingStyle::Plain => {}
                ChemRingStyle::AlternatingBonds => entries.push("AROMATIC".to_string()),
                ChemRingStyle::Circle => entries.push("CIRCLE".to_string()),
            }
            for (idx, sub) in substituents {
                entries.push(format!("{idx} = {}", ast_to_eqedit(sub)));
            }
            format!("RING {{ {} }}", entries.join(" # "))
        }
        EqNode::Decorated { kind, body } => match kind {
            EqDecoration::Prime => format!("{}'", wrap_eqedit_arg(body)),
            EqDecoration::Dprime => format!("{}''", wrap_eqedit_arg(body)),
            EqDecoration::Tprime => format!("{}'''", wrap_eqedit_arg(body)),
            _ => {
                let kw = match kind {
                    EqDecoration::Hat => "HAT",
                    EqDecoration::Bar => "BAR",
                    EqDecoration::Vec => "VEC",
                    EqDecoration::Tilde => "TILDE",
                    EqDecoration::Dot => "DOT",
                    EqDecoration::Ddot => "DDOT",
                    EqDecoration::Under => "UNDER",
                    EqDecoration::Underline => "UNDERLINE",
                    EqDecoration::Overline => "OVERLINE",
                    EqDecoration::Box => "BOX",
                    EqDecoration::Check => "CHECK",
                    EqDecoration::Acute => "ACUTE",
                    EqDecoration::Grave => "GRAVE",
                    EqDecoration::Breve => "BREVE",
                    EqDecoration::Arch => "ARCH",
                    EqDecoration::Dyad => "DYAD",
                    EqDecoration::Cancel => "CANCEL",
                    EqDecoration::Prime | EqDecoration::Dprime | EqDecoration::Tprime => {
                        unreachable!()
                    }
                };
                format!("{kw} {{{}}}", ast_to_eqedit(body))
            }
        },
        EqNode::Styled { style, body } => {
            if let Some(func) = extract_roman_function(node) {
                return match func {
                    "lim sup" => "limsup".to_string(),
                    "lim inf" => "liminf".to_string(),
                    other => other.to_string(),
                };
            }
            let kw = match style {
                EqFontStyle::Default => return ast_to_eqedit(body),
                EqFontStyle::Bold => "BOLD",
                EqFontStyle::Roman => "RM",
                EqFontStyle::Italic => "IT",
                EqFontStyle::SansSerif => "SF",
                EqFontStyle::Monospace => "TT",
                EqFontStyle::Calligraphic => "CAL",
                EqFontStyle::Fraktur => "FRAK",
                EqFontStyle::Blackboard => "BB",
            };
            format!("{kw} {{{}}}", ast_to_eqedit(body))
        }
        EqNode::Colored { color, body } => {
            let spec = color_to_eqedit_spec(*color);
            format!("COLOR {{{spec}}} {{{}}}", ast_to_eqedit(body))
        }
        EqNode::Scaled { scale, body } => {
            let pct = (*scale * 100.0).round() as i64;
            format!("SCALE {{{pct}}} {{{}}}", ast_to_eqedit(body))
        }
        EqNode::Phantom { kind, body } => {
            let kw = match kind {
                PhantomKind::Full => "PHANTOM",
                PhantomKind::Horizontal => "HPHANTOM",
                PhantomKind::Vertical => "VPHANTOM",
            };
            format!("{kw} {{{}}}", ast_to_eqedit(body))
        }
    }
}
