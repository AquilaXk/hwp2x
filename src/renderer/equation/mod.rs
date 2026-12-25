//! Complete Hancom Equation Script v6.0 parser, math-axis box layout engine,
//! and Paint IR v1 (`PaintOp`) / v2 (`PaintCommand`, `LayerNode`) emitter.
//!
//! Modular architecture:
//! - [`lexer`]: Tokenizer supporting Hancom Equation Script v6.0, LaTeX compat aliases,
//!   quoted strings, spacing shorthands, and PUA normalization.
//! - [`symbols`]: Complete Greek (upper/lower/variants), big operators, integrals, arrows,
//!   relations, sets, logic, calculus, Roman functions, math alphabets (`ℝℤℕℚℂ`), and colors.
//! - [`parser`]: Recursive-descent AST parser with 85+ keywords and max-depth 64 DoS guard.
//! - [`layout`]: Math-axis box layout engine preserving exact existing visual parity while
//!   supporting fractions, binomials, pre-scripts, matrices, eqalign, cases, piles, ladder,
//!   benzene rings, color, scale, phantom, and all 16+ decorations.
//! - [`render`]: Auto-sizing vector delimiters, `offset_ops`, and Paint IR v2 emission.

pub mod bridge;
pub mod engine_pro;
pub mod layout;
pub mod lexer;
pub mod parser;
pub mod render;
pub mod render_pro2;
pub mod symbols;
pub mod visual_pro;

#[cfg(test)]
mod tests;

use crate::paint::PaintOp;
use crate::units::ColorRef;

pub use layout::{layout_equation, layout_node};
pub use lexer::tokenize;
pub use parser::{MAX_PARSE_DEPTH, parse_equation};
pub use render::{
    draw_delimiter, draw_horizontal_brace, layout_equation_to_commands, layout_equation_to_layer,
    offset_ops, render_equation_to_paint,
};
pub use symbols::{
    apply_math_alphabet, lookup_math_symbol, lookup_roman_function, normalize_hancom_pua,
    parse_eq_color,
};

/// Text/accent decorations supported by Hancom Equation Script v6.0 (all 16+ decorations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqDecoration {
    Hat,
    Bar,
    Vec,
    Tilde,
    Dot,
    Ddot,
    Under,
    Underline,
    Overline,
    Box,
    Check,
    Acute,
    Grave,
    Breve,
    Arch,
    Dyad,
    Cancel,
    Prime,
    Dprime,
    Tprime,
}

/// All 8 font style modifiers in Hancom Equation Script v6.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqFontStyle {
    Default,
    Bold,
    Roman,
    Italic,
    SansSerif,
    Monospace,
    Calligraphic,
    Fraktur,
    Blackboard,
}

/// Matrix / aligned block presentation kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixKind {
    Plain,
    Paren,
    Bracket,
    Brace,
    Det,
    Cases,
    EqAlign,
    /// Multi-line aligned equations with automatic `(1)`, `(2)`, ... right-aligned numbering.
    EqAlignNumbered,
}

/// Per-column horizontal alignment for matrices and arrays (`l`, `c`, `r`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixColAlign {
    Left,
    Center,
    Right,
}

/// Horizontal alignment for vertical piles (`PILE`/`COL`, `LPILE`/`LCOL`, `RPILE`/`RCOL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PileAlign {
    Center,
    Left,
    Right,
}

/// Phantom invisibility mode (`PHANTOM`, `HPHANTOM`, `VPHANTOM`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhantomKind {
    Full,
    Horizontal,
    Vertical,
}

/// Aromatic ring interior rendering style for `BENZENE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BenzeneStyle {
    #[default]
    AlternatingBonds,
    Circle,
}

/// Interior rendering style for generalized chemical rings (`RING`, `HEXAGON`, `CYCLO`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChemRingStyle {
    #[default]
    Plain,
    AlternatingBonds,
    Circle,
}

/// Direction and shaft style for extensible labeled arrows (`XARROW`, `XRIGHTARROW`, `XLEFTARROW`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtArrowDir {
    Right,
    Left,
    LeftRight,
    DoubleRight,
    DoubleLeft,
    DoubleLeftRight,
}

/// Parsed AST node for Hancom Equation Script v6.0.
#[derive(Debug, Clone, PartialEq)]
pub enum EqNode {
    Symbol(String),
    Text(String),
    Space {
        em: f64,
    },
    Row(Vec<EqNode>),
    Frac(Box<EqNode>, Box<EqNode>),
    Atop(Box<EqNode>, Box<EqNode>),
    Binom(Box<EqNode>, Box<EqNode>),
    Sqrt(Box<EqNode>),
    Root(Box<EqNode>, Box<EqNode>),
    SubSup {
        base: Box<EqNode>,
        sub: Option<Box<EqNode>>,
        sup: Option<Box<EqNode>>,
    },
    PreScript {
        base: Box<EqNode>,
        lsub: Option<Box<EqNode>>,
        lsup: Option<Box<EqNode>>,
    },
    Limits {
        op: Box<EqNode>,
        from: Option<Box<EqNode>>,
        to: Option<Box<EqNode>>,
    },
    Rel {
        op: Box<EqNode>,
        over: Option<Box<EqNode>>,
        under: Option<Box<EqNode>>,
    },
    /// Stretchable curly brace (`OVERBRACE` / `UNDERBRACE`) with optional top/bottom annotation.
    BraceAnnotation {
        over: bool,
        body: Box<EqNode>,
        annotation: Option<Box<EqNode>>,
    },
    /// Extensible labeled horizontal arrow (`XARROW`, `XRIGHTARROW`, `XLEFTARROW`, `XLEFTRIGHTARROW`).
    ExtArrow {
        dir: ExtArrowDir,
        over: Option<Box<EqNode>>,
        under: Option<Box<EqNode>>,
    },
    Delimited {
        left: String,
        right: String,
        body: Box<EqNode>,
    },
    Matrix {
        kind: MatrixKind,
        rows: Vec<Vec<EqNode>>,
        /// Optional per-column alignments parsed from `[lcr]` / `{lcr}` column specifiers.
        col_aligns: Vec<MatrixColAlign>,
        /// Optional right-aligned equation tag per row (e.g. `Some("(1)")`, `Some("")` for suppressed).
        row_tags: Vec<Option<String>>,
    },
    Pile(Vec<EqNode>),
    AlignedPile {
        align: PileAlign,
        items: Vec<EqNode>,
    },
    LongDiv(Box<EqNode>, Box<EqNode>),
    Ladder {
        synthetic: bool,
        rows: Vec<Vec<EqNode>>,
    },
    Benzene {
        style: BenzeneStyle,
        /// Substituents keyed by 1-based vertex index (`1..=6` clockwise from top).
        substituents: Vec<(u8, EqNode)>,
    },
    /// Generalized chemical ring primitive (`RING`, `HEXAGON`, `CYCLO`) with `3..=8` vertices.
    ChemRing {
        sides: u8,
        style: ChemRingStyle,
        /// Substituents keyed by 1-based vertex index (`1..=sides` clockwise from top).
        substituents: Vec<(u8, EqNode)>,
    },
    Decorated {
        kind: EqDecoration,
        body: Box<EqNode>,
    },
    Styled {
        style: EqFontStyle,
        body: Box<EqNode>,
    },
    Colored {
        color: ColorRef,
        body: Box<EqNode>,
    },
    Scaled {
        scale: f64,
        body: Box<EqNode>,
    },
    Phantom {
        kind: PhantomKind,
        body: Box<EqNode>,
    },
}

/// Positioned math-axis layout box with Paint IR v1 operations.
#[derive(Debug, Clone)]
pub struct EqLayoutBox {
    pub width: f64,
    pub height: f64,
    pub baseline: f64,
    pub ops: Vec<PaintOp>,
}
