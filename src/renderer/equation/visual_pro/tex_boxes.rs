//! Knuth TeX Appendix G 8-style math sizing engine, 8x8 atom spacing matrix,
//! and italic-correction / optical super- and subscript kerning.
//!
//! Pure, deterministic, 100% WASM-safe Rust with zero `unsafe` and zero `std::time`.

use crate::model::BorderLineKind;
use crate::paint::{PaintOp, PathCmd};
use crate::renderer::equation::render::offset_ops;
use crate::renderer::equation::symbols::{
    apply_math_alphabet, is_integral_glyph, is_stacked_limit_glyph,
};
use crate::renderer::equation::{EqFontStyle, EqLayoutBox, EqNode, PhantomKind, parse_equation};
use crate::units::ColorRef;

const TEX_MATH_FONT_SERIF: &str = "'STIX Two Math', 'Cambria Math', 'Noto Serif KR', serif";
const TEX_MATH_FONT_SANS: &str = "'Noto Sans', 'Liberation Sans', 'Noto Sans KR', sans-serif";
const TEX_MATH_FONT_MONO: &str = "'DejaVu Sans Mono', 'Noto Sans Mono', monospace";

/// The 8 canonical TeX math styles from Knuth's *The TeXbook*, Chapter 17 & Appendix G.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathStyle {
    /// Display style (`D`): full size, stacked big-op limits, generous fraction shifts.
    Display,
    /// Cramped display style (`D'`): full size, lowered superscripts (e.g. under display radical).
    DisplayCramped,
    /// Text style (`T`): inline full size, side limits, tighter fraction shifts.
    Text,
    /// Cramped text style (`T'`): inline full size, lowered superscripts (e.g. display denominator).
    TextCramped,
    /// Script style (`S`): first-level sub/superscript (~70% optical scale).
    Script,
    /// Cramped script style (`S'`): first-level cramped (subscripts, text denominators).
    ScriptCramped,
    /// Scriptscript style (`SS`): second-level+ sub/superscript (~50% optical scale).
    ScriptScript,
    /// Cramped scriptscript style (`SS'`): deepest cramped style.
    ScriptScriptCramped,
}

impl MathStyle {
    /// All 8 TeX styles in canonical order.
    pub const ALL: [Self; 8] = [
        Self::Display,
        Self::DisplayCramped,
        Self::Text,
        Self::TextCramped,
        Self::Script,
        Self::ScriptCramped,
        Self::ScriptScript,
        Self::ScriptScriptCramped,
    ];

    /// TeX cramping transition (`D -> D'`, `T -> T'`, `S -> S'`, `SS -> SS'`).
    #[inline]
    pub const fn cramp(self) -> Self {
        match self {
            Self::Display | Self::DisplayCramped => Self::DisplayCramped,
            Self::Text | Self::TextCramped => Self::TextCramped,
            Self::Script | Self::ScriptCramped => Self::ScriptCramped,
            Self::ScriptScript | Self::ScriptScriptCramped => Self::ScriptScriptCramped,
        }
    }

    /// Returns `true` for cramped styles (`D'`, `T'`, `S'`, `SS'`).
    #[inline]
    pub const fn is_cramped(self) -> bool {
        matches!(
            self,
            Self::DisplayCramped
                | Self::TextCramped
                | Self::ScriptCramped
                | Self::ScriptScriptCramped
        )
    }

    /// Returns `true` for display styles (`D`, `D'`).
    #[inline]
    pub const fn is_display(self) -> bool {
        matches!(self, Self::Display | Self::DisplayCramped)
    }

    /// Returns `true` for script or scriptscript styles (`S`, `S'`, `SS`, `SS'`).
    ///
    /// Used by the TeX spacing matrix to suppress non-script `(thin)`, `(med)`, `(thick)` spaces.
    #[inline]
    pub const fn is_script_or_smaller(self) -> bool {
        matches!(
            self,
            Self::Script | Self::ScriptCramped | Self::ScriptScript | Self::ScriptScriptCramped
        )
    }

    /// Appendix G Rule 15a: style used for fraction numerators.
    ///
    /// - `D -> T`, `D' -> T'`
    /// - `T -> S`, `T' -> S'`
    /// - `S | SS -> SS`, `S' | SS' -> SS'`
    #[inline]
    pub const fn numerator_style(self) -> Self {
        match self {
            Self::Display => Self::Text,
            Self::DisplayCramped => Self::TextCramped,
            Self::Text => Self::Script,
            Self::TextCramped => Self::ScriptCramped,
            Self::Script | Self::ScriptScript => Self::ScriptScript,
            Self::ScriptCramped | Self::ScriptScriptCramped => Self::ScriptScriptCramped,
        }
    }

    /// Appendix G Rule 15a: style used for fraction denominators (always cramped).
    ///
    /// - `D | D' -> T'`
    /// - `T | T' -> S'`
    /// - `S | S' | SS | SS' -> SS'`
    #[inline]
    pub const fn denominator_style(self) -> Self {
        match self {
            Self::Display | Self::DisplayCramped => Self::TextCramped,
            Self::Text | Self::TextCramped => Self::ScriptCramped,
            Self::Script | Self::ScriptCramped | Self::ScriptScript | Self::ScriptScriptCramped => {
                Self::ScriptScriptCramped
            }
        }
    }

    /// Appendix G Rule 18: style used for superscripts.
    ///
    /// - `D | T -> S`
    /// - `D' | T' -> S'`
    /// - `S | SS -> SS`
    /// - `S' | SS' -> SS'`
    #[inline]
    pub const fn superscript_style(self) -> Self {
        match self {
            Self::Display | Self::Text => Self::Script,
            Self::DisplayCramped | Self::TextCramped => Self::ScriptCramped,
            Self::Script | Self::ScriptScript => Self::ScriptScript,
            Self::ScriptCramped | Self::ScriptScriptCramped => Self::ScriptScriptCramped,
        }
    }

    /// Appendix G Rule 18: style used for subscripts (always cramped).
    ///
    /// - `D | D' | T | T' -> S'`
    /// - `S | S' | SS | SS' -> SS'`
    #[inline]
    pub const fn subscript_style(self) -> Self {
        match self {
            Self::Display | Self::DisplayCramped | Self::Text | Self::TextCramped => {
                Self::ScriptCramped
            }
            Self::Script | Self::ScriptCramped | Self::ScriptScript | Self::ScriptScriptCramped => {
                Self::ScriptScriptCramped
            }
        }
    }

    /// Appendix G Rule 11: style used for the radicand inside a square/nth root (cramped).
    #[inline]
    pub const fn radical_style(self) -> Self {
        self.cramp()
    }

    /// Appendix G Rule 9: style used for overline body (cramped).
    #[inline]
    pub const fn overline_style(self) -> Self {
        self.cramp()
    }

    /// Computer Modern / OpenType MATH optical scale factor relative to text size.
    #[inline]
    pub const fn size_factor(self) -> f64 {
        match self {
            Self::Display | Self::DisplayCramped | Self::Text | Self::TextCramped => 1.0,
            Self::Script | Self::ScriptCramped => 0.70,
            Self::ScriptScript | Self::ScriptScriptCramped => 0.50,
        }
    }

    /// Resolved font size in pixels for this style, respecting a readable 5px optical floor.
    #[inline]
    pub fn font_size_px(self, base_font_size_px: f64) -> f64 {
        let base = base_font_size_px.max(5.0);
        (base * self.size_factor()).max(5.0)
    }

    /// One math unit (`1 mu = 1/18 quad = font_size / 18`) in pixels for this style.
    #[inline]
    pub fn mu_px(self, base_font_size_px: f64) -> f64 {
        self.font_size_px(base_font_size_px) / 18.0
    }
}

/// TeX Appendix G math font dimension parameters (`sigma` / `xi` constants) scaled to pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TexMathMetrics {
    /// Active font size in pixels (`em`).
    pub em: f64,
    /// `sigma_5`: x-height (`~0.431 em`).
    pub x_height: f64,
    /// `sigma_22`: height of the math axis above baseline (`~0.25 em`).
    pub axis_height: f64,
    /// `xi_8`: default fraction/radical rule thickness (`~0.04 em`, clamped >= 0.75px).
    pub rule_thickness: f64,
    /// `sigma_8`: numerator upward shift in display style.
    pub num_shift_display: f64,
    /// `sigma_9`: numerator upward shift in non-display styles.
    pub num_shift_text: f64,
    /// `sigma_11`: denominator downward shift in display style.
    pub den_shift_display: f64,
    /// `sigma_12`: denominator downward shift in non-display styles.
    pub den_shift_text: f64,
    /// `sigma_13`: superscript upward shift in uncrampted display style.
    pub sup_shift_display: f64,
    /// `sigma_14`: superscript upward shift in uncrampted non-display style.
    pub sup_shift_normal: f64,
    /// `sigma_15`: superscript upward shift in cramped styles (lower than `sup_shift_normal`).
    pub sup_shift_cramped: f64,
    /// `sigma_16`: subscript downward shift when no superscript is present.
    pub sub_shift_alone: f64,
    /// `sigma_17`: subscript downward shift when paired with a superscript.
    pub sub_shift_with_sup: f64,
    /// `sigma_18`: minimum superscript drop from base ascent.
    pub sup_drop: f64,
    /// `sigma_19`: minimum subscript drop below base descent.
    pub sub_drop: f64,
    /// `\scriptspace`: trailing horizontal breathing room after a script (~0.05 em).
    pub script_space: f64,
}

impl TexMathMetrics {
    /// Compute Computer Modern / STIX-calibrated Appendix G metrics for `base_font_size_px` & `style`.
    pub fn for_style(base_font_size_px: f64, style: MathStyle) -> Self {
        let em = style.font_size_px(base_font_size_px);
        Self {
            em,
            x_height: em * 0.431,
            axis_height: em * 0.250,
            rule_thickness: (em * 0.045).max(0.75),
            num_shift_display: em * 0.677,
            num_shift_text: em * 0.394,
            den_shift_display: em * 0.686,
            den_shift_text: em * 0.345,
            sup_shift_display: em * 0.413,
            sup_shift_normal: em * 0.363,
            sup_shift_cramped: em * 0.289,
            sub_shift_alone: em * 0.150,
            sub_shift_with_sup: em * 0.247,
            sup_drop: em * 0.386,
            sub_drop: em * 0.050,
            script_space: (em * 0.05).max(0.5),
        }
    }

    /// Select `sigma_13` / `sigma_14` / `sigma_15` per Appendix G Rule 18c.
    #[inline]
    pub const fn active_sup_shift(&self, style: MathStyle) -> f64 {
        if style.is_cramped() {
            self.sup_shift_cramped
        } else if style.is_display() {
            self.sup_shift_display
        } else {
            self.sup_shift_normal
        }
    }
}

/// The 8 TeX math atom classes from *The TeXbook*, Chapter 18 (p. 170).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathAtomClass {
    /// Ordinary symbol (variables, numbers, Greek letters).
    Ord,
    /// Large operator (`∑`, `∏`, `∫`, `lim`, `sin`, `cos`, `log`).
    Op,
    /// Binary operator (`+`, `-`, `±`, `×`, `·`, `÷`, `∪`, `∩`).
    Bin,
    /// Relation (`=`, `≠`, `≤`, `≥`, `<`, `>`, `≈`, `∈`, `→`, `⇒`).
    Rel,
    /// Opening delimiter (`(`, `[`, `{`, `⟨`, `⌊`, `⌈`).
    Open,
    /// Closing delimiter (`)`, `]`, `}`, `⟩`, `⌋`, `⌉`).
    Close,
    /// Punctuation (`,`, `;`, `:`).
    Punct,
    /// Inner subformula (delimited `\left...\right` groups, fractions).
    Inner,
}

/// Inter-atom math glue entry in the TeXbook p. 170 spacing matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Muskip {
    /// `0 mu` (no space).
    None,
    /// `3 mu` (`\thinmuskip`) applied in **all** 8 styles including `S`/`SS`.
    Thin,
    /// `(3 mu)` applied only in Display/Text styles (`D`, `D'`, `T`, `T'`); `0` in scripts.
    ThinNonScript,
    /// `(4 mu)` (`\medmuskip`) applied only in Display/Text styles; `0` in scripts.
    MedNonScript,
    /// `(5 mu)` (`\thickmuskip`) applied only in Display/Text styles; `0` in scripts.
    ThickNonScript,
}

impl Muskip {
    /// Resolve glue amount in `mu` (`1/18 em`) for the active [`MathStyle`].
    #[inline]
    pub const fn resolve_mu(self, style: MathStyle) -> f64 {
        match self {
            Self::None => 0.0,
            Self::Thin => 3.0,
            Self::ThinNonScript => {
                if style.is_script_or_smaller() {
                    0.0
                } else {
                    3.0
                }
            }
            Self::MedNonScript => {
                if style.is_script_or_smaller() {
                    0.0
                } else {
                    4.0
                }
            }
            Self::ThickNonScript => {
                if style.is_script_or_smaller() {
                    0.0
                } else {
                    5.0
                }
            }
        }
    }

    /// Resolve glue amount in pixels for the active [`MathStyle`] and base font size.
    #[inline]
    pub fn resolve_px(self, style: MathStyle, base_font_size_px: f64) -> f64 {
        self.resolve_mu(style) * style.mu_px(base_font_size_px)
    }
}

/// Exact Knuth *The TeXbook* Chapter 18 (p. 170) 8x8 inter-atom spacing table.
///
/// Entries marked `*` (impossible after Appendix G Rules 5 & 6 `Bin -> Ord` demotion)
/// safely return [`Muskip::None`].
pub const fn atom_spacing(left: MathAtomClass, right: MathAtomClass) -> Muskip {
    use MathAtomClass::{Bin, Close, Inner, Op, Open, Ord, Punct, Rel};
    use Muskip::{MedNonScript, None, ThickNonScript, Thin, ThinNonScript};

    match (left, right) {
        // Row 0: Ord
        (Ord, Ord | Open | Close | Punct) => None,
        (Ord, Op) => Thin,
        (Ord, Bin) => MedNonScript,
        (Ord, Rel) => ThickNonScript,
        (Ord, Inner) => ThinNonScript,

        // Row 1: Op
        (Op, Ord | Op) => Thin,
        (Op, Rel) => ThickNonScript,
        (Op, Inner) => ThinNonScript,
        (Op, Bin | Open | Close | Punct) => None,

        // Row 2: Bin
        (Bin, Ord | Op | Open | Inner) => MedNonScript,
        (Bin, Bin | Rel | Close | Punct) => None,

        // Row 3: Rel
        (Rel, Ord | Op | Open | Inner) => ThickNonScript,
        (Rel, Bin | Rel | Close | Punct) => None,

        // Row 4: Open
        (Open, _) => None,

        // Row 5: Close
        (Close, Ord | Open | Close | Punct) => None,
        (Close, Op) => Thin,
        (Close, Bin) => MedNonScript,
        (Close, Rel) => ThickNonScript,
        (Close, Inner) => ThinNonScript,

        // Row 6: Punct
        (Punct, Bin) => None,
        (Punct, Ord | Op | Rel | Open | Close | Punct | Inner) => ThinNonScript,

        // Row 7: Inner
        (Inner, Op) => Thin,
        (Inner, Bin) => MedNonScript,
        (Inner, Rel) => ThickNonScript,
        (Inner, Close) => None,
        (Inner, Ord | Open | Punct | Inner) => ThinNonScript,
    }
}

/// Apply Knuth Appendix G Rules 5 & 6 to demote unary or trailing `Bin` atoms to `Ord`.
///
/// - Rule 5: A `Bin` at the beginning of a math list, or preceded by `Bin`, `Op`, `Rel`,
///   `Open`, or `Punct`, becomes `Ord` (e.g. `-x`, `= -b`, `(-a)`).
/// - Rule 6: A `Bin` at the end of a math list, or followed by `Rel`, `Close`, or `Punct`,
///   becomes `Ord` (e.g. `(+)`).
pub fn resolve_atom_classes(raw: &[MathAtomClass]) -> Vec<MathAtomClass> {
    let mut resolved = raw.to_vec();
    for i in 0..resolved.len() {
        if resolved[i] != MathAtomClass::Bin {
            continue;
        }
        let demote_from_left = if i == 0 {
            true
        } else {
            matches!(
                resolved[i - 1],
                MathAtomClass::Bin
                    | MathAtomClass::Op
                    | MathAtomClass::Rel
                    | MathAtomClass::Open
                    | MathAtomClass::Punct
            )
        };
        let demote_from_right = if i + 1 >= resolved.len() {
            true
        } else {
            matches!(
                resolved[i + 1],
                MathAtomClass::Rel | MathAtomClass::Close | MathAtomClass::Punct
            )
        };
        if demote_from_left || demote_from_right {
            resolved[i] = MathAtomClass::Ord;
        }
    }
    resolved
}

/// Classify a rendered symbol string into its TeX [`MathAtomClass`].
pub fn classify_symbol(sym: &str) -> MathAtomClass {
    let s = sym.trim();
    if s.is_empty() {
        return MathAtomClass::Ord;
    }
    if is_integral_glyph(s) || is_stacked_limit_glyph(s) {
        return MathAtomClass::Op;
    }
    if matches!(
        s,
        "sin"
            | "cos"
            | "tan"
            | "cot"
            | "sec"
            | "csc"
            | "arcsin"
            | "arccos"
            | "arctan"
            | "sinh"
            | "cosh"
            | "tanh"
            | "coth"
            | "log"
            | "ln"
            | "lg"
            | "exp"
            | "det"
            | "dim"
            | "gcd"
            | "lcm"
            | "hom"
            | "ker"
            | "arg"
            | "Pr"
            | "mod"
            | "inf"
    ) {
        return MathAtomClass::Op;
    }
    if matches!(
        s,
        "+" | "-"
            | "−"
            | "±"
            | "∓"
            | "×"
            | "·"
            | "÷"
            | "∗"
            | "*"
            | "⋆"
            | "∘"
            | "•"
            | "⊕"
            | "⊖"
            | "⊗"
            | "⊘"
            | "⊙"
            | "∖"
            | "∧"
            | "∨"
            | "⊔"
            | "⊓"
            | "†"
            | "‡"
            | "⨿"
            | "≀"
    ) {
        return MathAtomClass::Bin;
    }
    if matches!(
        s,
        "=" | "≠"
            | "<"
            | ">"
            | "≤"
            | "≥"
            | "≈"
            | "≡"
            | "∼"
            | "≃"
            | "≅"
            | "∝"
            | "≪"
            | "≫"
            | "≺"
            | "≻"
            | "≼"
            | "≽"
            | "⊥"
            | "∥"
            | "∣"
            | "∤"
            | "⊨"
            | "⊢"
            | "⊣"
            | "≍"
            | "≐"
            | "∈"
            | "∉"
            | "∋"
            | "⊂"
            | "⊃"
            | "⊆"
            | "⊇"
            | "⊈"
            | "⊉"
            | "⊏"
            | "⊐"
            | "⊑"
            | "⊒"
            | "→"
            | "←"
            | "↔"
            | "⇒"
            | "⇐"
            | "⇔"
            | "⟹"
            | "⟸"
            | "⟺"
            | "↦"
            | "⟶"
            | "⟵"
            | "⟷"
            | "≮"
            | "≯"
            | "≰"
            | "≱"
            | "≢"
            | "≉"
    ) {
        return MathAtomClass::Rel;
    }
    if matches!(s, "(" | "[" | "{" | "⟨" | "⌊" | "⌈") {
        return MathAtomClass::Open;
    }
    if matches!(s, ")" | "]" | "}" | "⟩" | "⌋" | "⌉") {
        return MathAtomClass::Close;
    }
    if matches!(s, "," | ";" | ":") {
        return MathAtomClass::Punct;
    }
    MathAtomClass::Ord
}

/// Classify any [`EqNode`] into its outer TeX [`MathAtomClass`].
pub fn classify_eq_node(node: &EqNode) -> MathAtomClass {
    match node {
        EqNode::Symbol(s) => classify_symbol(s),
        EqNode::Text(_) | EqNode::Space { .. } | EqNode::Sqrt(_) | EqNode::Root(_, _) => {
            MathAtomClass::Ord
        }
        EqNode::Limits { .. } => MathAtomClass::Op,
        EqNode::Rel { .. } | EqNode::ExtArrow { .. } => MathAtomClass::Rel,
        EqNode::Frac(_, _)
        | EqNode::Atop(_, _)
        | EqNode::Binom(_, _)
        | EqNode::Delimited { .. }
        | EqNode::Matrix { .. } => MathAtomClass::Inner,
        EqNode::SubSup { base, .. }
        | EqNode::PreScript { base, .. }
        | EqNode::Decorated { body: base, .. }
        | EqNode::Styled { body: base, .. }
        | EqNode::Colored { body: base, .. }
        | EqNode::Scaled { body: base, .. }
        | EqNode::Phantom { body: base, .. }
        | EqNode::BraceAnnotation { body: base, .. } => classify_eq_node(base),
        EqNode::Row(items) => items.first().map_or(MathAtomClass::Ord, classify_eq_node),
        EqNode::Pile(_)
        | EqNode::AlignedPile { .. }
        | EqNode::LongDiv(_, _)
        | EqNode::Ladder { .. }
        | EqNode::Benzene { .. }
        | EqNode::ChemRing { .. } => MathAtomClass::Ord,
    }
}

/// Optical italic correction in `em` units for mathematical glyphs.
///
/// Italic glyphs lean forward into the next cell; superscripts shift right by this
/// overhang while subscripts can tuck underneath it. Integral glyphs (`∫`) have
/// a pronounced italic correction so upper limits clear the top hook.
pub fn italic_correction_em(ch: char, is_italic: bool) -> f64 {
    if matches!(ch, '∫' | '∬' | '∭' | '∮' | '∯' | '∰') {
        return 0.28;
    }
    if !is_italic {
        return 0.0;
    }
    match ch {
        'f' => 0.19,
        'F' | 'P' | 'T' | 'V' | 'W' | 'Y' => 0.16,
        'j' | 'p' | 'y' => 0.10,
        'd' | 'h' | 'k' | 'l' | 'b' | 't' => 0.07,
        'r' | 'v' | 'w' | 'x' | 'z' => 0.09,
        'Γ' | 'Υ' | 'Ψ' => 0.14,
        'γ' | 'ν' | 'χ' | 'ψ' | 'φ' => 0.09,
        c if c.is_ascii_alphabetic() => 0.06,
        _ => 0.0,
    }
}

/// Optical super- or subscript horizontal kerning adjustment in `em` units.
///
/// Positive values push the script right; negative values tuck a subscript optically
/// beneath an overhanging base stroke (`f`, `P`, `T`, `V`, `W`, `Y`, `∫`).
pub fn optical_script_kern_em(base_char: char, is_sup: bool, is_italic: bool) -> f64 {
    if is_sup {
        let ic = italic_correction_em(base_char, is_italic);
        match base_char {
            'A' | 'L' => ic - 0.06,
            _ => ic,
        }
    } else {
        match base_char {
            '∫' | '∬' | '∭' | '∮' => -0.20,
            'V' | 'W' | 'Y' | 'T' | 'P' | 'F' if is_italic => -0.14,
            'V' | 'W' | 'Y' | 'T' | 'P' | 'F' => -0.09,
            'f' if is_italic => -0.11,
            'r' | 'v' | 'w' if is_italic => -0.06,
            _ => 0.0,
        }
    }
}

/// Computed optical placement for superscript and/or subscript attached to a base box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubSupPlacement {
    /// Horizontal offset of the superscript from the base box origin.
    pub sup_x: f64,
    /// Vertical shift of the superscript baseline **above** the base baseline (positive = up).
    pub sup_shift_up: f64,
    /// Horizontal offset of the subscript from the base box origin.
    pub sub_x: f64,
    /// Vertical shift of the subscript baseline **below** the base baseline (positive = down).
    pub sub_shift_down: f64,
    /// Combined width of base + scripts + `\scriptspace`.
    pub total_width: f64,
    /// Combined ascent above the main baseline.
    pub total_ascent: f64,
    /// Combined descent below the main baseline.
    pub total_descent: f64,
}

/// Input dimensions for [`compute_subsup_placement`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubSupInput {
    pub base_width: f64,
    pub base_ascent: f64,
    pub base_descent: f64,
    pub base_char: Option<char>,
    pub base_is_italic: bool,
    pub sup_size: Option<(f64, f64, f64)>, // (width, ascent, descent)
    pub sub_size: Option<(f64, f64, f64)>, // (width, ascent, descent)
}

/// Compute exact TeX Appendix G Rule 18 + optical kerning super/subscript placement.
pub fn compute_subsup_placement(
    input: &SubSupInput,
    base_font_size_px: f64,
    style: MathStyle,
) -> SubSupPlacement {
    let m = TexMathMetrics::for_style(base_font_size_px, style);
    let sup_m = TexMathMetrics::for_style(base_font_size_px, style.superscript_style());
    let sub_m = TexMathMetrics::for_style(base_font_size_px, style.subscript_style());

    let (sup_kern, sub_kern) = match input.base_char {
        Some(ch) => (
            optical_script_kern_em(ch, true, input.base_is_italic) * m.em,
            optical_script_kern_em(ch, false, input.base_is_italic) * m.em,
        ),
        None => (0.0, 0.0),
    };

    let sup_x = (input.base_width + sup_kern).max(input.base_width * 0.5);
    let sub_x = (input.base_width + sub_kern).max(input.base_width * 0.5);

    // Rule 18a: initial u (sup shift up) and v (sub shift down)
    let is_char_box = input.base_char.is_some();
    let mut u = if is_char_box {
        0.0
    } else {
        (input.base_ascent - sup_m.sup_drop).max(0.0)
    };
    let mut v = if is_char_box {
        0.0
    } else {
        input.base_descent + sub_m.sub_drop
    };

    if let Some((_, _sup_a, sup_d)) = input.sup_size {
        // Rule 18c: minimum superscript elevation respecting cramped/display/normal
        let p = m.active_sup_shift(style);
        u = u.max(p).max(sup_d + 0.25 * m.x_height);
    }

    if let Some((_, sub_a, _sub_d)) = input.sub_size {
        if input.sup_size.is_none() {
            // Rule 18b: subscript alone
            v = v.max(m.sub_shift_alone).max(sub_a - 0.8 * m.x_height);
        } else {
            // Rule 18d + 18e: both superscript and subscript present; enforce 4*theta gap
            v = v.max(m.sub_shift_with_sup);
            let sup_d = input.sup_size.map_or(0.0, |(_, _, d)| d);
            let min_gap = 4.0 * m.rule_thickness;
            let current_gap = (u - sup_d) - (sub_a - v);
            if current_gap < min_gap {
                v += min_gap - current_gap;
                let psi = 0.8 * m.x_height - (u - sup_d);
                if psi > 0.0 {
                    u += psi;
                    v = (v - psi).max(m.sub_shift_with_sup);
                }
            }
        }
    }

    let mut total_width = input.base_width;
    let mut total_ascent = input.base_ascent;
    let mut total_descent = input.base_descent;

    if let Some((sw, sa, sd)) = input.sup_size {
        total_width = total_width.max(sup_x + sw + m.script_space);
        total_ascent = total_ascent.max(u + sa);
        total_descent = total_descent.max((sd - u).max(0.0));
    }
    if let Some((sw, sa, sd)) = input.sub_size {
        total_width = total_width.max(sub_x + sw + m.script_space);
        total_ascent = total_ascent.max((sa - v).max(0.0));
        total_descent = total_descent.max(v + sd);
    }

    SubSupPlacement {
        sup_x,
        sup_shift_up: u,
        sub_x,
        sub_shift_down: v,
        total_width,
        total_ascent,
        total_descent,
    }
}

fn tex_font_family(style: EqFontStyle) -> &'static str {
    match style {
        EqFontStyle::SansSerif => TEX_MATH_FONT_SANS,
        EqFontStyle::Monospace => TEX_MATH_FONT_MONO,
        _ => TEX_MATH_FONT_SERIF,
    }
}

fn single_char_of_node(node: &EqNode) -> Option<char> {
    match node {
        EqNode::Symbol(s) => {
            let mut chars = s.chars();
            let first = chars.next()?;
            if chars.next().is_none() {
                Some(first)
            } else {
                None
            }
        }
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. } => single_char_of_node(body),
        _ => None,
    }
}

fn is_node_italic(node: &EqNode, font_style: EqFontStyle) -> bool {
    match node {
        EqNode::Symbol(s) => match font_style {
            EqFontStyle::Italic => true,
            EqFontStyle::Default => s.len() == 1 && s.chars().all(|c| c.is_ascii_alphabetic()),
            _ => false,
        },
        EqNode::Styled { style, body } => is_node_italic(body, *style),
        EqNode::Colored { body, .. } | EqNode::Scaled { body, .. } => {
            is_node_italic(body, font_style)
        }
        _ => false,
    }
}

/// Lay out a Hancom Equation Script string using the full Knuth TeX Appendix G 8-style engine.
pub fn layout_equation_tex(
    script: &str,
    base_font_size_px: f64,
    style: MathStyle,
    color: ColorRef,
) -> EqLayoutBox {
    let ast = parse_equation(script);
    layout_node_tex(&ast, base_font_size_px, style, color, EqFontStyle::Default)
}

/// Lay out an [`EqNode`] using TeX Appendix G 8-style sizing, atom spacing, and script kerning.
pub fn layout_node_tex(
    node: &EqNode,
    base_font_size_px: f64,
    style: MathStyle,
    color: ColorRef,
    font_style: EqFontStyle,
) -> EqLayoutBox {
    let m = TexMathMetrics::for_style(base_font_size_px, style);
    match node {
        EqNode::Symbol(s) => {
            let rendered = apply_math_alphabet(s, font_style);
            let italic = is_node_italic(node, font_style);
            let bold = font_style == EqFontStyle::Bold;
            let char_count = rendered.chars().count().max(1) as f64;
            let w = (char_count * m.em * 0.58 + 1.5).max(3.5);
            let ascent = m.em * 0.88;
            let descent = m.em * 0.28;
            let op = PaintOp::TextRun {
                x: 0.75,
                y: ascent,
                text: rendered,
                font_family: tex_font_family(font_style).to_string(),
                font_size_px: m.em,
                bold,
                italic,
                underline: false,
                strikeout: false,
                color,
                width_px: w,
            };
            EqLayoutBox {
                width: w,
                height: ascent + descent,
                baseline: ascent,
                ops: vec![op],
            }
        }
        EqNode::Text(s) => {
            let char_count = s.chars().count().max(1) as f64;
            let w = (char_count * m.em * 0.56 + 1.5).max(3.5);
            let ascent = m.em * 0.88;
            let descent = m.em * 0.28;
            let op = PaintOp::TextRun {
                x: 0.75,
                y: ascent,
                text: s.clone(),
                font_family: tex_font_family(font_style).to_string(),
                font_size_px: m.em,
                bold: font_style == EqFontStyle::Bold,
                italic: false,
                underline: false,
                strikeout: false,
                color,
                width_px: w,
            };
            EqLayoutBox {
                width: w,
                height: ascent + descent,
                baseline: ascent,
                ops: vec![op],
            }
        }
        EqNode::Space { em } => EqLayoutBox {
            width: (*em * m.em).max(0.0),
            height: m.em * 1.16,
            baseline: m.em * 0.88,
            ops: Vec::new(),
        },
        EqNode::Styled {
            style: next_style,
            body,
        } => layout_node_tex(body, base_font_size_px, style, color, *next_style),
        EqNode::Colored {
            color: next_color,
            body,
        } => layout_node_tex(body, base_font_size_px, style, *next_color, font_style),
        EqNode::Scaled { scale, body } => {
            let scaled_base = (base_font_size_px * *scale).clamp(5.0, 200.0);
            layout_node_tex(body, scaled_base, style, color, font_style)
        }
        EqNode::Phantom { kind, body } => {
            let inner = layout_node_tex(body, base_font_size_px, style, color, font_style);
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
            if children.is_empty() {
                return EqLayoutBox {
                    width: 0.0,
                    height: m.em * 1.16,
                    baseline: m.em * 0.88,
                    ops: Vec::new(),
                };
            }
            let raw_classes: Vec<MathAtomClass> = children.iter().map(classify_eq_node).collect();
            let classes = resolve_atom_classes(&raw_classes);
            let boxes: Vec<EqLayoutBox> = children
                .iter()
                .map(|c| layout_node_tex(c, base_font_size_px, style, color, font_style))
                .collect();

            let max_above = boxes.iter().map(|b| b.baseline).fold(m.em * 0.88, f64::max);
            let max_below = boxes
                .iter()
                .map(|b| (b.height - b.baseline).max(0.0))
                .fold(m.em * 0.28, f64::max);

            let mut ops = Vec::new();
            let mut x = 0.0;
            for (i, bx) in boxes.iter().enumerate() {
                if i > 0 {
                    let glue = atom_spacing(classes[i - 1], classes[i]);
                    x += glue.resolve_px(style, base_font_size_px);
                }
                let dy = max_above - bx.baseline;
                offset_ops(&mut ops, &bx.ops, x, dy);
                x += bx.width;
            }
            EqLayoutBox {
                width: x.max(1.0),
                height: max_above + max_below,
                baseline: max_above,
                ops,
            }
        }
        EqNode::Frac(num, den) => {
            let num_style = style.numerator_style();
            let den_style = style.denominator_style();
            let nb = layout_node_tex(num, base_font_size_px, num_style, color, font_style);
            let db = layout_node_tex(den, base_font_size_px, den_style, color, font_style);

            let theta = m.rule_thickness;
            let min_clear = if style.is_display() {
                3.0 * theta
            } else {
                theta
            };
            let base_u = if style.is_display() {
                m.num_shift_display
            } else {
                m.num_shift_text
            };
            let base_v = if style.is_display() {
                m.den_shift_display
            } else {
                m.den_shift_text
            };

            let nb_desc = (nb.height - nb.baseline).max(0.0);
            let u = base_u.max(m.axis_height + 0.5 * theta + min_clear + nb_desc);
            let v = base_v.max(db.baseline + 0.5 * theta + min_clear - m.axis_height);

            let w = nb.width.max(db.width) + 2.0 * theta + 4.0;
            let ascent = (u + nb.baseline).max(m.axis_height + theta);
            let descent = (v + (db.height - db.baseline).max(0.0)).max(0.0);
            let bar_y = ascent - m.axis_height;

            let mut ops = Vec::new();
            offset_ops(
                &mut ops,
                &nb.ops,
                (w - nb.width) * 0.5,
                ascent - u - nb.baseline,
            );
            ops.push(PaintOp::StrokeLine {
                x1: 1.5,
                y1: bar_y,
                x2: w - 1.5,
                y2: bar_y,
                width: theta,
                color,
                style: BorderLineKind::Solid,
            });
            offset_ops(
                &mut ops,
                &db.ops,
                (w - db.width) * 0.5,
                ascent + v - db.baseline,
            );
            EqLayoutBox {
                width: w,
                height: ascent + descent,
                baseline: ascent,
                ops,
            }
        }
        EqNode::SubSup { base, sub, sup } => {
            let base_box = layout_node_tex(base, base_font_size_px, style, color, font_style);
            let sup_box = sup.as_ref().map(|s| {
                layout_node_tex(
                    s,
                    base_font_size_px,
                    style.superscript_style(),
                    color,
                    font_style,
                )
            });
            let sub_box = sub.as_ref().map(|s| {
                layout_node_tex(
                    s,
                    base_font_size_px,
                    style.subscript_style(),
                    color,
                    font_style,
                )
            });

            let placement = compute_subsup_placement(
                &SubSupInput {
                    base_width: base_box.width,
                    base_ascent: base_box.baseline,
                    base_descent: (base_box.height - base_box.baseline).max(0.0),
                    base_char: single_char_of_node(base),
                    base_is_italic: is_node_italic(base, font_style),
                    sup_size: sup_box
                        .as_ref()
                        .map(|b| (b.width, b.baseline, (b.height - b.baseline).max(0.0))),
                    sub_size: sub_box
                        .as_ref()
                        .map(|b| (b.width, b.baseline, (b.height - b.baseline).max(0.0))),
                },
                base_font_size_px,
                style,
            );

            let mut ops = Vec::new();
            let base_dy = placement.total_ascent - base_box.baseline;
            offset_ops(&mut ops, &base_box.ops, 0.0, base_dy);
            if let Some(sb) = sup_box {
                let sup_dy = placement.total_ascent - placement.sup_shift_up - sb.baseline;
                offset_ops(&mut ops, &sb.ops, placement.sup_x, sup_dy);
            }
            if let Some(sb) = sub_box {
                let sub_dy = placement.total_ascent + placement.sub_shift_down - sb.baseline;
                offset_ops(&mut ops, &sb.ops, placement.sub_x, sub_dy);
            }
            EqLayoutBox {
                width: placement.total_width,
                height: placement.total_ascent + placement.total_descent,
                baseline: placement.total_ascent,
                ops,
            }
        }
        EqNode::Sqrt(body) => {
            // TeX Rule 11: radicand uses cramped style (`style.radical_style()`)
            let rad_style = style.radical_style();
            let inner = layout_node_tex(body, base_font_size_px, rad_style, color, font_style);
            let theta = m.rule_thickness;
            let clearance = if style.is_display() {
                theta + 0.25 * m.x_height
            } else {
                1.25 * theta
            };
            let hook_w = (m.em * 0.55).clamp(6.0, 14.0);
            let top_pad = theta + clearance;
            let total_h = inner.height + top_pad + 1.0;
            let total_w = hook_w + inner.width + 2.0;

            let mut ops = vec![PaintOp::StrokePath {
                cmds: vec![
                    PathCmd::MoveTo {
                        x: 0.5,
                        y: total_h * 0.56,
                    },
                    PathCmd::LineTo {
                        x: hook_w * 0.28,
                        y: total_h * 0.52,
                    },
                    PathCmd::LineTo {
                        x: hook_w * 0.55,
                        y: total_h - 1.0,
                    },
                    PathCmd::LineTo {
                        x: hook_w,
                        y: theta * 0.5 + 0.5,
                    },
                    PathCmd::LineTo {
                        x: total_w - 0.5,
                        y: theta * 0.5 + 0.5,
                    },
                ],
                width: theta.max(1.0),
                color,
            }];
            offset_ops(&mut ops, &inner.ops, hook_w + 1.0, top_pad);
            EqLayoutBox {
                width: total_w,
                height: total_h,
                baseline: inner.baseline + top_pad,
                ops,
            }
        }
        // Fallback for specialized constructs (matrices, rings, decorations, etc.) using styled size
        other => crate::renderer::equation::layout_node(other, m.em, color, font_style),
    }
}
