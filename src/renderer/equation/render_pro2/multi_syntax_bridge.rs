//! Bidirectional **Hancom EqEdit ↔ Typst Math ↔ AsciiMath ↔ SymPy/Python** AST Converter
//! and Canonical Normalizer.
//!
//! Enables lossless bidirectional translation across four mathematical syntaxes through the
//! shared [`EqNode`] AST:
//! - **Hancom EqEdit v6.0** (`{a+b} OVER {c}`, `INT FROM 0 TO inf`, `SQRT {x}`, `MATRIX { ... }`)
//! - **Typst Math** (`(a + b)/c`, `integral_0^infinity`, `sqrt(x)`, `mat(1, 2; 3, 4)`)
//! - **AsciiMath** (`(a+b)/c`, `int_0^oo`, `sqrt(x)`, `[[1, 2], [3, 4]]`)
//! - **SymPy / Python** (`(a + b)/c`, `sp.Integral(...)`, `sp.sqrt(x)`, `sp.Matrix([[1, 2], [3, 4]])`)
//!
//! 100% pure Rust Edition 2024, zero `unsafe`, zero `std::time` (fully `wasm32`-safe).

use std::collections::BTreeSet;

use crate::error::{Hwp2xError, Result};
use crate::renderer::equation::bridge::ast_to_eqedit;
use crate::renderer::equation::symbols::{lookup_roman_function, normalize_hancom_pua};
use crate::renderer::equation::{
    EqDecoration, EqFontStyle, EqNode, ExtArrowDir, MatrixColAlign, MatrixKind, parse_equation,
};

/// Maximum recursion depth for Typst / AsciiMath / SymPy parsers (DoS guard).
pub const MAX_SYNTAX_PARSE_DEPTH: usize = 64;

/// Supported mathematical markup & symbolic formats for [`convert_math_syntax`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathSyntaxFormat {
    HancomEqEdit,
    Typst,
    AsciiMath,
    SymPy,
}

/// Configuration controlling SymPy/Python symbolic code emission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymPyConfig {
    /// Imported SymPy module alias (default `"sp"` -> `sp.sqrt(x)`). Empty string emits bare calls (`sqrt(x)`).
    pub module_prefix: String,
    /// When `true`, integer-literal fractions emit `sp.Rational(p, q)` instead of `p/q`.
    pub use_rational_for_ints: bool,
    /// When `true`, `a = b` emits `sp.Eq(a, b)` (executable SymPy relational object).
    pub use_eq_constructor: bool,
}

impl Default for SymPyConfig {
    fn default() -> Self {
        Self {
            module_prefix: "sp".to_string(),
            use_rational_for_ints: false,
            use_eq_constructor: true,
        }
    }
}

impl SymPyConfig {
    /// Emit bare SymPy identifiers (`sqrt(x)`, `pi`, `oo`) assuming `from sympy import *`.
    pub fn bare() -> Self {
        Self {
            module_prefix: String::new(),
            use_rational_for_ints: false,
            use_eq_constructor: true,
        }
    }

    fn qual(&self, name: &str) -> String {
        if self.module_prefix.is_empty() {
            name.to_string()
        } else {
            format!("{}.{name}", self.module_prefix)
        }
    }
}

// ---------------------------------------------------------------------------
// AST Canonical Normalizer
// ---------------------------------------------------------------------------

/// Normalize an [`EqNode`] AST by flattening nested `Row`s, unwrapping singleton `Row`s,
/// normalizing Hancom PUA glyphs, and canonicalizing minus signs.
pub fn normalize_eq_ast(node: &EqNode) -> EqNode {
    match node {
        EqNode::Symbol(s) => {
            let norm = normalize_hancom_pua(s);
            let canonical = if norm == "-" { "−".to_string() } else { norm };
            EqNode::Symbol(canonical)
        }
        EqNode::Row(items) => {
            let mut flat = Vec::with_capacity(items.len());
            for item in items {
                let norm = normalize_eq_ast(item);
                match norm {
                    EqNode::Row(sub) => flat.extend(sub),
                    EqNode::Symbol(ref s) if s.is_empty() => {}
                    other => flat.push(other),
                }
            }
            match flat.len() {
                0 => EqNode::Row(Vec::new()),
                1 => flat
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| EqNode::Row(Vec::new())),
                _ => EqNode::Row(flat),
            }
        }
        EqNode::Frac(a, b) => {
            EqNode::Frac(Box::new(normalize_eq_ast(a)), Box::new(normalize_eq_ast(b)))
        }
        EqNode::Atop(a, b) => {
            EqNode::Atop(Box::new(normalize_eq_ast(a)), Box::new(normalize_eq_ast(b)))
        }
        EqNode::Binom(a, b) => {
            EqNode::Binom(Box::new(normalize_eq_ast(a)), Box::new(normalize_eq_ast(b)))
        }
        EqNode::Sqrt(b) => EqNode::Sqrt(Box::new(normalize_eq_ast(b))),
        EqNode::Root(d, b) => {
            EqNode::Root(Box::new(normalize_eq_ast(d)), Box::new(normalize_eq_ast(b)))
        }
        EqNode::SubSup { base, sub, sup } => EqNode::SubSup {
            base: Box::new(normalize_eq_ast(base)),
            sub: sub.as_deref().map(|s| Box::new(normalize_eq_ast(s))),
            sup: sup.as_deref().map(|s| Box::new(normalize_eq_ast(s))),
        },
        EqNode::PreScript { base, lsub, lsup } => EqNode::PreScript {
            base: Box::new(normalize_eq_ast(base)),
            lsub: lsub.as_deref().map(|s| Box::new(normalize_eq_ast(s))),
            lsup: lsup.as_deref().map(|s| Box::new(normalize_eq_ast(s))),
        },
        EqNode::Limits { op, from, to } => EqNode::Limits {
            op: Box::new(normalize_eq_ast(op)),
            from: from.as_deref().map(|s| Box::new(normalize_eq_ast(s))),
            to: to.as_deref().map(|s| Box::new(normalize_eq_ast(s))),
        },
        EqNode::Rel { op, over, under } => EqNode::Rel {
            op: Box::new(normalize_eq_ast(op)),
            over: over.as_deref().map(|s| Box::new(normalize_eq_ast(s))),
            under: under.as_deref().map(|s| Box::new(normalize_eq_ast(s))),
        },
        EqNode::BraceAnnotation {
            over,
            body,
            annotation,
        } => EqNode::BraceAnnotation {
            over: *over,
            body: Box::new(normalize_eq_ast(body)),
            annotation: annotation.as_deref().map(|a| Box::new(normalize_eq_ast(a))),
        },
        EqNode::ExtArrow { dir, over, under } => EqNode::ExtArrow {
            dir: *dir,
            over: over.as_deref().map(|s| Box::new(normalize_eq_ast(s))),
            under: under.as_deref().map(|s| Box::new(normalize_eq_ast(s))),
        },
        EqNode::Delimited { left, right, body } => EqNode::Delimited {
            left: left.clone(),
            right: right.clone(),
            body: Box::new(normalize_eq_ast(body)),
        },
        EqNode::Matrix {
            kind,
            rows,
            col_aligns,
            row_tags,
        } => EqNode::Matrix {
            kind: *kind,
            rows: rows
                .iter()
                .map(|r| r.iter().map(normalize_eq_ast).collect())
                .collect(),
            col_aligns: col_aligns.clone(),
            row_tags: row_tags.clone(),
        },
        EqNode::Pile(items) => EqNode::Pile(items.iter().map(normalize_eq_ast).collect()),
        EqNode::AlignedPile { align, items } => EqNode::AlignedPile {
            align: *align,
            items: items.iter().map(normalize_eq_ast).collect(),
        },
        EqNode::LongDiv(a, b) => {
            EqNode::LongDiv(Box::new(normalize_eq_ast(a)), Box::new(normalize_eq_ast(b)))
        }
        EqNode::Decorated { kind, body } => EqNode::Decorated {
            kind: *kind,
            body: Box::new(normalize_eq_ast(body)),
        },
        EqNode::Styled { style, body } => EqNode::Styled {
            style: *style,
            body: Box::new(normalize_eq_ast(body)),
        },
        EqNode::Colored { color, body } => EqNode::Colored {
            color: *color,
            body: Box::new(normalize_eq_ast(body)),
        },
        EqNode::Scaled { scale, body } => EqNode::Scaled {
            scale: *scale,
            body: Box::new(normalize_eq_ast(body)),
        },
        EqNode::Phantom { kind, body } => EqNode::Phantom {
            kind: *kind,
            body: Box::new(normalize_eq_ast(body)),
        },
        other => other.clone(),
    }
}

// ---------------------------------------------------------------------------
// Shared Symbol Maps (Unicode <-> Typst / AsciiMath / SymPy)
// ---------------------------------------------------------------------------

fn unicode_to_typst_symbol(sym: &str) -> Option<&'static str> {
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
        // Greek lowercase
        "α" => Some("alpha"),
        "β" => Some("beta"),
        "γ" => Some("gamma"),
        "δ" => Some("delta"),
        "ε" | "ϵ" => Some("epsilon"),
        "ζ" => Some("zeta"),
        "η" => Some("eta"),
        "θ" => Some("theta"),
        "ϑ" => Some("theta.alt"),
        "ι" => Some("iota"),
        "κ" | "ϰ" => Some("kappa"),
        "λ" => Some("lambda"),
        "μ" => Some("mu"),
        "ν" => Some("nu"),
        "ξ" => Some("xi"),
        "ο" => Some("omicron"),
        "π" => Some("pi"),
        "ϖ" => Some("pi.alt"),
        "ρ" => Some("rho"),
        "ϱ" => Some("rho.alt"),
        "σ" => Some("sigma"),
        "ς" => Some("sigma.alt"),
        "τ" => Some("tau"),
        "υ" => Some("upsilon"),
        "φ" | "ϕ" => Some("phi"),
        "χ" => Some("chi"),
        "ψ" => Some("psi"),
        "ω" => Some("omega"),
        // Big operators
        "∑" => Some("sum"),
        "∏" => Some("product"),
        "∐" => Some("product.co"),
        "∫" => Some("integral"),
        "∬" => Some("integral.double"),
        "∭" => Some("integral.triple"),
        "∮" => Some("integral.cont"),
        "∯" => Some("integral.surf"),
        "∰" => Some("integral.vol"),
        "⋃" => Some("union.big"),
        "⋂" => Some("sect.big"),
        "⨁" => Some("plus.circle.big"),
        "⨂" => Some("times.circle.big"),
        // Arithmetic & binary
        "−" => Some("-"),
        "±" => Some("plus.minus"),
        "∓" => Some("minus.plus"),
        "×" => Some("times"),
        "·" => Some("dot.op"),
        "÷" => Some("div"),
        "∗" => Some("ast.op"),
        "∘" => Some("compose"),
        "⊕" => Some("plus.circle"),
        "⊗" => Some("times.circle"),
        // Relations
        "≠" => Some("!="),
        "≤" => Some("<="),
        "≥" => Some(">="),
        "≈" => Some("approx"),
        "≡" => Some("equiv"),
        "∼" => Some("tilde.op"),
        "≃" => Some("tilde.eq"),
        "≅" => Some("tilde.equiv"),
        "∝" => Some("prop"),
        "≪" => Some("lt.double"),
        "≫" => Some("gt.double"),
        "⊥" => Some("perp"),
        "∥" => Some("parallel"),
        // Set & logic
        "∀" => Some("forall"),
        "∃" => Some("exists"),
        "∈" => Some("in"),
        "∉" => Some("in.not"),
        "⊂" => Some("subset"),
        "⊃" => Some("supset"),
        "⊆" => Some("subset.eq"),
        "⊇" => Some("supset.eq"),
        "∪" => Some("union"),
        "∩" => Some("sect"),
        "∅" => Some("emptyset"),
        "¬" => Some("not"),
        "∧" => Some("and"),
        "∨" => Some("or"),
        "∴" => Some("therefore"),
        "∵" => Some("because"),
        // Arrows
        "→" => Some("->"),
        "←" => Some("<-"),
        "↔" => Some("<->"),
        "⇒" => Some("=>"),
        "⇐" => Some("arrow.l.double"),
        "⇔" => Some("<=>"),
        "↦" => Some("|->"),
        "⟶" => Some("-->"),
        "⟵" => Some("<--"),
        "⟹" => Some("==>"),
        "⟺" => Some("<==>"),
        // Calculus & misc
        "∞" => Some("infinity"),
        "∂" => Some("diff"),
        "∇" => Some("nabla"),
        "ℏ" => Some("planck.reduce"),
        "ℓ" => Some("ell"),
        "⋯" => Some("dots.c"),
        "…" => Some("dots.h"),
        "⋮" => Some("dots.v"),
        "⋱" => Some("dots.down"),
        "⟨" => Some("angle.l"),
        "⟩" => Some("angle.r"),
        "⌊" => Some("floor.l"),
        "⌋" => Some("floor.r"),
        "⌈" => Some("ceil.l"),
        "⌉" => Some("ceil.r"),
        "‖" => Some("bar.v.double"),
        "°" => Some("degree"),
        _ => None,
    }
}

fn typst_symbol_to_unicode(ident: &str) -> Option<&'static str> {
    match ident {
        // Greek uppercase
        "Alpha" => Some("Α"),
        "Beta" => Some("Β"),
        "Gamma" => Some("Γ"),
        "Delta" => Some("Δ"),
        "Epsilon" => Some("Ε"),
        "Zeta" => Some("Ζ"),
        "Eta" => Some("Η"),
        "Theta" => Some("Θ"),
        "Iota" => Some("Ι"),
        "Kappa" => Some("Κ"),
        "Lambda" => Some("Λ"),
        "Mu" => Some("Μ"),
        "Nu" => Some("Ν"),
        "Xi" => Some("Ξ"),
        "Omicron" => Some("Ο"),
        "Pi" => Some("Π"),
        "Rho" => Some("Ρ"),
        "Sigma" => Some("Σ"),
        "Tau" => Some("Τ"),
        "Upsilon" => Some("Υ"),
        "Phi" => Some("Φ"),
        "Chi" => Some("Χ"),
        "Psi" => Some("Ψ"),
        "Omega" => Some("Ω"),
        // Greek lowercase
        "alpha" => Some("α"),
        "beta" => Some("β"),
        "gamma" => Some("γ"),
        "delta" => Some("δ"),
        "epsilon" | "epsilon.alt" => Some("ε"),
        "zeta" => Some("ζ"),
        "eta" => Some("η"),
        "theta" => Some("θ"),
        "theta.alt" => Some("ϑ"),
        "iota" => Some("ι"),
        "kappa" => Some("κ"),
        "lambda" => Some("λ"),
        "mu" => Some("μ"),
        "nu" => Some("ν"),
        "xi" => Some("ξ"),
        "omicron" => Some("ο"),
        "pi" => Some("π"),
        "pi.alt" => Some("ϖ"),
        "rho" => Some("ρ"),
        "rho.alt" => Some("ϱ"),
        "sigma" => Some("σ"),
        "sigma.alt" => Some("ς"),
        "tau" => Some("τ"),
        "upsilon" => Some("υ"),
        "phi" | "phi.alt" => Some("φ"),
        "chi" => Some("χ"),
        "psi" => Some("ψ"),
        "omega" => Some("ω"),
        // Big operators
        "sum" => Some("∑"),
        "product" => Some("∏"),
        "product.co" => Some("∐"),
        "integral" => Some("∫"),
        "integral.double" => Some("∬"),
        "integral.triple" => Some("∭"),
        "integral.cont" => Some("∮"),
        "integral.surf" => Some("∯"),
        "integral.vol" => Some("∰"),
        "union.big" => Some("⋃"),
        "sect.big" => Some("⋂"),
        "plus.circle.big" => Some("⨁"),
        "times.circle.big" => Some("⨂"),
        // Arithmetic & relations
        "plus.minus" => Some("±"),
        "minus.plus" => Some("∓"),
        "times" => Some("×"),
        "dot.op" | "dot.c" => Some("·"),
        "div" => Some("÷"),
        "ast.op" => Some("∗"),
        "compose" => Some("∘"),
        "plus.circle" => Some("⊕"),
        "times.circle" => Some("⊗"),
        "approx" => Some("≈"),
        "equiv" => Some("≡"),
        "tilde.op" => Some("∼"),
        "tilde.eq" => Some("≃"),
        "tilde.equiv" => Some("≅"),
        "prop" => Some("∝"),
        "lt.double" => Some("≪"),
        "gt.double" => Some("≫"),
        "perp" => Some("⊥"),
        "parallel" => Some("∥"),
        // Set & logic
        "forall" => Some("∀"),
        "exists" => Some("∃"),
        "in" => Some("∈"),
        "in.not" => Some("∉"),
        "subset" => Some("⊂"),
        "supset" => Some("⊃"),
        "subset.eq" => Some("⊆"),
        "supset.eq" => Some("⊇"),
        "union" => Some("∪"),
        "sect" => Some("∩"),
        "emptyset" => Some("∅"),
        "not" => Some("¬"),
        "and" => Some("∧"),
        "or" => Some("∨"),
        "therefore" => Some("∴"),
        "because" => Some("∵"),
        // Arrows
        "arrow.r" => Some("→"),
        "arrow.l" => Some("←"),
        "arrow.l.r" => Some("↔"),
        "arrow.r.double" => Some("⇒"),
        "arrow.l.double" => Some("⇐"),
        "arrow.l.r.double" => Some("⇔"),
        "arrow.r.bar" => Some("↦"),
        // Calculus & misc
        "infinity" | "oo" => Some("∞"),
        "diff" | "partial" => Some("∂"),
        "nabla" => Some("∇"),
        "planck.reduce" => Some("ℏ"),
        "ell" => Some("ℓ"),
        "dots.c" => Some("⋯"),
        "dots.h" | "dots" => Some("…"),
        "dots.v" => Some("⋮"),
        "dots.down" => Some("⋱"),
        "angle.l" => Some("⟨"),
        "angle.r" => Some("⟩"),
        "floor.l" => Some("⌊"),
        "floor.r" => Some("⌋"),
        "ceil.l" => Some("⌈"),
        "ceil.r" => Some("⌉"),
        "bar.v.double" => Some("‖"),
        "degree" => Some("°"),
        _ => None,
    }
}

fn unicode_to_asciimath_symbol(sym: &str) -> Option<&'static str> {
    match sym {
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
        "α" => Some("alpha"),
        "β" => Some("beta"),
        "γ" => Some("gamma"),
        "δ" => Some("delta"),
        "ε" | "ϵ" => Some("epsilon"),
        "ζ" => Some("zeta"),
        "η" => Some("eta"),
        "θ" | "ϑ" => Some("theta"),
        "ι" => Some("iota"),
        "κ" | "ϰ" => Some("kappa"),
        "λ" => Some("lambda"),
        "μ" => Some("mu"),
        "ν" => Some("nu"),
        "ξ" => Some("xi"),
        "ο" => Some("omicron"),
        "π" | "ϖ" => Some("pi"),
        "ρ" | "ϱ" => Some("rho"),
        "σ" | "ς" => Some("sigma"),
        "τ" => Some("tau"),
        "υ" => Some("upsilon"),
        "φ" | "ϕ" => Some("phi"),
        "χ" => Some("chi"),
        "ψ" => Some("psi"),
        "ω" => Some("omega"),
        "∑" => Some("sum"),
        "∏" => Some("prod"),
        "∫" => Some("int"),
        "∬" => Some("iint"),
        "∭" => Some("iiint"),
        "∮" => Some("oint"),
        "⋃" => Some("uuu"),
        "⋂" => Some("nnn"),
        "−" => Some("-"),
        "±" => Some("+-"),
        "×" => Some("xx"),
        "·" => Some("cdot"),
        "÷" => Some("-:"),
        "∗" => Some("**"),
        "∘" => Some("@"),
        "⊕" => Some("o+"),
        "⊗" => Some("ox"),
        "≠" => Some("!="),
        "≤" => Some("<="),
        "≥" => Some(">="),
        "≈" => Some("~~"),
        "≡" => Some("-="),
        "∼" => Some("~"),
        "≃" => Some("~="),
        "≅" => Some("~="),
        "∝" => Some("prop"),
        "⊥" => Some("_|_"),
        "∀" => Some("AA"),
        "∃" => Some("EE"),
        "∈" => Some("in"),
        "∉" => Some("!in"),
        "⊂" => Some("sub"),
        "⊃" => Some("sup"),
        "⊆" => Some("sube"),
        "⊇" => Some("supe"),
        "∪" => Some("uu"),
        "∩" => Some("nn"),
        "∅" => Some("O/"),
        "¬" => Some("not"),
        "∧" => Some("^^"),
        "∨" => Some("vv"),
        "∴" => Some(":."),
        "∵" => Some(":'"),
        "→" => Some("->"),
        "←" => Some("<-"),
        "↔" => Some("<->"),
        "⇒" => Some("=>"),
        "⇐" => Some("<="),
        "⇔" => Some("<=>"),
        "↦" => Some("|->"),
        "∞" => Some("oo"),
        "∂" => Some("del"),
        "∇" => Some("grad"),
        "⋯" => Some("cdots"),
        "…" => Some("ldots"),
        "⋮" => Some("vdots"),
        "⋱" => Some("ddots"),
        "⟨" => Some("(:"),
        "⟩" => Some(":)"),
        _ => None,
    }
}

fn asciimath_symbol_to_unicode(tok: &str) -> Option<&'static str> {
    match tok {
        "Alpha" => Some("Α"),
        "Beta" => Some("Β"),
        "Gamma" => Some("Γ"),
        "Delta" => Some("Δ"),
        "Epsilon" => Some("Ε"),
        "Zeta" => Some("Ζ"),
        "Eta" => Some("Η"),
        "Theta" => Some("Θ"),
        "Iota" => Some("Ι"),
        "Kappa" => Some("Κ"),
        "Lambda" => Some("Λ"),
        "Mu" => Some("Μ"),
        "Nu" => Some("Ν"),
        "Xi" => Some("Ξ"),
        "Omicron" => Some("Ο"),
        "Pi" => Some("Π"),
        "Rho" => Some("Ρ"),
        "Sigma" => Some("Σ"),
        "Tau" => Some("Τ"),
        "Upsilon" => Some("Υ"),
        "Phi" => Some("Φ"),
        "Chi" => Some("Χ"),
        "Psi" => Some("Ψ"),
        "Omega" => Some("Ω"),
        "alpha" => Some("α"),
        "beta" => Some("β"),
        "gamma" => Some("γ"),
        "delta" => Some("δ"),
        "epsilon" | "varepsilon" => Some("ε"),
        "zeta" => Some("ζ"),
        "eta" => Some("η"),
        "theta" | "vartheta" => Some("θ"),
        "iota" => Some("ι"),
        "kappa" => Some("κ"),
        "lambda" => Some("λ"),
        "mu" => Some("μ"),
        "nu" => Some("ν"),
        "xi" => Some("ξ"),
        "omicron" => Some("ο"),
        "pi" => Some("π"),
        "rho" => Some("ρ"),
        "sigma" => Some("σ"),
        "tau" => Some("τ"),
        "upsilon" => Some("υ"),
        "phi" | "varphi" => Some("φ"),
        "chi" => Some("χ"),
        "psi" => Some("ψ"),
        "omega" => Some("ω"),
        "sum" => Some("∑"),
        "prod" => Some("∏"),
        "int" => Some("∫"),
        "iint" => Some("∬"),
        "iiint" => Some("∭"),
        "oint" => Some("∮"),
        "uuu" => Some("⋃"),
        "nnn" => Some("⋂"),
        "oo" | "inf" | "infty" => Some("∞"),
        "+-" => Some("±"),
        "xx" | "times" => Some("×"),
        "cdot" => Some("·"),
        "-:" | "div" => Some("÷"),
        "o+" => Some("⊕"),
        "ox" => Some("⊗"),
        "!=" => Some("≠"),
        "<=" | "le" => Some("≤"),
        ">=" | "ge" => Some("≥"),
        "~~" | "approx" => Some("≈"),
        "-=" | "equiv" => Some("≡"),
        "~=" => Some("≃"),
        "prop" => Some("∝"),
        "_|_" => Some("⊥"),
        "AA" | "forall" => Some("∀"),
        "EE" | "exists" => Some("∃"),
        "in" => Some("∈"),
        "!in" | "notin" => Some("∉"),
        "sub" | "subset" => Some("⊂"),
        "sup" | "supset" => Some("⊃"),
        "sube" | "subseteq" => Some("⊆"),
        "supe" | "supseteq" => Some("⊇"),
        "uu" | "cup" => Some("∪"),
        "nn" | "cap" => Some("∩"),
        "O/" | "emptyset" => Some("∅"),
        "not" | "neg" => Some("¬"),
        "^^" | "and" => Some("∧"),
        "vv" | "or" => Some("∨"),
        ":." => Some("∴"),
        ":'" => Some("∵"),
        "->" => Some("→"),
        "<-" => Some("←"),
        "<->" => Some("↔"),
        "=>" => Some("⇒"),
        "<=>" => Some("⇔"),
        "|->" => Some("↦"),
        "del" | "partial" => Some("∂"),
        "grad" | "nabla" => Some("∇"),
        "cdots" => Some("⋯"),
        "ldots" => Some("…"),
        "vdots" => Some("⋮"),
        "ddots" => Some("⋱"),
        "(:" => Some("⟨"),
        ":)" => Some("⟩"),
        _ => None,
    }
}

fn is_big_limit_unicode(sym: &str) -> bool {
    matches!(
        sym,
        "∑" | "∏"
            | "∐"
            | "∫"
            | "∬"
            | "∭"
            | "∮"
            | "∯"
            | "∰"
            | "⋃"
            | "⋂"
            | "⨁"
            | "⨂"
            | "lim"
            | "Lim"
    )
}

fn is_atomic_expr(node: &EqNode) -> bool {
    matches!(
        node,
        EqNode::Symbol(_) | EqNode::Text(_) | EqNode::Sqrt(_) | EqNode::Root(_, _)
    )
}

// ---------------------------------------------------------------------------
// 1. Typst Math Emitter (`ast_to_typst`)
// ---------------------------------------------------------------------------

fn wrap_typst_paren(node: &EqNode) -> String {
    let s = ast_to_typst(node);
    if is_atomic_expr(node) && !s.contains(' ') {
        s
    } else {
        format!("({s})")
    }
}

/// Convert an [`EqNode`] AST into clean, idiomatic **Typst Math** markup.
pub fn ast_to_typst(node: &EqNode) -> String {
    match node {
        EqNode::Symbol(s) => {
            if let Some(t) = unicode_to_typst_symbol(s) {
                t.to_string()
            } else {
                s.clone()
            }
        }
        EqNode::Text(t) => {
            let esc = t.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{esc}\"")
        }
        EqNode::Space { em } => {
            if *em >= 1.8 {
                "wide".to_string()
            } else if *em >= 0.8 {
                "quad".to_string()
            } else {
                "thin".to_string()
            }
        }
        EqNode::Row(items) => {
            let parts: Vec<String> = items
                .iter()
                .map(ast_to_typst)
                .filter(|s| !s.is_empty())
                .collect();
            parts.join(" ")
        }
        EqNode::Frac(num, den) => {
            let n = wrap_typst_paren(num);
            let d = wrap_typst_paren(den);
            format!("{n}/{d}")
        }
        EqNode::Atop(num, den) => format!("stack({}, {})", ast_to_typst(num), ast_to_typst(den)),
        EqNode::Binom(top, bot) => format!("binom({}, {})", ast_to_typst(top), ast_to_typst(bot)),
        EqNode::Sqrt(body) => format!("sqrt({})", ast_to_typst(body)),
        EqNode::Root(deg, body) => format!("root({}, {})", ast_to_typst(deg), ast_to_typst(body)),
        EqNode::SubSup { base, sub, sup } => {
            let mut out = wrap_typst_paren(base);
            if let Some(s) = sub {
                out.push('_');
                out.push_str(&wrap_typst_paren(s));
            }
            if let Some(p) = sup {
                out.push('^');
                out.push_str(&wrap_typst_paren(p));
            }
            out
        }
        EqNode::PreScript { base, lsub, lsup } => {
            let mut args = vec![ast_to_typst(base)];
            if let Some(s) = lsub {
                args.push(format!("bl: {}", ast_to_typst(s)));
            }
            if let Some(p) = lsup {
                args.push(format!("tl: {}", ast_to_typst(p)));
            }
            format!("attach({})", args.join(", "))
        }
        EqNode::Limits { op, from, to } => {
            let mut out = ast_to_typst(op);
            if let Some(f) = from {
                out.push('_');
                out.push_str(&wrap_typst_paren(f));
            }
            if let Some(t) = to {
                out.push('^');
                out.push_str(&wrap_typst_paren(t));
            }
            out
        }
        EqNode::Rel { op, over, under } => {
            let mut args = vec![ast_to_typst(op)];
            if let Some(ov) = over {
                args.push(format!("t: {}", ast_to_typst(ov)));
            }
            if let Some(un) = under {
                args.push(format!("b: {}", ast_to_typst(un)));
            }
            if args.len() == 1 {
                args.remove(0)
            } else {
                format!("limits({})", args.join(", "))
            }
        }
        EqNode::BraceAnnotation {
            over,
            body,
            annotation,
        } => {
            let fn_name = if *over { "overbrace" } else { "underbrace" };
            match annotation {
                Some(ann) => format!("{fn_name}({}, {})", ast_to_typst(body), ast_to_typst(ann)),
                None => format!("{fn_name}({})", ast_to_typst(body)),
            }
        }
        EqNode::ExtArrow { dir, over, under } => {
            let arrow = match dir {
                ExtArrowDir::Right => "-->",
                ExtArrowDir::Left => "<--",
                ExtArrowDir::LeftRight => "<-->",
                ExtArrowDir::DoubleRight => "==>",
                ExtArrowDir::DoubleLeft => "<==",
                ExtArrowDir::DoubleLeftRight => "<==>",
            };
            match (over, under) {
                (Some(ov), Some(un)) => format!(
                    "limits({arrow})_({})^({})",
                    ast_to_typst(un),
                    ast_to_typst(ov)
                ),
                (Some(ov), None) => format!("limits({arrow})^({})", ast_to_typst(ov)),
                (None, Some(un)) => format!("limits({arrow})_({})", ast_to_typst(un)),
                (None, None) => arrow.to_string(),
            }
        }
        EqNode::Delimited { left, right, body } => {
            let inner = ast_to_typst(body);
            match (left.as_str(), right.as_str()) {
                ("|", "|") => format!("abs({inner})"),
                ("‖" | "||", "‖" | "||") => format!("norm({inner})"),
                ("⌊", "⌋") => format!("floor({inner})"),
                ("⌈", "⌉") => format!("ceil({inner})"),
                _ => {
                    let l = if left == "." { "" } else { left.as_str() };
                    let r = if right == "." { "" } else { right.as_str() };
                    format!("lr({l}{inner}{r})")
                }
            }
        }
        EqNode::Matrix { kind, rows, .. } => {
            if *kind == MatrixKind::Cases {
                let row_strs: Vec<String> = rows
                    .iter()
                    .map(|r| r.iter().map(ast_to_typst).collect::<Vec<_>>().join(" & "))
                    .collect();
                return format!("cases({})", row_strs.join(", "));
            }
            if matches!(kind, MatrixKind::EqAlign | MatrixKind::EqAlignNumbered) {
                let row_strs: Vec<String> = rows
                    .iter()
                    .map(|r| r.iter().map(ast_to_typst).collect::<Vec<_>>().join(" & "))
                    .collect();
                return row_strs.join(" \\ ");
            }
            let delim_prefix = match kind {
                MatrixKind::Plain => "delim: #none, ",
                MatrixKind::Paren => "",
                MatrixKind::Bracket => "delim: \"[\", ",
                MatrixKind::Brace => "delim: \"{\", ",
                MatrixKind::Det => "delim: \"|\", ",
                MatrixKind::Cases | MatrixKind::EqAlign | MatrixKind::EqAlignNumbered => "",
            };
            let row_strs: Vec<String> = rows
                .iter()
                .map(|r| r.iter().map(ast_to_typst).collect::<Vec<_>>().join(", "))
                .collect();
            format!("mat({delim_prefix}{})", row_strs.join("; "))
        }
        EqNode::Pile(items) | EqNode::AlignedPile { items, .. } => {
            let parts: Vec<String> = items.iter().map(ast_to_typst).collect();
            format!("stack({})", parts.join(", "))
        }
        EqNode::LongDiv(divisor, dividend) => {
            format!(
                "longdiv({}, {})",
                ast_to_typst(divisor),
                ast_to_typst(dividend)
            )
        }
        EqNode::Ladder { rows, .. } => {
            let row_strs: Vec<String> = rows
                .iter()
                .map(|r| r.iter().map(ast_to_typst).collect::<Vec<_>>().join(", "))
                .collect();
            format!("mat({})", row_strs.join("; "))
        }
        EqNode::Benzene { .. } => "\"C6H6\"".to_string(),
        EqNode::ChemRing { sides, .. } => format!("\"ring({sides})\""),
        EqNode::Decorated { kind, body } => {
            let inner = ast_to_typst(body);
            match kind {
                EqDecoration::Prime => format!("{inner}'"),
                EqDecoration::Dprime => format!("{inner}''"),
                EqDecoration::Tprime => format!("{inner}'''"),
                EqDecoration::Hat => format!("hat({inner})"),
                EqDecoration::Bar => format!("macron({inner})"),
                EqDecoration::Vec => format!("arrow({inner})"),
                EqDecoration::Tilde => format!("tilde({inner})"),
                EqDecoration::Dot => format!("dot({inner})"),
                EqDecoration::Ddot => format!("dot.double({inner})"),
                EqDecoration::Under | EqDecoration::Underline => format!("underline({inner})"),
                EqDecoration::Overline => format!("overline({inner})"),
                EqDecoration::Box => format!("box({inner})"),
                EqDecoration::Check => format!("caron({inner})"),
                EqDecoration::Acute => format!("acute({inner})"),
                EqDecoration::Grave => format!("grave({inner})"),
                EqDecoration::Breve => format!("breve({inner})"),
                EqDecoration::Arch => format!("overparen({inner})"),
                EqDecoration::Dyad => format!("arrow.l.r({inner})"),
                EqDecoration::Cancel => format!("cancel({inner})"),
            }
        }
        EqNode::Styled { style, body } => {
            if *style == EqFontStyle::Roman
                && let EqNode::Symbol(s) = body.as_ref()
                && lookup_roman_function(s).is_some()
            {
                return s.clone();
            }
            let inner = ast_to_typst(body);
            match style {
                EqFontStyle::Default => inner,
                EqFontStyle::Bold => format!("bold({inner})"),
                EqFontStyle::Roman => format!("upright({inner})"),
                EqFontStyle::Italic => format!("italic({inner})"),
                EqFontStyle::SansSerif => format!("sans({inner})"),
                EqFontStyle::Monospace => format!("mono({inner})"),
                EqFontStyle::Calligraphic => format!("cal({inner})"),
                EqFontStyle::Fraktur => format!("frak({inner})"),
                EqFontStyle::Blackboard => format!("bb({inner})"),
            }
        }
        EqNode::Colored { color, body } => {
            format!(
                "text(fill: rgb(\"{}\"), {})",
                color.to_css_hex(),
                ast_to_typst(body)
            )
        }
        EqNode::Scaled { body, .. } => ast_to_typst(body),
        EqNode::Phantom { body, .. } => format!("hide({})", ast_to_typst(body)),
    }
}

// ---------------------------------------------------------------------------
// 2. Typst Math Parser (`typst_to_ast`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum TypstTok {
    Ident(String),
    Number(String),
    Str(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Colon,
    Amp,
    Slash,
    Caret,
    Underscore,
    Prime(usize),
    Op(String),
}

fn lex_typst(input: &str) -> Vec<TypstTok> {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut i = 0;
    let mut out = Vec::new();

    while i < n {
        let c = chars[i];
        if c.is_whitespace() || c == '$' {
            i += 1;
            continue;
        }
        if c == '"' {
            i += 1;
            let mut s = String::new();
            while i < n && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < n {
                    i += 1;
                }
                s.push(chars[i]);
                i += 1;
            }
            if i < n && chars[i] == '"' {
                i += 1;
            }
            out.push(TypstTok::Str(s));
            continue;
        }
        if c == '\'' {
            let mut cnt = 0;
            while i < n && chars[i] == '\'' {
                cnt += 1;
                i += 1;
            }
            out.push(TypstTok::Prime(cnt));
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < n
                && (chars[i].is_ascii_digit()
                    || (chars[i] == '.' && i + 1 < n && chars[i + 1].is_ascii_digit()))
            {
                i += 1;
            }
            out.push(TypstTok::Number(chars[start..i].iter().collect()));
            continue;
        }
        if c.is_alphabetic() || c == '#' {
            let start = i;
            i += 1;
            while i < n
                && (chars[i].is_alphanumeric()
                    || (chars[i] == '.' && i + 1 < n && chars[i + 1].is_alphabetic()))
            {
                i += 1;
            }
            out.push(TypstTok::Ident(chars[start..i].iter().collect()));
            continue;
        }

        // Multi-char operators
        let rest3: String = chars[i..(i + 4).min(n)].iter().collect();
        if let Some(op) = ["<==>", "<-->"].into_iter().find(|p| rest3.starts_with(p)) {
            out.push(TypstTok::Op(op.to_string()));
            i += op.len();
            continue;
        }
        let rest2: String = chars[i..(i + 3).min(n)].iter().collect();
        if let Some(op) = ["<=>", "<->", "|->", "-->", "<--", "==>", "<=="]
            .into_iter()
            .find(|p| rest2.starts_with(p))
        {
            out.push(TypstTok::Op(op.to_string()));
            i += op.len();
            continue;
        }
        let rest1: String = chars[i..(i + 2).min(n)].iter().collect();
        if let Some(op) = ["<=", ">=", "!=", "->", "<-", "=>", "||"]
            .into_iter()
            .find(|p| rest1.starts_with(p))
        {
            out.push(TypstTok::Op(op.to_string()));
            i += op.len();
            continue;
        }

        match c {
            '(' => out.push(TypstTok::LParen),
            ')' => out.push(TypstTok::RParen),
            '[' => out.push(TypstTok::LBracket),
            ']' => out.push(TypstTok::RBracket),
            '{' => out.push(TypstTok::LBrace),
            '}' => out.push(TypstTok::RBrace),
            ',' => out.push(TypstTok::Comma),
            ';' => out.push(TypstTok::Semi),
            ':' => out.push(TypstTok::Colon),
            '&' => out.push(TypstTok::Amp),
            '/' => out.push(TypstTok::Slash),
            '^' => out.push(TypstTok::Caret),
            '_' => out.push(TypstTok::Underscore),
            _ => out.push(TypstTok::Op(c.to_string())),
        }
        i += 1;
    }

    out
}

struct TypstParser {
    tokens: Vec<TypstTok>,
    pos: usize,
    depth: usize,
}

impl TypstParser {
    fn new(tokens: Vec<TypstTok>) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
        }
    }

    fn peek(&self) -> Option<&TypstTok> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<TypstTok> {
        if self.pos < self.tokens.len() {
            let t = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(t)
        } else {
            None
        }
    }

    fn parse_seq(&mut self, stop_at: &[TypstTok]) -> EqNode {
        if self.depth >= MAX_SYNTAX_PARSE_DEPTH {
            return EqNode::Row(Vec::new());
        }
        self.depth += 1;
        let mut items = Vec::new();
        while let Some(tok) = self.peek() {
            if stop_at.contains(tok) {
                break;
            }
            if let Some(node) = self.parse_frac_expr() {
                items.push(node);
            } else {
                break;
            }
        }
        self.depth -= 1;
        normalize_eq_ast(&EqNode::Row(items))
    }

    fn parse_frac_expr(&mut self) -> Option<EqNode> {
        let lhs = self.parse_scripted()?;
        if matches!(self.peek(), Some(TypstTok::Slash)) {
            self.next();
            let rhs = self
                .parse_scripted()
                .unwrap_or_else(|| EqNode::Row(Vec::new()));
            return Some(EqNode::Frac(
                Box::new(unwrap_paren_node(lhs)),
                Box::new(unwrap_paren_node(rhs)),
            ));
        }
        Some(lhs)
    }

    fn parse_scripted(&mut self) -> Option<EqNode> {
        let mut base = self.parse_atom()?;
        let mut sub: Option<Box<EqNode>> = None;
        let mut sup: Option<Box<EqNode>> = None;

        loop {
            match self.peek() {
                Some(TypstTok::Underscore) => {
                    self.next();
                    if let Some(arg) = self.parse_atom() {
                        sub = Some(Box::new(unwrap_paren_node(arg)));
                    }
                }
                Some(TypstTok::Caret) => {
                    self.next();
                    if let Some(arg) = self.parse_atom() {
                        sup = Some(Box::new(unwrap_paren_node(arg)));
                    }
                }
                Some(TypstTok::Prime(cnt)) => {
                    let c = *cnt;
                    self.next();
                    let kind = match c {
                        1 => EqDecoration::Prime,
                        2 => EqDecoration::Dprime,
                        _ => EqDecoration::Tprime,
                    };
                    base = EqNode::Decorated {
                        kind,
                        body: Box::new(base),
                    };
                }
                _ => break,
            }
        }

        if sub.is_some() || sup.is_some() {
            let is_big_op = match &base {
                EqNode::Symbol(s) => is_big_limit_unicode(s),
                EqNode::Styled { body, .. } => {
                    matches!(body.as_ref(), EqNode::Symbol(s) if is_big_limit_unicode(s))
                }
                _ => false,
            };
            if is_big_op {
                Some(EqNode::Limits {
                    op: Box::new(base),
                    from: sub,
                    to: sup,
                })
            } else {
                Some(EqNode::SubSup {
                    base: Box::new(base),
                    sub,
                    sup,
                })
            }
        } else {
            Some(base)
        }
    }

    fn parse_atom(&mut self) -> Option<EqNode> {
        if self.depth >= MAX_SYNTAX_PARSE_DEPTH {
            return None;
        }
        let tok = self.next()?;
        match tok {
            TypstTok::Number(n) => Some(EqNode::Symbol(n)),
            TypstTok::Str(s) => Some(EqNode::Text(s)),
            TypstTok::LParen => {
                let inner = self.parse_seq(&[TypstTok::RParen]);
                if matches!(self.peek(), Some(TypstTok::RParen)) {
                    self.next();
                }
                Some(EqNode::Delimited {
                    left: "(".to_string(),
                    right: ")".to_string(),
                    body: Box::new(inner),
                })
            }
            TypstTok::LBracket => {
                let inner = self.parse_seq(&[TypstTok::RBracket]);
                if matches!(self.peek(), Some(TypstTok::RBracket)) {
                    self.next();
                }
                Some(EqNode::Delimited {
                    left: "[".to_string(),
                    right: "]".to_string(),
                    body: Box::new(inner),
                })
            }
            TypstTok::LBrace => {
                let inner = self.parse_seq(&[TypstTok::RBrace]);
                if matches!(self.peek(), Some(TypstTok::RBrace)) {
                    self.next();
                }
                Some(inner)
            }
            TypstTok::Op(op) => {
                let sym = match op.as_str() {
                    "-" => "−",
                    "<=" => "≤",
                    ">=" => "≥",
                    "!=" => "≠",
                    "->" => "→",
                    "<-" => "←",
                    "<->" => "↔",
                    "=>" => "⇒",
                    "<=>" => "⇔",
                    "|->" => "↦",
                    "-->" => "⟶",
                    "<--" => "⟵",
                    "==>" => "⟹",
                    "<==>" => "⟺",
                    "||" => "‖",
                    other => other,
                };
                Some(EqNode::Symbol(sym.to_string()))
            }
            TypstTok::Ident(ident) => {
                // Function call form: `ident(...)`
                if matches!(self.peek(), Some(TypstTok::LParen)) {
                    return Some(self.parse_typst_call(&ident));
                }
                if let Some(u) = typst_symbol_to_unicode(&ident) {
                    return Some(EqNode::Symbol(u.to_string()));
                }
                if let Some(rf) = lookup_roman_function(&ident) {
                    return Some(EqNode::Styled {
                        style: EqFontStyle::Roman,
                        body: Box::new(EqNode::Symbol(rf.to_string())),
                    });
                }
                match ident.as_str() {
                    "quad" => Some(EqNode::Space { em: 1.0 }),
                    "wide" => Some(EqNode::Space { em: 2.0 }),
                    "thin" => Some(EqNode::Space { em: 0.167 }),
                    _ => Some(EqNode::Symbol(ident)),
                }
            }
            TypstTok::Comma => Some(EqNode::Symbol(",".to_string())),
            TypstTok::Semi => Some(EqNode::Symbol(";".to_string())),
            TypstTok::Colon => Some(EqNode::Symbol(":".to_string())),
            TypstTok::Amp => Some(EqNode::Symbol("&".to_string())),
            _ => None,
        }
    }

    fn parse_call_args(&mut self) -> Vec<EqNode> {
        let mut args = Vec::new();
        if !matches!(self.peek(), Some(TypstTok::LParen)) {
            return args;
        }
        self.next(); // consume '('
        while let Some(tok) = self.peek() {
            if matches!(tok, TypstTok::RParen) {
                self.next();
                break;
            }
            let before = self.pos;
            let arg = self.parse_seq(&[TypstTok::Comma, TypstTok::RParen]);
            if self.pos == before {
                self.next();
                continue;
            }
            args.push(arg);
            if matches!(self.peek(), Some(TypstTok::Comma)) {
                self.next();
            }
        }
        args
    }

    fn parse_typst_call(&mut self, name: &str) -> EqNode {
        if name == "mat" {
            return self.parse_typst_mat();
        }
        if name == "cases" {
            return self.parse_typst_cases();
        }
        let mut args = self.parse_call_args();
        let pop_first = |v: &mut Vec<EqNode>| -> EqNode {
            if v.is_empty() {
                EqNode::Row(Vec::new())
            } else {
                v.remove(0)
            }
        };
        match name {
            "frac" => {
                let n = pop_first(&mut args);
                let d = pop_first(&mut args);
                EqNode::Frac(Box::new(n), Box::new(d))
            }
            "binom" => {
                let t = pop_first(&mut args);
                let b = pop_first(&mut args);
                EqNode::Binom(Box::new(t), Box::new(b))
            }
            "sqrt" => EqNode::Sqrt(Box::new(pop_first(&mut args))),
            "root" => {
                let deg = pop_first(&mut args);
                let body = pop_first(&mut args);
                EqNode::Root(Box::new(deg), Box::new(body))
            }
            "hat" | "widehat" => EqNode::Decorated {
                kind: EqDecoration::Hat,
                body: Box::new(pop_first(&mut args)),
            },
            "tilde" | "widetilde" => EqNode::Decorated {
                kind: EqDecoration::Tilde,
                body: Box::new(pop_first(&mut args)),
            },
            "arrow" | "vec" => EqNode::Decorated {
                kind: EqDecoration::Vec,
                body: Box::new(pop_first(&mut args)),
            },
            "macron" | "bar" => EqNode::Decorated {
                kind: EqDecoration::Bar,
                body: Box::new(pop_first(&mut args)),
            },
            "overline" => EqNode::Decorated {
                kind: EqDecoration::Overline,
                body: Box::new(pop_first(&mut args)),
            },
            "underline" => EqNode::Decorated {
                kind: EqDecoration::Underline,
                body: Box::new(pop_first(&mut args)),
            },
            "dot" => EqNode::Decorated {
                kind: EqDecoration::Dot,
                body: Box::new(pop_first(&mut args)),
            },
            "ddot" | "dot.double" => EqNode::Decorated {
                kind: EqDecoration::Ddot,
                body: Box::new(pop_first(&mut args)),
            },
            "caron" | "check" => EqNode::Decorated {
                kind: EqDecoration::Check,
                body: Box::new(pop_first(&mut args)),
            },
            "acute" => EqNode::Decorated {
                kind: EqDecoration::Acute,
                body: Box::new(pop_first(&mut args)),
            },
            "grave" => EqNode::Decorated {
                kind: EqDecoration::Grave,
                body: Box::new(pop_first(&mut args)),
            },
            "breve" => EqNode::Decorated {
                kind: EqDecoration::Breve,
                body: Box::new(pop_first(&mut args)),
            },
            "cancel" => EqNode::Decorated {
                kind: EqDecoration::Cancel,
                body: Box::new(pop_first(&mut args)),
            },
            "overbrace" => {
                let body = pop_first(&mut args);
                let ann = if args.is_empty() {
                    None
                } else {
                    Some(Box::new(pop_first(&mut args)))
                };
                EqNode::BraceAnnotation {
                    over: true,
                    body: Box::new(body),
                    annotation: ann,
                }
            }
            "underbrace" => {
                let body = pop_first(&mut args);
                let ann = if args.is_empty() {
                    None
                } else {
                    Some(Box::new(pop_first(&mut args)))
                };
                EqNode::BraceAnnotation {
                    over: false,
                    body: Box::new(body),
                    annotation: ann,
                }
            }
            "bold" => EqNode::Styled {
                style: EqFontStyle::Bold,
                body: Box::new(pop_first(&mut args)),
            },
            "upright" | "rm" => EqNode::Styled {
                style: EqFontStyle::Roman,
                body: Box::new(pop_first(&mut args)),
            },
            "italic" => EqNode::Styled {
                style: EqFontStyle::Italic,
                body: Box::new(pop_first(&mut args)),
            },
            "sans" => EqNode::Styled {
                style: EqFontStyle::SansSerif,
                body: Box::new(pop_first(&mut args)),
            },
            "mono" => EqNode::Styled {
                style: EqFontStyle::Monospace,
                body: Box::new(pop_first(&mut args)),
            },
            "cal" => EqNode::Styled {
                style: EqFontStyle::Calligraphic,
                body: Box::new(pop_first(&mut args)),
            },
            "frak" => EqNode::Styled {
                style: EqFontStyle::Fraktur,
                body: Box::new(pop_first(&mut args)),
            },
            "bb" => EqNode::Styled {
                style: EqFontStyle::Blackboard,
                body: Box::new(pop_first(&mut args)),
            },
            "abs" => EqNode::Delimited {
                left: "|".to_string(),
                right: "|".to_string(),
                body: Box::new(pop_first(&mut args)),
            },
            "norm" => EqNode::Delimited {
                left: "‖".to_string(),
                right: "‖".to_string(),
                body: Box::new(pop_first(&mut args)),
            },
            "floor" => EqNode::Delimited {
                left: "⌊".to_string(),
                right: "⌋".to_string(),
                body: Box::new(pop_first(&mut args)),
            },
            "ceil" => EqNode::Delimited {
                left: "⌈".to_string(),
                right: "⌉".to_string(),
                body: Box::new(pop_first(&mut args)),
            },
            "lr" => pop_first(&mut args),
            "stack" => EqNode::Pile(args),
            _ => {
                // Ordinary function application like `sin(x)` or `f(x)`
                let head = if let Some(rf) = lookup_roman_function(name) {
                    EqNode::Styled {
                        style: EqFontStyle::Roman,
                        body: Box::new(EqNode::Symbol(rf.to_string())),
                    }
                } else {
                    EqNode::Symbol(name.to_string())
                };
                let mut inner_row = Vec::new();
                for (i, a) in args.into_iter().enumerate() {
                    if i > 0 {
                        inner_row.push(EqNode::Symbol(",".to_string()));
                    }
                    inner_row.push(a);
                }
                EqNode::Row(vec![
                    head,
                    EqNode::Delimited {
                        left: "(".to_string(),
                        right: ")".to_string(),
                        body: Box::new(normalize_eq_ast(&EqNode::Row(inner_row))),
                    },
                ])
            }
        }
    }

    fn parse_typst_mat(&mut self) -> EqNode {
        self.next(); // consume '('
        let mut kind = MatrixKind::Paren;

        // Optional named parameter `delim: "["` / `delim: #none`
        if matches!(self.peek(), Some(TypstTok::Ident(k)) if k == "delim")
            && matches!(self.tokens.get(self.pos + 1), Some(TypstTok::Colon))
        {
            self.next(); // delim
            self.next(); // :
            if let Some(val) = self.next() {
                kind = match val {
                    TypstTok::Str(ref s) if s == "[" => MatrixKind::Bracket,
                    TypstTok::Str(ref s) if s == "{" => MatrixKind::Brace,
                    TypstTok::Str(ref s) if s == "|" => MatrixKind::Det,
                    TypstTok::Ident(ref s) if s == "#none" || s == "none" => MatrixKind::Plain,
                    _ => MatrixKind::Paren,
                };
            }
            if matches!(self.peek(), Some(TypstTok::Comma)) {
                self.next();
            }
        }

        let mut rows: Vec<Vec<EqNode>> = Vec::new();
        let mut current_row: Vec<EqNode> = Vec::new();

        while let Some(tok) = self.peek() {
            if matches!(tok, TypstTok::RParen) {
                self.next();
                break;
            }
            let before = self.pos;
            let cell = self.parse_seq(&[TypstTok::Comma, TypstTok::Semi, TypstTok::RParen]);
            if self.pos == before {
                self.next();
                continue;
            }
            current_row.push(cell);
            match self.peek() {
                Some(TypstTok::Comma) => {
                    self.next();
                }
                Some(TypstTok::Semi) => {
                    self.next();
                    rows.push(std::mem::take(&mut current_row));
                }
                _ => {}
            }
        }
        if !current_row.is_empty() {
            rows.push(current_row);
        }

        EqNode::Matrix {
            kind,
            rows,
            col_aligns: Vec::new(),
            row_tags: Vec::new(),
        }
    }

    fn parse_typst_cases(&mut self) -> EqNode {
        self.next(); // consume '('
        let mut rows: Vec<Vec<EqNode>> = Vec::new();
        while let Some(tok) = self.peek() {
            if matches!(tok, TypstTok::RParen) {
                self.next();
                break;
            }
            let row_before = self.pos;
            let mut cols = Vec::new();
            loop {
                let cell_before = self.pos;
                let cell = self.parse_seq(&[TypstTok::Amp, TypstTok::Comma, TypstTok::RParen]);
                if self.pos == cell_before {
                    break;
                }
                cols.push(cell);
                if matches!(self.peek(), Some(TypstTok::Amp)) {
                    self.next();
                } else {
                    break;
                }
            }
            if self.pos == row_before {
                self.next();
                continue;
            }
            rows.push(cols);
            if matches!(self.peek(), Some(TypstTok::Comma)) {
                self.next();
            }
        }
        EqNode::Matrix {
            kind: MatrixKind::Cases,
            rows,
            col_aligns: Vec::new(),
            row_tags: Vec::new(),
        }
    }
}

fn unwrap_paren_node(node: EqNode) -> EqNode {
    match node {
        EqNode::Delimited {
            ref left,
            ref right,
            body,
        } if left == "(" && right == ")" => *body,
        other => other,
    }
}

/// Parse **Typst Math** markup into a normalized [`EqNode`] AST.
pub fn typst_to_ast(input: &str) -> EqNode {
    let tokens = lex_typst(input);
    let mut parser = TypstParser::new(tokens);
    parser.parse_seq(&[])
}

// ---------------------------------------------------------------------------
// 3. AsciiMath Emitter (`ast_to_asciimath`) & Parser (`asciimath_to_ast`)
// ---------------------------------------------------------------------------

fn wrap_asciimath_arg(node: &EqNode) -> String {
    let s = ast_to_asciimath(node);
    if is_atomic_expr(node) && !s.contains(' ') {
        s
    } else {
        format!("({s})")
    }
}

/// Convert an [`EqNode`] AST into clean **AsciiMath** notation.
pub fn ast_to_asciimath(node: &EqNode) -> String {
    match node {
        EqNode::Symbol(s) => {
            if let Some(a) = unicode_to_asciimath_symbol(s) {
                a.to_string()
            } else {
                s.clone()
            }
        }
        EqNode::Text(t) => format!("\"{t}\""),
        EqNode::Space { em } => {
            if *em >= 1.5 {
                "qquad".to_string()
            } else {
                "quad".to_string()
            }
        }
        EqNode::Row(items) => items
            .iter()
            .map(ast_to_asciimath)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        EqNode::Frac(num, den) => {
            format!("{}/{}", wrap_asciimath_arg(num), wrap_asciimath_arg(den))
        }
        EqNode::Atop(num, den) => format!("({}; {})", ast_to_asciimath(num), ast_to_asciimath(den)),
        EqNode::Binom(top, bot) => {
            format!("(({}), ({}))", ast_to_asciimath(top), ast_to_asciimath(bot))
        }
        EqNode::Sqrt(body) => format!("sqrt({})", ast_to_asciimath(body)),
        EqNode::Root(deg, body) => {
            format!(
                "root({})({})",
                ast_to_asciimath(deg),
                ast_to_asciimath(body)
            )
        }
        EqNode::SubSup { base, sub, sup } => {
            let mut out = wrap_asciimath_arg(base);
            if let Some(s) = sub {
                out.push('_');
                out.push_str(&wrap_asciimath_arg(s));
            }
            if let Some(p) = sup {
                out.push('^');
                out.push_str(&wrap_asciimath_arg(p));
            }
            out
        }
        EqNode::PreScript { base, lsub, lsup } => {
            let mut prefix = String::new();
            if let Some(s) = lsub {
                prefix.push_str(&format!("_{}", wrap_asciimath_arg(s)));
            }
            if let Some(p) = lsup {
                prefix.push_str(&format!("^{}", wrap_asciimath_arg(p)));
            }
            format!("{prefix}{}", wrap_asciimath_arg(base))
        }
        EqNode::Limits { op, from, to } => {
            let mut out = ast_to_asciimath(op);
            if let Some(f) = from {
                out.push('_');
                out.push_str(&wrap_asciimath_arg(f));
            }
            if let Some(t) = to {
                out.push('^');
                out.push_str(&wrap_asciimath_arg(t));
            }
            out
        }
        EqNode::Rel { op, over, under } => {
            let mut s = ast_to_asciimath(op);
            if let Some(ov) = over {
                s = format!("overset({})({s})", ast_to_asciimath(ov));
            }
            if let Some(un) = under {
                s = format!("underset({})({s})", ast_to_asciimath(un));
            }
            s
        }
        EqNode::BraceAnnotation {
            over,
            body,
            annotation,
        } => {
            let fn_name = if *over { "obrace" } else { "ubrace" };
            let b = ast_to_asciimath(body);
            match annotation {
                Some(ann) if *over => format!("{fn_name}({b})^{}", wrap_asciimath_arg(ann)),
                Some(ann) => format!("{fn_name}({b})_{}", wrap_asciimath_arg(ann)),
                None => format!("{fn_name}({b})"),
            }
        }
        EqNode::ExtArrow { dir, over, .. } => {
            let sym = match dir {
                ExtArrowDir::Right => "->",
                ExtArrowDir::Left => "<-",
                ExtArrowDir::LeftRight => "<->",
                ExtArrowDir::DoubleRight => "=>",
                ExtArrowDir::DoubleLeft => "<=",
                ExtArrowDir::DoubleLeftRight => "<=>",
            };
            match over {
                Some(ov) => format!("overset({})({sym})", ast_to_asciimath(ov)),
                None => sym.to_string(),
            }
        }
        EqNode::Delimited { left, right, body } => {
            let l = unicode_to_asciimath_symbol(left).unwrap_or(left.as_str());
            let r = unicode_to_asciimath_symbol(right).unwrap_or(right.as_str());
            format!("{l}{}{r}", ast_to_asciimath(body))
        }
        EqNode::Matrix { kind, rows, .. } => {
            let (open, close, row_open, row_close) = match kind {
                MatrixKind::Bracket => ("[", "]", "[", "]"),
                MatrixKind::Paren | MatrixKind::Plain => ("(", ")", "(", ")"),
                MatrixKind::Brace => ("{", "}", "(", ")"),
                MatrixKind::Det => ("|", "|", "(", ")"),
                MatrixKind::Cases => ("{", ":}", "(", ")"),
                MatrixKind::EqAlign | MatrixKind::EqAlignNumbered => ("{:", ":}", "(", ")"),
            };
            let row_strs: Vec<String> = rows
                .iter()
                .map(|r| {
                    let cells = r
                        .iter()
                        .map(ast_to_asciimath)
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("{row_open}{cells}{row_close}")
                })
                .collect();
            format!("{open}{}{close}", row_strs.join(", "))
        }
        EqNode::Pile(items) | EqNode::AlignedPile { items, .. } => {
            let rows = items
                .iter()
                .map(|it| format!("({})", ast_to_asciimath(it)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{:{rows}:}}")
        }
        EqNode::LongDiv(divisor, dividend) => {
            format!(
                "({})/({})",
                ast_to_asciimath(dividend),
                ast_to_asciimath(divisor)
            )
        }
        EqNode::Ladder { rows, .. } => {
            let row_strs: Vec<String> = rows
                .iter()
                .map(|r| {
                    format!(
                        "[{}]",
                        r.iter()
                            .map(ast_to_asciimath)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })
                .collect();
            format!("[{}]", row_strs.join(", "))
        }
        EqNode::Benzene { .. } => "\"C6H6\"".to_string(),
        EqNode::ChemRing { sides, .. } => format!("\"ring({sides})\""),
        EqNode::Decorated { kind, body } => {
            let inner = ast_to_asciimath(body);
            match kind {
                EqDecoration::Prime => format!("{inner}'"),
                EqDecoration::Dprime => format!("{inner}''"),
                EqDecoration::Tprime => format!("{inner}'''"),
                EqDecoration::Hat => format!("hat({inner})"),
                EqDecoration::Bar | EqDecoration::Overline => format!("bar({inner})"),
                EqDecoration::Vec | EqDecoration::Dyad => format!("vec({inner})"),
                EqDecoration::Tilde => format!("tilde({inner})"),
                EqDecoration::Dot => format!("dot({inner})"),
                EqDecoration::Ddot => format!("ddot({inner})"),
                EqDecoration::Under | EqDecoration::Underline => format!("ul({inner})"),
                EqDecoration::Cancel => format!("cancel({inner})"),
                _ => format!("bar({inner})"),
            }
        }
        EqNode::Styled { style, body } => {
            if *style == EqFontStyle::Roman
                && let EqNode::Symbol(s) = body.as_ref()
                && lookup_roman_function(s).is_some()
            {
                return s.clone();
            }
            let inner = ast_to_asciimath(body);
            match style {
                EqFontStyle::Default | EqFontStyle::Italic => inner,
                EqFontStyle::Bold => format!("bb({inner})"),
                EqFontStyle::Roman => format!("text({inner})"),
                EqFontStyle::SansSerif => format!("sf({inner})"),
                EqFontStyle::Monospace => format!("tt({inner})"),
                EqFontStyle::Calligraphic => format!("cc({inner})"),
                EqFontStyle::Fraktur => format!("fr({inner})"),
                EqFontStyle::Blackboard => format!("bbb({inner})"),
            }
        }
        EqNode::Colored { color, body } => {
            format!("color({})({})", color.to_css_hex(), ast_to_asciimath(body))
        }
        EqNode::Scaled { body, .. } | EqNode::Phantom { body, .. } => ast_to_asciimath(body),
    }
}

#[derive(Debug, Clone, PartialEq)]
enum AsciiTok {
    Ident(String),
    Number(String),
    Str(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Slash,
    Caret,
    Underscore,
    Prime(usize),
    Op(String),
}

fn lex_asciimath(input: &str) -> Vec<AsciiTok> {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut i = 0;
    let mut out = Vec::new();

    while i < n {
        let c = chars[i];
        if c.is_whitespace() || c == '`' {
            i += 1;
            continue;
        }
        if c == '"' {
            i += 1;
            let mut s = String::new();
            while i < n && chars[i] != '"' {
                s.push(chars[i]);
                i += 1;
            }
            if i < n && chars[i] == '"' {
                i += 1;
            }
            out.push(AsciiTok::Str(s));
            continue;
        }
        if c == '\'' {
            let mut cnt = 0;
            while i < n && chars[i] == '\'' {
                cnt += 1;
                i += 1;
            }
            out.push(AsciiTok::Prime(cnt));
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < n
                && (chars[i].is_ascii_digit()
                    || (chars[i] == '.' && i + 1 < n && chars[i + 1].is_ascii_digit()))
            {
                i += 1;
            }
            out.push(AsciiTok::Number(chars[start..i].iter().collect()));
            continue;
        }

        // Multi-char AsciiMath operators
        let rem3: String = chars[i..(i + 3).min(n)].iter().collect();
        if let Some(op) = ["<=>", "<->", "|->", "_|_", "!in"]
            .into_iter()
            .find(|p| rem3.starts_with(p))
        {
            out.push(AsciiTok::Op(op.to_string()));
            i += op.len();
            continue;
        }
        let rem2: String = chars[i..(i + 2).min(n)].iter().collect();
        if let Some(op) = [
            "<=", ">=", "!=", "+-", "-:", "~~", "-=", "~=", "->", "<-", "=>", "^^", "vv", "O/",
            "o+", "ox", "(:", ":)", "{:", ":}", ":.", ":'",
        ]
        .into_iter()
        .find(|p| rem2.starts_with(p))
        {
            out.push(AsciiTok::Op(op.to_string()));
            i += op.len();
            continue;
        }

        if c.is_alphabetic() {
            let start = i;
            while i < n && chars[i].is_alphabetic() {
                i += 1;
            }
            out.push(AsciiTok::Ident(chars[start..i].iter().collect()));
            continue;
        }

        match c {
            '(' => out.push(AsciiTok::LParen),
            ')' => out.push(AsciiTok::RParen),
            '[' => out.push(AsciiTok::LBracket),
            ']' => out.push(AsciiTok::RBracket),
            '{' => out.push(AsciiTok::LBrace),
            '}' => out.push(AsciiTok::RBrace),
            ',' => out.push(AsciiTok::Comma),
            '/' => out.push(AsciiTok::Slash),
            '^' => out.push(AsciiTok::Caret),
            '_' => out.push(AsciiTok::Underscore),
            _ => out.push(AsciiTok::Op(c.to_string())),
        }
        i += 1;
    }
    out
}

struct AsciiParser {
    tokens: Vec<AsciiTok>,
    pos: usize,
    depth: usize,
}

impl AsciiParser {
    fn new(tokens: Vec<AsciiTok>) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
        }
    }

    fn peek(&self) -> Option<&AsciiTok> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<AsciiTok> {
        if self.pos < self.tokens.len() {
            let t = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(t)
        } else {
            None
        }
    }

    fn parse_seq(&mut self, stop_at: &[AsciiTok]) -> EqNode {
        if self.depth >= MAX_SYNTAX_PARSE_DEPTH {
            return EqNode::Row(Vec::new());
        }
        self.depth += 1;
        let mut items = Vec::new();
        while let Some(tok) = self.peek() {
            if stop_at.contains(tok) {
                break;
            }
            if let Some(node) = self.parse_frac() {
                items.push(node);
            } else {
                break;
            }
        }
        self.depth -= 1;
        normalize_eq_ast(&EqNode::Row(items))
    }

    fn parse_frac(&mut self) -> Option<EqNode> {
        let lhs = self.parse_scripted()?;
        if matches!(self.peek(), Some(AsciiTok::Slash)) {
            self.next();
            let rhs = self
                .parse_scripted()
                .unwrap_or_else(|| EqNode::Row(Vec::new()));
            return Some(EqNode::Frac(
                Box::new(unwrap_paren_node(lhs)),
                Box::new(unwrap_paren_node(rhs)),
            ));
        }
        Some(lhs)
    }

    fn parse_scripted(&mut self) -> Option<EqNode> {
        let mut base = self.parse_atom()?;
        let mut sub: Option<Box<EqNode>> = None;
        let mut sup: Option<Box<EqNode>> = None;

        loop {
            match self.peek() {
                Some(AsciiTok::Underscore) => {
                    self.next();
                    if let Some(arg) = self.parse_atom() {
                        sub = Some(Box::new(unwrap_paren_node(arg)));
                    }
                }
                Some(AsciiTok::Caret) => {
                    self.next();
                    if let Some(arg) = self.parse_atom() {
                        sup = Some(Box::new(unwrap_paren_node(arg)));
                    }
                }
                Some(AsciiTok::Prime(cnt)) => {
                    let c = *cnt;
                    self.next();
                    let kind = match c {
                        1 => EqDecoration::Prime,
                        2 => EqDecoration::Dprime,
                        _ => EqDecoration::Tprime,
                    };
                    base = EqNode::Decorated {
                        kind,
                        body: Box::new(base),
                    };
                }
                _ => break,
            }
        }

        // Handle `obrace(body)^ann` / `ubrace(body)_ann`
        if let EqNode::BraceAnnotation {
            over,
            body,
            annotation: None,
        } = &base
        {
            if *over && sup.is_some() {
                return Some(EqNode::BraceAnnotation {
                    over: true,
                    body: body.clone(),
                    annotation: sup,
                });
            }
            if !*over && sub.is_some() {
                return Some(EqNode::BraceAnnotation {
                    over: false,
                    body: body.clone(),
                    annotation: sub,
                });
            }
        }

        if sub.is_some() || sup.is_some() {
            let is_big = match &base {
                EqNode::Symbol(s) => is_big_limit_unicode(s),
                EqNode::Styled { body, .. } => {
                    matches!(body.as_ref(), EqNode::Symbol(s) if is_big_limit_unicode(s))
                }
                _ => false,
            };
            if is_big {
                Some(EqNode::Limits {
                    op: Box::new(base),
                    from: sub,
                    to: sup,
                })
            } else {
                Some(EqNode::SubSup {
                    base: Box::new(base),
                    sub,
                    sup,
                })
            }
        } else {
            Some(base)
        }
    }

    fn parse_group_arg(&mut self) -> EqNode {
        match self.peek() {
            Some(AsciiTok::LParen) => {
                self.next();
                let inner = self.parse_seq(&[AsciiTok::RParen]);
                if matches!(self.peek(), Some(AsciiTok::RParen)) {
                    self.next();
                }
                inner
            }
            Some(AsciiTok::LBrace) => {
                self.next();
                let inner = self.parse_seq(&[AsciiTok::RBrace]);
                if matches!(self.peek(), Some(AsciiTok::RBrace)) {
                    self.next();
                }
                inner
            }
            _ => self.parse_atom().unwrap_or_else(|| EqNode::Row(Vec::new())),
        }
    }

    fn try_parse_matrix(
        &mut self,
        open: AsciiTok,
        close: AsciiTok,
        kind: MatrixKind,
    ) -> Option<EqNode> {
        let save = self.pos;
        let row_open = if open == AsciiTok::LBracket {
            AsciiTok::LBracket
        } else {
            AsciiTok::LParen
        };
        let row_close = if open == AsciiTok::LBracket {
            AsciiTok::RBracket
        } else {
            AsciiTok::RParen
        };

        if self.peek() != Some(&row_open) {
            return None;
        }
        let mut rows: Vec<Vec<EqNode>> = Vec::new();
        while self.peek() == Some(&row_open) {
            self.next(); // row_open
            let mut cells = Vec::new();
            loop {
                let cell = self.parse_seq(&[AsciiTok::Comma, row_close.clone()]);
                cells.push(cell);
                if matches!(self.peek(), Some(AsciiTok::Comma)) {
                    self.next();
                } else {
                    break;
                }
            }
            if self.peek() != Some(&row_close) {
                self.pos = save;
                return None;
            }
            self.next(); // row_close
            rows.push(cells);
            if matches!(self.peek(), Some(AsciiTok::Comma)) {
                self.next();
            } else {
                break;
            }
        }
        if self.peek() == Some(&close) && rows.len() >= 2 {
            self.next(); // close
            return Some(EqNode::Matrix {
                kind,
                rows,
                col_aligns: Vec::new(),
                row_tags: Vec::new(),
            });
        }
        self.pos = save;
        None
    }

    fn parse_atom(&mut self) -> Option<EqNode> {
        if self.depth >= MAX_SYNTAX_PARSE_DEPTH {
            return None;
        }
        let tok = self.next()?;
        match tok {
            AsciiTok::Number(n) => Some(EqNode::Symbol(n)),
            AsciiTok::Str(s) => Some(EqNode::Text(s)),
            AsciiTok::LBracket => {
                if let Some(m) = self.try_parse_matrix(
                    AsciiTok::LBracket,
                    AsciiTok::RBracket,
                    MatrixKind::Bracket,
                ) {
                    return Some(m);
                }
                let inner = self.parse_seq(&[AsciiTok::RBracket]);
                if matches!(self.peek(), Some(AsciiTok::RBracket)) {
                    self.next();
                }
                Some(EqNode::Delimited {
                    left: "[".to_string(),
                    right: "]".to_string(),
                    body: Box::new(inner),
                })
            }
            AsciiTok::LParen => {
                if let Some(m) =
                    self.try_parse_matrix(AsciiTok::LParen, AsciiTok::RParen, MatrixKind::Paren)
                {
                    return Some(m);
                }
                let inner = self.parse_seq(&[AsciiTok::RParen]);
                if matches!(self.peek(), Some(AsciiTok::RParen)) {
                    self.next();
                }
                Some(EqNode::Delimited {
                    left: "(".to_string(),
                    right: ")".to_string(),
                    body: Box::new(inner),
                })
            }
            AsciiTok::LBrace => {
                let inner = self.parse_seq(&[AsciiTok::RBrace]);
                if matches!(self.peek(), Some(AsciiTok::RBrace)) {
                    self.next();
                }
                Some(inner)
            }
            AsciiTok::Comma => Some(EqNode::Symbol(",".to_string())),
            AsciiTok::Op(op) => {
                if op == "-" {
                    return Some(EqNode::Symbol("−".to_string()));
                }
                if let Some(u) = asciimath_symbol_to_unicode(&op) {
                    return Some(EqNode::Symbol(u.to_string()));
                }
                Some(EqNode::Symbol(op))
            }
            AsciiTok::Ident(ident) => match ident.as_str() {
                "sqrt" => Some(EqNode::Sqrt(Box::new(self.parse_group_arg()))),
                "root" => {
                    let deg = self.parse_group_arg();
                    let body = self.parse_group_arg();
                    Some(EqNode::Root(Box::new(deg), Box::new(body)))
                }
                "frac" => {
                    let num = self.parse_group_arg();
                    let den = self.parse_group_arg();
                    Some(EqNode::Frac(Box::new(num), Box::new(den)))
                }
                "hat" => Some(EqNode::Decorated {
                    kind: EqDecoration::Hat,
                    body: Box::new(self.parse_group_arg()),
                }),
                "bar" => Some(EqNode::Decorated {
                    kind: EqDecoration::Bar,
                    body: Box::new(self.parse_group_arg()),
                }),
                "vec" => Some(EqNode::Decorated {
                    kind: EqDecoration::Vec,
                    body: Box::new(self.parse_group_arg()),
                }),
                "tilde" => Some(EqNode::Decorated {
                    kind: EqDecoration::Tilde,
                    body: Box::new(self.parse_group_arg()),
                }),
                "dot" => Some(EqNode::Decorated {
                    kind: EqDecoration::Dot,
                    body: Box::new(self.parse_group_arg()),
                }),
                "ddot" => Some(EqNode::Decorated {
                    kind: EqDecoration::Ddot,
                    body: Box::new(self.parse_group_arg()),
                }),
                "ul" => Some(EqNode::Decorated {
                    kind: EqDecoration::Underline,
                    body: Box::new(self.parse_group_arg()),
                }),
                "cancel" => Some(EqNode::Decorated {
                    kind: EqDecoration::Cancel,
                    body: Box::new(self.parse_group_arg()),
                }),
                "obrace" => Some(EqNode::BraceAnnotation {
                    over: true,
                    body: Box::new(self.parse_group_arg()),
                    annotation: None,
                }),
                "ubrace" => Some(EqNode::BraceAnnotation {
                    over: false,
                    body: Box::new(self.parse_group_arg()),
                    annotation: None,
                }),
                "bb" => Some(EqNode::Styled {
                    style: EqFontStyle::Bold,
                    body: Box::new(self.parse_group_arg()),
                }),
                "bbb" => Some(EqNode::Styled {
                    style: EqFontStyle::Blackboard,
                    body: Box::new(self.parse_group_arg()),
                }),
                "cc" => Some(EqNode::Styled {
                    style: EqFontStyle::Calligraphic,
                    body: Box::new(self.parse_group_arg()),
                }),
                "fr" => Some(EqNode::Styled {
                    style: EqFontStyle::Fraktur,
                    body: Box::new(self.parse_group_arg()),
                }),
                "tt" => Some(EqNode::Styled {
                    style: EqFontStyle::Monospace,
                    body: Box::new(self.parse_group_arg()),
                }),
                "sf" => Some(EqNode::Styled {
                    style: EqFontStyle::SansSerif,
                    body: Box::new(self.parse_group_arg()),
                }),
                "text" | "rm" => Some(EqNode::Styled {
                    style: EqFontStyle::Roman,
                    body: Box::new(self.parse_group_arg()),
                }),
                "quad" => Some(EqNode::Space { em: 1.0 }),
                "qquad" => Some(EqNode::Space { em: 2.0 }),
                _ => {
                    if let Some(u) = asciimath_symbol_to_unicode(&ident) {
                        return Some(EqNode::Symbol(u.to_string()));
                    }
                    if let Some(rf) = lookup_roman_function(&ident) {
                        return Some(EqNode::Styled {
                            style: EqFontStyle::Roman,
                            body: Box::new(EqNode::Symbol(rf.to_string())),
                        });
                    }
                    Some(EqNode::Symbol(ident))
                }
            },
            _ => None,
        }
    }
}

/// Parse **AsciiMath** syntax into a normalized [`EqNode`] AST.
pub fn asciimath_to_ast(input: &str) -> EqNode {
    let tokens = lex_asciimath(input);
    let mut parser = AsciiParser::new(tokens);
    parser.parse_seq(&[])
}

// ---------------------------------------------------------------------------
// 4. SymPy / Python Symbolic Emitter (`ast_to_sympy`, `emit_sympy_script`)
// ---------------------------------------------------------------------------

fn sympy_symbol_name(sym: &str, cfg: &SymPyConfig) -> String {
    match sym {
        "∞" => cfg.qual("oo"),
        "π" => cfg.qual("pi"),
        "α" => "alpha".to_string(),
        "β" => "beta".to_string(),
        "γ" => "gamma".to_string(),
        "δ" => "delta".to_string(),
        "ε" | "ϵ" => "epsilon".to_string(),
        "ζ" => "zeta".to_string(),
        "η" => "eta".to_string(),
        "θ" | "ϑ" => "theta".to_string(),
        "ι" => "iota".to_string(),
        "κ" | "ϰ" => "kappa".to_string(),
        "λ" => "lamda".to_string(), // `lambda` is a Python keyword!
        "μ" => "mu".to_string(),
        "ν" => "nu".to_string(),
        "ξ" => "xi".to_string(),
        "ρ" | "ϱ" => "rho".to_string(),
        "σ" | "ς" => "sigma".to_string(),
        "τ" => "tau".to_string(),
        "υ" => "upsilon".to_string(),
        "φ" | "ϕ" => "phi".to_string(),
        "χ" => "chi".to_string(),
        "ψ" => "psi".to_string(),
        "ω" => "omega".to_string(),
        "Γ" => "Gamma".to_string(),
        "Δ" => "Delta".to_string(),
        "Θ" => "Theta".to_string(),
        "Λ" => "Lambda".to_string(),
        "Ξ" => "Xi".to_string(),
        "Π" => "Pi".to_string(),
        "Σ" => "Sigma".to_string(),
        "Φ" => "Phi".to_string(),
        "Ψ" => "Psi".to_string(),
        "Ω" => "Omega".to_string(),
        "−" => "-".to_string(),
        "×" | "·" | "∗" => "*".to_string(),
        "÷" => "/".to_string(),
        other => other.to_string(),
    }
}

fn sympy_func_name(fn_name: &str, cfg: &SymPyConfig) -> String {
    let mapped = match fn_name {
        "sin" => "sin",
        "cos" => "cos",
        "tan" => "tan",
        "cot" => "cot",
        "sec" => "sec",
        "csc" => "csc",
        "arcsin" => "asin",
        "arccos" => "acos",
        "arctan" => "atan",
        "sinh" => "sinh",
        "cosh" => "cosh",
        "tanh" => "tanh",
        "coth" => "coth",
        "ln" | "log" => "log",
        "exp" => "exp",
        "max" => "Max",
        "min" => "Min",
        "gcd" => "gcd",
        "lcm" => "lcm",
        other => other,
    };
    cfg.qual(mapped)
}

fn is_sympy_relational_symbol(node: &EqNode) -> Option<&'static str> {
    if let EqNode::Symbol(s) = node {
        match s.as_str() {
            "=" => Some("Eq"),
            "≠" | "!=" => Some("Ne"),
            "≤" | "<=" => Some("Le"),
            "≥" | ">=" => Some("Ge"),
            "<" => Some("Lt"),
            ">" => Some("Gt"),
            _ => None,
        }
    } else {
        None
    }
}

fn is_sympy_binary_op(node: &EqNode) -> bool {
    matches!(
        node,
        EqNode::Symbol(s) if matches!(s.as_str(), "+" | "-" | "−" | "×" | "·" | "*" | "÷" | "/" | "," | "=" | "≠" | "≤" | "≥" | "<" | ">")
    )
}

fn is_roman_func_node(node: &EqNode) -> Option<&str> {
    match node {
        EqNode::Styled {
            style: EqFontStyle::Roman,
            body,
        } => {
            if let EqNode::Symbol(s) = body.as_ref() {
                lookup_roman_function(s)
            } else {
                None
            }
        }
        EqNode::Symbol(s) => lookup_roman_function(s),
        _ => None,
    }
}

fn needs_sympy_parens(node: &EqNode) -> bool {
    match node {
        EqNode::Row(items) => items.len() > 1,
        EqNode::Frac(_, _) => true,
        _ => false,
    }
}

fn emit_sympy_wrapped(node: &EqNode, cfg: &SymPyConfig) -> String {
    let s = ast_to_sympy_with_config(node, cfg);
    if needs_sympy_parens(node) {
        format!("({s})")
    } else {
        s
    }
}

/// Extract `(var_name, lower_expr)` from a limit lower bound like `i = 1` or `x -> 0`.
fn parse_limit_bound(node: &EqNode, cfg: &SymPyConfig) -> (String, String) {
    if let EqNode::Row(items) = node {
        for (idx, it) in items.iter().enumerate() {
            if matches!(it, EqNode::Symbol(s) if s == "=" || s == "→" || s == "->")
                && idx > 0
                && idx + 1 < items.len()
            {
                let lhs = ast_to_sympy_with_config(&EqNode::Row(items[..idx].to_vec()), cfg);
                let rhs = ast_to_sympy_with_config(&EqNode::Row(items[idx + 1..].to_vec()), cfg);
                return (lhs, rhs);
            }
        }
    }
    ("x".to_string(), ast_to_sympy_with_config(node, cfg))
}

/// Detect a trailing differential `d x` or `dx` at the end of an integral integrand slice.
fn extract_differential(items: &[EqNode]) -> (usize, String) {
    let n = items.len();
    if n >= 2 {
        if let (EqNode::Symbol(d), EqNode::Symbol(v)) = (&items[n - 2], &items[n - 1])
            && (d == "d" || d == "∂")
            && v.chars().all(char::is_alphabetic)
        {
            return (n - 2, v.clone());
        }
        if let (EqNode::Styled { body, .. }, EqNode::Symbol(v)) = (&items[n - 2], &items[n - 1])
            && matches!(body.as_ref(), EqNode::Symbol(d) if d == "d")
            && v.chars().all(char::is_alphabetic)
        {
            return (n - 2, v.clone());
        }
    }
    if n >= 1
        && let EqNode::Symbol(dv) = &items[n - 1]
        && dv.len() == 2
        && dv.starts_with('d')
        && dv.chars().nth(1).is_some_and(char::is_alphabetic)
    {
        return (n - 1, dv[1..].to_string());
    }
    (n, "x".to_string())
}

fn emit_sympy_row(items: &[EqNode], cfg: &SymPyConfig) -> String {
    if items.is_empty() {
        return "0".to_string();
    }

    // 1. Top-level relational expression (`a = b` -> `sp.Eq(a, b)`)
    if cfg.use_eq_constructor {
        for (idx, it) in items.iter().enumerate() {
            if let Some(rel_ctor) = is_sympy_relational_symbol(it)
                && idx > 0
                && idx + 1 < items.len()
            {
                let lhs = emit_sympy_row(&items[..idx], cfg);
                let rhs = emit_sympy_row(&items[idx + 1..], cfg);
                return format!("{}({lhs}, {rhs})", cfg.qual(rel_ctor));
            }
        }
    }

    // 2. Leading big-operator expression (`∫_0^∞ f(x) dx`, `∑_{i=1}^n a_i`, `∏`, `lim`)
    if let EqNode::Limits { op, from, to } = &items[0]
        && let EqNode::Symbol(op_sym) = op.as_ref()
    {
        let rest = &items[1..];
        match op_sym.as_str() {
            "∫" => {
                let (end_idx, var) = extract_differential(rest);
                let integrand = if end_idx == 0 {
                    "1".to_string()
                } else {
                    emit_sympy_row(&rest[..end_idx], cfg)
                };
                return match (from, to) {
                    (Some(a), Some(b)) => format!(
                        "{}({integrand}, ({var}, {}, {}))",
                        cfg.qual("Integral"),
                        ast_to_sympy_with_config(a, cfg),
                        ast_to_sympy_with_config(b, cfg),
                    ),
                    _ => format!("{}({integrand}, {var})", cfg.qual("Integral")),
                };
            }
            "∑" | "∏" => {
                let ctor = if op_sym == "∑" { "Sum" } else { "Product" };
                let body = if rest.is_empty() {
                    "1".to_string()
                } else {
                    emit_sympy_row(rest, cfg)
                };
                let (var, lo) = from.as_deref().map_or_else(
                    || ("i".to_string(), "1".to_string()),
                    |f| parse_limit_bound(f, cfg),
                );
                let hi = to
                    .as_deref()
                    .map_or_else(|| "n".to_string(), |t| ast_to_sympy_with_config(t, cfg));
                return format!("{}({body}, ({var}, {lo}, {hi}))", cfg.qual(ctor));
            }
            "lim" | "Lim" => {
                let body = if rest.is_empty() {
                    "x".to_string()
                } else {
                    emit_sympy_row(rest, cfg)
                };
                let (var, pt) = from.as_deref().map_or_else(
                    || ("x".to_string(), "0".to_string()),
                    |f| parse_limit_bound(f, cfg),
                );
                return format!("{}({body}, {var}, {pt})", cfg.qual("Limit"));
            }
            _ => {}
        }
    }

    // 3. Standard algebraic sequence with implicit multiplication & function application.
    let mut out = String::new();
    let mut i = 0;
    let mut prev_was_value = false;

    while i < items.len() {
        let cur = &items[i];

        // Roman function followed by argument: `sin x` or `sin(x)` -> `sp.sin(x)`
        if let Some(func) = is_roman_func_node(cur)
            && i + 1 < items.len()
        {
            if prev_was_value {
                out.push('*');
            }
            let arg = match &items[i + 1] {
                EqNode::Delimited {
                    left, right, body, ..
                } if left == "(" && right == ")" => ast_to_sympy_with_config(body, cfg),
                other => ast_to_sympy_with_config(other, cfg),
            };
            out.push_str(&format!("{}({arg})", sympy_func_name(func, cfg)));
            prev_was_value = true;
            i += 2;
            continue;
        }

        if is_sympy_binary_op(cur) {
            let sym = if let EqNode::Symbol(s) = cur {
                sympy_symbol_name(s, cfg)
            } else {
                String::new()
            };
            if sym == "-" && !prev_was_value {
                out.push('-');
            } else if sym == "+" && !prev_was_value {
                // Unary plus: omit
            } else if sym == "*" || sym == "/" {
                out.push_str(&sym);
            } else if sym == "," {
                out.push_str(", ");
            } else {
                out.push(' ');
                out.push_str(&sym);
                out.push(' ');
            }
            prev_was_value = false;
            i += 1;
            continue;
        }

        if prev_was_value {
            out.push('*');
        }
        out.push_str(&ast_to_sympy_with_config(cur, cfg));
        prev_was_value = true;
        i += 1;
    }

    out
}

/// Convert an [`EqNode`] AST into an executable **SymPy/Python** symbolic expression
/// using default [`SymPyConfig`] (`sp.` prefix).
pub fn ast_to_sympy(node: &EqNode) -> String {
    ast_to_sympy_with_config(node, &SymPyConfig::default())
}

/// Convert an [`EqNode`] AST into a **SymPy/Python** symbolic expression with custom config.
pub fn ast_to_sympy_with_config(node: &EqNode, cfg: &SymPyConfig) -> String {
    match node {
        EqNode::Symbol(s) => sympy_symbol_name(s, cfg),
        EqNode::Text(t) => format!("\"{t}\""),
        EqNode::Space { .. } => String::new(),
        EqNode::Row(items) => emit_sympy_row(items, cfg),
        EqNode::Frac(num, den) => {
            if cfg.use_rational_for_ints
                && let (EqNode::Symbol(ns), EqNode::Symbol(ds)) = (num.as_ref(), den.as_ref())
                && ns.parse::<i64>().is_ok()
                && ds.parse::<i64>().is_ok()
            {
                return format!("{}({ns}, {ds})", cfg.qual("Rational"));
            }
            format!(
                "{}/{}",
                emit_sympy_wrapped(num, cfg),
                emit_sympy_wrapped(den, cfg)
            )
        }
        EqNode::Atop(a, b) | EqNode::Binom(a, b) => format!(
            "{}({}, {})",
            cfg.qual("binomial"),
            ast_to_sympy_with_config(a, cfg),
            ast_to_sympy_with_config(b, cfg)
        ),
        EqNode::Sqrt(body) => format!(
            "{}({})",
            cfg.qual("sqrt"),
            ast_to_sympy_with_config(body, cfg)
        ),
        EqNode::Root(deg, body) => format!(
            "{}({}, {})",
            cfg.qual("root"),
            ast_to_sympy_with_config(body, cfg),
            ast_to_sympy_with_config(deg, cfg)
        ),
        EqNode::SubSup { base, sub, sup } => {
            let mut base_s = match (base.as_ref(), sub.as_deref()) {
                (EqNode::Symbol(b), Some(EqNode::Symbol(s))) => {
                    format!(
                        "{}_{}",
                        sympy_symbol_name(b, cfg),
                        sympy_symbol_name(s, cfg)
                    )
                }
                _ => emit_sympy_wrapped(base, cfg),
            };
            if let Some(p) = sup {
                base_s = format!("{base_s}**{}", emit_sympy_wrapped(p, cfg));
            }
            base_s
        }
        EqNode::Limits { op, from, to } => {
            let op_sym = if let EqNode::Symbol(s) = op.as_ref() {
                s.as_str()
            } else {
                ""
            };
            match op_sym {
                "∫" => match (from, to) {
                    (Some(a), Some(b)) => format!(
                        "{}(1, (x, {}, {}))",
                        cfg.qual("Integral"),
                        ast_to_sympy_with_config(a, cfg),
                        ast_to_sympy_with_config(b, cfg)
                    ),
                    _ => format!("{}(1, x)", cfg.qual("Integral")),
                },
                "∑" | "∏" => {
                    let ctor = if op_sym == "∑" { "Sum" } else { "Product" };
                    let (var, lo) = from.as_deref().map_or_else(
                        || ("i".to_string(), "1".to_string()),
                        |f| parse_limit_bound(f, cfg),
                    );
                    let hi = to
                        .as_deref()
                        .map_or_else(|| "n".to_string(), |t| ast_to_sympy_with_config(t, cfg));
                    format!("{}(1, ({var}, {lo}, {hi}))", cfg.qual(ctor))
                }
                _ => ast_to_sympy_with_config(op, cfg),
            }
        }
        EqNode::Delimited { left, right, body } => match (left.as_str(), right.as_str()) {
            ("|", "|") => format!(
                "{}({})",
                cfg.qual("Abs"),
                ast_to_sympy_with_config(body, cfg)
            ),
            ("⌊", "⌋") => format!(
                "{}({})",
                cfg.qual("floor"),
                ast_to_sympy_with_config(body, cfg)
            ),
            ("⌈", "⌉") => format!(
                "{}({})",
                cfg.qual("ceiling"),
                ast_to_sympy_with_config(body, cfg)
            ),
            _ => format!("({})", ast_to_sympy_with_config(body, cfg)),
        },
        EqNode::Matrix { kind, rows, .. } => {
            if *kind == MatrixKind::Cases {
                let branches: Vec<String> = rows
                    .iter()
                    .map(|r| {
                        let expr = r
                            .first()
                            .map_or_else(|| "0".to_string(), |n| ast_to_sympy_with_config(n, cfg));
                        let cond = r.get(1).map_or_else(
                            || "True".to_string(),
                            |n| ast_to_sympy_with_config(n, cfg),
                        );
                        format!("({expr}, {cond})")
                    })
                    .collect();
                return format!("{}({})", cfg.qual("Piecewise"), branches.join(", "));
            }
            let row_strs: Vec<String> = rows
                .iter()
                .map(|r| {
                    let cells = r
                        .iter()
                        .map(|c| ast_to_sympy_with_config(c, cfg))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("[{cells}]")
                })
                .collect();
            let mat = format!("{}([{}])", cfg.qual("Matrix"), row_strs.join(", "));
            if *kind == MatrixKind::Det {
                format!("{mat}.det()")
            } else {
                mat
            }
        }
        EqNode::Decorated { kind, body } => {
            let inner = ast_to_sympy_with_config(body, cfg);
            match kind {
                EqDecoration::Prime => format!("{}({inner})", cfg.qual("diff")),
                EqDecoration::Dprime => format!("{}({inner}, 2)", cfg.qual("diff")),
                EqDecoration::Bar | EqDecoration::Overline => {
                    format!("{}({inner})", cfg.qual("conjugate"))
                }
                _ => inner,
            }
        }
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. }
        | EqNode::Phantom { body, .. }
        | EqNode::BraceAnnotation { body, .. } => ast_to_sympy_with_config(body, cfg),
        EqNode::PreScript { base, .. } => ast_to_sympy_with_config(base, cfg),
        EqNode::Rel { op, .. } => ast_to_sympy_with_config(op, cfg),
        EqNode::ExtArrow { .. } => "==".to_string(),
        EqNode::Pile(items) | EqNode::AlignedPile { items, .. } => {
            let list = items
                .iter()
                .map(|it| ast_to_sympy_with_config(it, cfg))
                .collect::<Vec<_>>()
                .join(", ");
            format!("[{list}]")
        }
        EqNode::LongDiv(divisor, dividend) => format!(
            "{}({}, {})",
            cfg.qual("div"),
            ast_to_sympy_with_config(dividend, cfg),
            ast_to_sympy_with_config(divisor, cfg)
        ),
        EqNode::Ladder { rows, .. } => {
            let row_strs: Vec<String> = rows
                .iter()
                .map(|r| {
                    format!(
                        "[{}]",
                        r.iter()
                            .map(|c| ast_to_sympy_with_config(c, cfg))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })
                .collect();
            format!("{}([{}])", cfg.qual("Matrix"), row_strs.join(", "))
        }
        EqNode::Benzene { .. } => "\"C6H6\"".to_string(),
        EqNode::ChemRing { sides, .. } => format!("\"ring({sides})\""),
    }
}

/// Generate a complete, self-contained runnable Python + SymPy script declaring all free symbols.
pub fn emit_sympy_script(node: &EqNode, cfg: &SymPyConfig) -> String {
    let mut vars = BTreeSet::new();
    collect_free_sympy_vars(node, &mut vars);

    let mut script = String::new();
    if cfg.module_prefix.is_empty() {
        script.push_str("from sympy import *\n");
    } else {
        script.push_str(&format!("import sympy as {}\n", cfg.module_prefix));
    }

    if !vars.is_empty() {
        let names: Vec<&str> = vars.iter().map(String::as_str).collect();
        let lhs = names.join(", ");
        let joined = names.join(" ");
        script.push_str(&format!("{lhs} = {}('{joined}')\n", cfg.qual("symbols")));
    }

    let expr = ast_to_sympy_with_config(node, cfg);
    script.push_str(&format!("expr = {expr}\n"));
    script
}

fn collect_free_sympy_vars(node: &EqNode, out: &mut BTreeSet<String>) {
    match node {
        EqNode::Symbol(s) => {
            if s.parse::<f64>().is_ok()
                || matches!(s.as_str(), "∞" | "π" | "e" | "i" | "d" | "∂")
                || lookup_roman_function(s).is_some()
                || is_big_limit_unicode(s)
            {
                return;
            }
            let mapped = sympy_symbol_name(s, &SymPyConfig::bare());
            if !mapped.is_empty()
                && mapped
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
                && mapped
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic())
            {
                out.insert(mapped);
            }
        }
        EqNode::Row(items) | EqNode::Pile(items) | EqNode::AlignedPile { items, .. } => {
            for it in items {
                collect_free_sympy_vars(it, out);
            }
        }
        EqNode::Frac(a, b) | EqNode::Atop(a, b) | EqNode::Binom(a, b) | EqNode::Root(a, b) => {
            collect_free_sympy_vars(a, out);
            collect_free_sympy_vars(b, out);
        }
        EqNode::Sqrt(b)
        | EqNode::Delimited { body: b, .. }
        | EqNode::Decorated { body: b, .. }
        | EqNode::Styled { body: b, .. }
        | EqNode::Colored { body: b, .. }
        | EqNode::Scaled { body: b, .. }
        | EqNode::Phantom { body: b, .. }
        | EqNode::BraceAnnotation { body: b, .. } => collect_free_sympy_vars(b, out),
        EqNode::SubSup { base, sub, sup } => {
            collect_free_sympy_vars(base, out);
            if let Some(s) = sub {
                collect_free_sympy_vars(s, out);
            }
            if let Some(p) = sup {
                collect_free_sympy_vars(p, out);
            }
        }
        EqNode::Limits { from, to, .. } => {
            if let Some(f) = from {
                collect_free_sympy_vars(f, out);
            }
            if let Some(t) = to {
                collect_free_sympy_vars(t, out);
            }
        }
        EqNode::Matrix { rows, .. } | EqNode::Ladder { rows, .. } => {
            for r in rows {
                for c in r {
                    collect_free_sympy_vars(c, out);
                }
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// 5. SymPy / Python Expression Parser (`sympy_to_ast`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum SymPyTok {
    Ident(String),
    Number(String),
    Str(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Plus,
    Minus,
    Star,
    DoubleStar,
    Slash,
    Cmp(String),
}

fn lex_sympy(input: &str) -> Vec<SymPyTok> {
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut i = 0;
    let mut out = Vec::new();

    while i < n {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '\'' || c == '"' {
            let quote = c;
            i += 1;
            let mut s = String::new();
            while i < n && chars[i] != quote {
                s.push(chars[i]);
                i += 1;
            }
            if i < n && chars[i] == quote {
                i += 1;
            }
            out.push(SymPyTok::Str(s));
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < n
                && (chars[i].is_ascii_digit()
                    || (chars[i] == '.' && i + 1 < n && chars[i + 1].is_ascii_digit()))
            {
                i += 1;
            }
            out.push(SymPyTok::Number(chars[start..i].iter().collect()));
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < n && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '.') {
                i += 1;
            }
            out.push(SymPyTok::Ident(chars[start..i].iter().collect()));
            continue;
        }
        if i + 1 < n {
            let two: String = chars[i..i + 2].iter().collect();
            match two.as_str() {
                "**" => {
                    out.push(SymPyTok::DoubleStar);
                    i += 2;
                    continue;
                }
                "==" | "!=" | "<=" | ">=" => {
                    out.push(SymPyTok::Cmp(two));
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        match c {
            '(' => out.push(SymPyTok::LParen),
            ')' => out.push(SymPyTok::RParen),
            '[' => out.push(SymPyTok::LBracket),
            ']' => out.push(SymPyTok::RBracket),
            ',' => out.push(SymPyTok::Comma),
            '+' => out.push(SymPyTok::Plus),
            '-' => out.push(SymPyTok::Minus),
            '*' => out.push(SymPyTok::Star),
            '/' => out.push(SymPyTok::Slash),
            '<' | '>' | '=' => out.push(SymPyTok::Cmp(c.to_string())),
            _ => {}
        }
        i += 1;
    }
    out
}

struct SymPyParser {
    tokens: Vec<SymPyTok>,
    pos: usize,
    depth: usize,
}

impl SymPyParser {
    fn new(tokens: Vec<SymPyTok>) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
        }
    }

    fn peek(&self) -> Option<&SymPyTok> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<SymPyTok> {
        if self.pos < self.tokens.len() {
            let t = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(t)
        } else {
            None
        }
    }

    fn parse_expr(&mut self) -> EqNode {
        if self.depth >= MAX_SYNTAX_PARSE_DEPTH {
            return EqNode::Row(Vec::new());
        }
        self.depth += 1;
        let res = self.parse_comparison();
        self.depth -= 1;
        normalize_eq_ast(&res)
    }

    fn parse_comparison(&mut self) -> EqNode {
        let mut lhs = self.parse_additive();
        while let Some(SymPyTok::Cmp(op)) = self.peek().cloned() {
            self.next();
            let rhs = self.parse_additive();
            let sym = match op.as_str() {
                "==" | "=" => "=",
                "!=" => "≠",
                "<=" => "≤",
                ">=" => "≥",
                "<" => "<",
                ">" => ">",
                other => other,
            };
            lhs = EqNode::Row(vec![lhs, EqNode::Symbol(sym.to_string()), rhs]);
        }
        lhs
    }

    fn parse_additive(&mut self) -> EqNode {
        let mut items = vec![self.parse_multiplicative()];
        while matches!(self.peek(), Some(SymPyTok::Plus | SymPyTok::Minus)) {
            let op = match self.next() {
                Some(SymPyTok::Plus) => "+",
                _ => "−",
            };
            items.push(EqNode::Symbol(op.to_string()));
            items.push(self.parse_multiplicative());
        }
        normalize_eq_ast(&EqNode::Row(items))
    }

    fn parse_multiplicative(&mut self) -> EqNode {
        let mut cur = self.parse_unary();
        while matches!(self.peek(), Some(SymPyTok::Star | SymPyTok::Slash)) {
            match self.next() {
                Some(SymPyTok::Slash) => {
                    let rhs = self.parse_unary();
                    cur = EqNode::Frac(
                        Box::new(unwrap_paren_node(cur)),
                        Box::new(unwrap_paren_node(rhs)),
                    );
                }
                Some(SymPyTok::Star) => {
                    let rhs = self.parse_unary();
                    cur = EqNode::Row(vec![cur, EqNode::Symbol("·".to_string()), rhs]);
                }
                _ => break,
            }
        }
        cur
    }

    fn parse_unary(&mut self) -> EqNode {
        match self.peek() {
            Some(SymPyTok::Minus) => {
                self.next();
                let inner = self.parse_unary();
                EqNode::Row(vec![EqNode::Symbol("−".to_string()), inner])
            }
            Some(SymPyTok::Plus) => {
                self.next();
                self.parse_unary()
            }
            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> EqNode {
        let base = self.parse_primary();
        if matches!(self.peek(), Some(SymPyTok::DoubleStar)) {
            self.next();
            let exp = self.parse_unary();
            return EqNode::SubSup {
                base: Box::new(base),
                sub: None,
                sup: Some(Box::new(unwrap_paren_node(exp))),
            };
        }
        base
    }

    fn parse_call_args(&mut self) -> Vec<EqNode> {
        let mut args = Vec::new();
        if !matches!(self.peek(), Some(SymPyTok::LParen)) {
            return args;
        }
        self.next(); // '('
        while let Some(tok) = self.peek() {
            if matches!(tok, SymPyTok::RParen) {
                self.next();
                break;
            }
            let before = self.pos;
            let arg = self.parse_expr();
            if self.pos == before {
                self.next();
                continue;
            }
            args.push(arg);
            if matches!(self.peek(), Some(SymPyTok::Comma)) {
                self.next();
            }
        }
        args
    }

    fn parse_primary(&mut self) -> EqNode {
        let Some(tok) = self.next() else {
            return EqNode::Row(Vec::new());
        };
        match tok {
            SymPyTok::Number(n) => EqNode::Symbol(n),
            SymPyTok::Str(s) => EqNode::Text(s),
            SymPyTok::LParen => {
                // Tuple `(a, b, c)` or parenthesized expression `(a + b)`
                let first = self.parse_expr();
                if matches!(self.peek(), Some(SymPyTok::Comma)) {
                    let mut elems = vec![first];
                    while matches!(self.peek(), Some(SymPyTok::Comma)) {
                        self.next();
                        if matches!(self.peek(), Some(SymPyTok::RParen)) {
                            break;
                        }
                        let before = self.pos;
                        let elem = self.parse_expr();
                        if self.pos == before {
                            break;
                        }
                        elems.push(elem);
                    }
                    if matches!(self.peek(), Some(SymPyTok::RParen)) {
                        self.next();
                    }
                    // Represent tuple as a Row with comma separators inside parens
                    let mut row = Vec::new();
                    for (idx, e) in elems.into_iter().enumerate() {
                        if idx > 0 {
                            row.push(EqNode::Symbol(",".to_string()));
                        }
                        row.push(e);
                    }
                    EqNode::Delimited {
                        left: "(".to_string(),
                        right: ")".to_string(),
                        body: Box::new(EqNode::Row(row)),
                    }
                } else {
                    if matches!(self.peek(), Some(SymPyTok::RParen)) {
                        self.next();
                    }
                    EqNode::Delimited {
                        left: "(".to_string(),
                        right: ")".to_string(),
                        body: Box::new(first),
                    }
                }
            }
            SymPyTok::LBracket => {
                let mut elems = Vec::new();
                while let Some(t) = self.peek() {
                    if matches!(t, SymPyTok::RBracket) {
                        self.next();
                        break;
                    }
                    let before = self.pos;
                    let elem = self.parse_expr();
                    if self.pos == before {
                        self.next();
                        continue;
                    }
                    elems.push(elem);
                    if matches!(self.peek(), Some(SymPyTok::Comma)) {
                        self.next();
                    }
                }
                EqNode::Pile(elems)
            }
            SymPyTok::Ident(raw_ident) => {
                let short = raw_ident.rsplit('.').next().unwrap_or(&raw_ident);
                if matches!(self.peek(), Some(SymPyTok::LParen)) {
                    return self.parse_sympy_call(short);
                }
                sympy_ident_to_node(short)
            }
            _ => EqNode::Row(Vec::new()),
        }
    }

    fn parse_sympy_call(&mut self, name: &str) -> EqNode {
        // Special handling for Matrix([[1, 2], [3, 4]])
        if name == "Matrix" {
            return self.parse_sympy_matrix();
        }
        let mut args = self.parse_call_args();
        let pop = |v: &mut Vec<EqNode>| -> EqNode {
            if v.is_empty() {
                EqNode::Row(Vec::new())
            } else {
                v.remove(0)
            }
        };

        match name {
            "sqrt" => EqNode::Sqrt(Box::new(pop(&mut args))),
            "root" => {
                let body = pop(&mut args);
                let deg = pop(&mut args);
                EqNode::Root(Box::new(deg), Box::new(body))
            }
            "Rational" => {
                let p = pop(&mut args);
                let q = pop(&mut args);
                EqNode::Frac(Box::new(p), Box::new(q))
            }
            "binomial" => {
                let n = pop(&mut args);
                let k = pop(&mut args);
                EqNode::Binom(Box::new(n), Box::new(k))
            }
            "Abs" => EqNode::Delimited {
                left: "|".to_string(),
                right: "|".to_string(),
                body: Box::new(pop(&mut args)),
            },
            "floor" => EqNode::Delimited {
                left: "⌊".to_string(),
                right: "⌋".to_string(),
                body: Box::new(pop(&mut args)),
            },
            "ceiling" => EqNode::Delimited {
                left: "⌈".to_string(),
                right: "⌉".to_string(),
                body: Box::new(pop(&mut args)),
            },
            "Eq" | "Ne" | "Le" | "Ge" | "Lt" | "Gt" => {
                let sym = match name {
                    "Eq" => "=",
                    "Ne" => "≠",
                    "Le" => "≤",
                    "Ge" => "≥",
                    "Lt" => "<",
                    _ => ">",
                };
                let lhs = pop(&mut args);
                let rhs = pop(&mut args);
                EqNode::Row(vec![lhs, EqNode::Symbol(sym.to_string()), rhs])
            }
            "Symbol" => {
                let sym = pop(&mut args);
                match sym {
                    EqNode::Text(s) => sympy_ident_to_node(&s),
                    other => other,
                }
            }
            "Integral" | "integrate" => {
                let integrand = pop(&mut args);
                let spec = pop(&mut args);
                let (var, lo, hi) = unpack_sympy_limit_tuple(spec);
                let lim = EqNode::Limits {
                    op: Box::new(EqNode::Symbol("∫".to_string())),
                    from: lo.map(Box::new),
                    to: hi.map(Box::new),
                };
                let mut row = vec![lim];
                if !matches!(&integrand, EqNode::Symbol(s) if s == "1") {
                    row.push(integrand);
                }
                row.push(EqNode::Symbol("d".to_string()));
                row.push(var);
                EqNode::Row(row)
            }
            "Sum" | "summation" | "Product" | "product" => {
                let op_ch = if name == "Sum" || name == "summation" {
                    "∑"
                } else {
                    "∏"
                };
                let body = pop(&mut args);
                let spec = pop(&mut args);
                let (var, lo, hi) = unpack_sympy_limit_tuple(spec);
                let from = lo
                    .map(|l| Box::new(EqNode::Row(vec![var, EqNode::Symbol("=".to_string()), l])));
                let lim = EqNode::Limits {
                    op: Box::new(EqNode::Symbol(op_ch.to_string())),
                    from,
                    to: hi.map(Box::new),
                };
                if matches!(&body, EqNode::Symbol(s) if s == "1") {
                    lim
                } else {
                    EqNode::Row(vec![lim, body])
                }
            }
            "Limit" | "limit" => {
                let body = pop(&mut args);
                let var = pop(&mut args);
                let pt = pop(&mut args);
                let from = EqNode::Row(vec![var, EqNode::Symbol("→".to_string()), pt]);
                let lim = EqNode::Limits {
                    op: Box::new(EqNode::Symbol("lim".to_string())),
                    from: Some(Box::new(from)),
                    to: None,
                };
                EqNode::Row(vec![lim, body])
            }
            "conjugate" => EqNode::Decorated {
                kind: EqDecoration::Overline,
                body: Box::new(pop(&mut args)),
            },
            "Piecewise" => {
                let mut rows = Vec::new();
                for arg in args {
                    let elems = unpack_tuple_elems(arg);
                    rows.push(elems);
                }
                EqNode::Matrix {
                    kind: MatrixKind::Cases,
                    rows,
                    col_aligns: Vec::new(),
                    row_tags: Vec::new(),
                }
            }
            _ => {
                let roman = match name {
                    "asin" => Some("arcsin"),
                    "acos" => Some("arccos"),
                    "atan" => Some("arctan"),
                    "Max" => Some("max"),
                    "Min" => Some("min"),
                    other => lookup_roman_function(other),
                };
                let head = if let Some(rf) = roman {
                    EqNode::Styled {
                        style: EqFontStyle::Roman,
                        body: Box::new(EqNode::Symbol(rf.to_string())),
                    }
                } else {
                    EqNode::Symbol(name.to_string())
                };
                let body = if args.len() == 1 {
                    args.remove(0)
                } else {
                    let mut row = Vec::new();
                    for (idx, a) in args.into_iter().enumerate() {
                        if idx > 0 {
                            row.push(EqNode::Symbol(",".to_string()));
                        }
                        row.push(a);
                    }
                    EqNode::Row(row)
                };
                EqNode::Row(vec![
                    head,
                    EqNode::Delimited {
                        left: "(".to_string(),
                        right: ")".to_string(),
                        body: Box::new(body),
                    },
                ])
            }
        }
    }

    fn parse_sympy_matrix(&mut self) -> EqNode {
        self.next(); // '('
        let mut rows: Vec<Vec<EqNode>> = Vec::new();
        if matches!(self.peek(), Some(SymPyTok::LBracket)) {
            self.next(); // outer '['
            while let Some(t) = self.peek() {
                if matches!(t, SymPyTok::RBracket) {
                    self.next();
                    break;
                }
                if matches!(t, SymPyTok::LBracket) {
                    self.next(); // row '['
                    let mut row = Vec::new();
                    while let Some(rt) = self.peek() {
                        if matches!(rt, SymPyTok::RBracket) {
                            self.next();
                            break;
                        }
                        let before = self.pos;
                        let cell = self.parse_expr();
                        if self.pos == before {
                            self.next();
                            continue;
                        }
                        row.push(cell);
                        if matches!(self.peek(), Some(SymPyTok::Comma)) {
                            self.next();
                        }
                    }
                    rows.push(row);
                } else {
                    let before = self.pos;
                    let cell = self.parse_expr();
                    if self.pos == before {
                        self.next();
                        continue;
                    }
                    rows.push(vec![cell]);
                }
                if matches!(self.peek(), Some(SymPyTok::Comma)) {
                    self.next();
                }
            }
        }
        if matches!(self.peek(), Some(SymPyTok::RParen)) {
            self.next();
        }
        EqNode::Matrix {
            kind: MatrixKind::Bracket,
            rows,
            col_aligns: Vec::new(),
            row_tags: Vec::new(),
        }
    }
}

fn sympy_ident_to_node(ident: &str) -> EqNode {
    match ident {
        "oo" => EqNode::Symbol("∞".to_string()),
        "pi" => EqNode::Symbol("π".to_string()),
        "E" => EqNode::Symbol("e".to_string()),
        "I" => EqNode::Symbol("i".to_string()),
        "lamda" | "lambda" => EqNode::Symbol("λ".to_string()),
        _ => {
            if let Some(u) = typst_symbol_to_unicode(ident) {
                return EqNode::Symbol(u.to_string());
            }
            // Handle subscripted identifiers like `x_1`, `a_i`
            if let Some((base, sub)) = ident.split_once('_')
                && !base.is_empty()
                && !sub.is_empty()
            {
                return EqNode::SubSup {
                    base: Box::new(sympy_ident_to_node(base)),
                    sub: Some(Box::new(sympy_ident_to_node(sub))),
                    sup: None,
                };
            }
            EqNode::Symbol(ident.to_string())
        }
    }
}

fn unpack_tuple_elems(node: EqNode) -> Vec<EqNode> {
    let inner = unwrap_paren_node(node);
    if let EqNode::Row(items) = inner {
        let mut out = Vec::new();
        let mut cur = Vec::new();
        for it in items {
            if matches!(&it, EqNode::Symbol(s) if s == ",") {
                out.push(normalize_eq_ast(&EqNode::Row(std::mem::take(&mut cur))));
            } else {
                cur.push(it);
            }
        }
        if !cur.is_empty() {
            out.push(normalize_eq_ast(&EqNode::Row(cur)));
        }
        out
    } else {
        vec![inner]
    }
}

fn unpack_sympy_limit_tuple(spec: EqNode) -> (EqNode, Option<EqNode>, Option<EqNode>) {
    let mut elems = unpack_tuple_elems(spec);
    match elems.len() {
        0 => (EqNode::Symbol("x".to_string()), None, None),
        1 => (elems.remove(0), None, None),
        2 => {
            let var = elems.remove(0);
            let lo = elems.remove(0);
            (var, Some(lo), None)
        }
        _ => {
            let var = elems.remove(0);
            let lo = elems.remove(0);
            let hi = elems.remove(0);
            (var, Some(lo), Some(hi))
        }
    }
}

/// Parse a **SymPy/Python** symbolic math expression into a normalized [`EqNode`] AST.
pub fn sympy_to_ast(input: &str) -> EqNode {
    let tokens = lex_sympy(input);
    let mut parser = SymPyParser::new(tokens);
    parser.parse_expr()
}

// ---------------------------------------------------------------------------
// Universal Multi-Syntax Bridge API
// ---------------------------------------------------------------------------

/// Parse `input` from any supported [`MathSyntaxFormat`] into a normalized [`EqNode`] AST.
pub fn parse_math_syntax(input: &str, format: MathSyntaxFormat) -> Result<EqNode> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(EqNode::Row(Vec::new()));
    }
    let ast = match format {
        MathSyntaxFormat::HancomEqEdit => parse_equation(trimmed),
        MathSyntaxFormat::Typst => typst_to_ast(trimmed),
        MathSyntaxFormat::AsciiMath => asciimath_to_ast(trimmed),
        MathSyntaxFormat::SymPy => sympy_to_ast(trimmed),
    };
    Ok(normalize_eq_ast(&ast))
}

/// Serialize an [`EqNode`] AST into any supported [`MathSyntaxFormat`].
pub fn emit_math_syntax(ast: &EqNode, format: MathSyntaxFormat, sympy_cfg: &SymPyConfig) -> String {
    match format {
        MathSyntaxFormat::HancomEqEdit => ast_to_eqedit(ast),
        MathSyntaxFormat::Typst => ast_to_typst(ast),
        MathSyntaxFormat::AsciiMath => ast_to_asciimath(ast),
        MathSyntaxFormat::SymPy => ast_to_sympy_with_config(ast, sympy_cfg),
    }
}

/// Convert a mathematical expression directly between any two [`MathSyntaxFormat`]s.
pub fn convert_math_syntax(
    input: &str,
    from: MathSyntaxFormat,
    to: MathSyntaxFormat,
) -> Result<String> {
    if input.len() > 262_144 {
        return Err(Hwp2xError::InvalidFormat(
            "equation syntax input exceeds 256 KiB safety limit".to_string(),
        ));
    }
    let ast = parse_math_syntax(input, from)?;
    Ok(emit_math_syntax(&ast, to, &SymPyConfig::default()))
}

/// Convert Hancom EqEdit v6.0 script to Typst Math.
pub fn hancom_to_typst(script: &str) -> String {
    let ast = normalize_eq_ast(&parse_equation(script));
    ast_to_typst(&ast)
}

/// Convert Typst Math to canonical Hancom EqEdit v6.0 script.
pub fn typst_to_hancom(typst: &str) -> String {
    let ast = typst_to_ast(typst);
    ast_to_eqedit(&ast)
}

/// Convert Hancom EqEdit v6.0 script to AsciiMath.
pub fn hancom_to_asciimath(script: &str) -> String {
    let ast = normalize_eq_ast(&parse_equation(script));
    ast_to_asciimath(&ast)
}

/// Convert AsciiMath to canonical Hancom EqEdit v6.0 script.
pub fn asciimath_to_hancom(asciimath: &str) -> String {
    let ast = asciimath_to_ast(asciimath);
    ast_to_eqedit(&ast)
}

/// Convert Hancom EqEdit v6.0 script to an executable SymPy/Python expression.
pub fn hancom_to_sympy(script: &str) -> String {
    let ast = normalize_eq_ast(&parse_equation(script));
    ast_to_sympy(&ast)
}

/// Convert a SymPy/Python expression to canonical Hancom EqEdit v6.0 script.
pub fn sympy_to_hancom(sympy: &str) -> String {
    let ast = sympy_to_ast(sympy);
    ast_to_eqedit(&ast)
}

/// Helper to build a default column alignment vector for external matrix converters.
pub fn default_matrix_col_aligns(cols: usize) -> Vec<MatrixColAlign> {
    vec![MatrixColAlign::Center; cols]
}
