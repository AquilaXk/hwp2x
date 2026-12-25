//! Hancom CJK Punctuation Squeeze (`약물 압축`), Full/Half-Width Optical Kerning,
//! and Line-End Optical Hanging Punctuation (`줄끝 내어쓰기` / `ぶら下げ`).
//!
//! Follows KLREQ (Korean Layout Requirements), JLREQ (Japanese Layout Requirements),
//! and Hancom HWP typesetting conventions:
//! - Adjacent CJK bracket/punctuation compression (`」「`, `）（`, `。「`, `、「`, `』」`, `「『`,
//!   `・` middle-dot pairs) saving 0.25em–0.75em per pair.
//! - Line-start opening bracket indent reduction (`행두 여는 괄호 반각`) aligning visual ink
//!   flush with the left margin.
//! - Full-width / half-width optical kerning pairs (`。 `, `」)`, `(「`, etc.).
//! - Line-end optical hanging punctuation (`줄끝 내어쓰기`) allowing trailing `。`, `、`, `.`,
//!   `,`, `)`, `」` to protrude optically into the right margin within tolerance.

use crate::renderer::typeset::script::ShapedCluster;
use crate::renderer::typeset::uax::tables::{CjkPunctClass, char_props};

/// Strength of adjacent CJK punctuation compression (`약물 압축`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SqueezeStrength {
    /// Disabled (`0.0em` compression).
    Off,
    /// Standard KLREQ/JLREQ half-width compression (`0.5em` for full-width pairs, `0.25em` for middle dots).
    #[default]
    Normal,
    /// Tight book/editorial compression (`0.75em` for `Close+Open` / `Stop+Open`, `0.5em` for others).
    Tight,
}

/// Line-start opening bracket (`행두 여는 괄호`) treatment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LineStartOpenMode {
    /// Keep full-width `1.0em` box (visual `0.5em` leading indent).
    FullWidth,
    /// Trim leading `0.5em` whitespace on every line so opening brackets align flush left.
    #[default]
    HalfWidth,
    /// Keep full-width on paragraph line 0, trim `0.5em` on continuation lines (`line_index > 0`).
    ParagraphFirstFullRestHalf,
}

/// Optical hanging punctuation (`줄끝 내어쓰기`) mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HangingPunctuationMode {
    /// No hanging punctuation allowed past right margin.
    Off,
    /// Optical half-width hanging (up to `0.5em` for CJK stops/commas/closing brackets, `0.35em` for ASCII).
    #[default]
    OpticalHalf,
    /// Full JLREQ burasage hanging (up to `1.0em` for CJK full stops/commas `。、，．`).
    FullBurasage,
}

/// Complete configuration for CJK punctuation squeezing, kerning, and hanging punctuation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CjkSqueezeConfig {
    pub strength: SqueezeStrength,
    pub line_start_open: LineStartOpenMode,
    pub hanging_mode: HangingPunctuationMode,
    /// Maximum optical hanging protrusion expressed in em units (clamped >= 0.0).
    pub max_hanging_em: f64,
    /// Enable full-width / half-width optical kerning pairs (`。 `, `」)`, `(「`, etc.).
    pub enable_full_half_kerning: bool,
}

impl Default for CjkSqueezeConfig {
    fn default() -> Self {
        Self::hancom_default()
    }
}

impl CjkSqueezeConfig {
    /// Standard Hancom / KLREQ typesetting defaults.
    pub const fn hancom_default() -> Self {
        Self {
            strength: SqueezeStrength::Normal,
            line_start_open: LineStartOpenMode::HalfWidth,
            hanging_mode: HangingPunctuationMode::OpticalHalf,
            max_hanging_em: 0.5,
            enable_full_half_kerning: true,
        }
    }

    /// Tight JLREQ editorial defaults with full burasage hanging up to `1.0em`.
    pub const fn jlreq_tight() -> Self {
        Self {
            strength: SqueezeStrength::Tight,
            line_start_open: LineStartOpenMode::HalfWidth,
            hanging_mode: HangingPunctuationMode::FullBurasage,
            max_hanging_em: 1.0,
            enable_full_half_kerning: true,
        }
    }

    /// All squeezing, kerning, and hanging disabled.
    pub const fn disabled() -> Self {
        Self {
            strength: SqueezeStrength::Off,
            line_start_open: LineStartOpenMode::FullWidth,
            hanging_mode: HangingPunctuationMode::Off,
            max_hanging_em: 0.0,
            enable_full_half_kerning: false,
        }
    }
}

/// Lightweight input glyph descriptor for standalone squeeze & hanging calculations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SqueezeGlyph {
    pub ch: char,
    pub advance_px: f64,
    pub font_size_px: f64,
}

/// Per-glyph geometric adjustment produced by [`compute_cjk_squeeze`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlyphSqueezeAdjustment {
    /// Shift applied to the glyph's visual draw origin X (negative shifts left, e.g., trimming leading half-em).
    pub x_shift_px: f64,
    /// Total advance width delta (`<= 0.0` when compressed).
    pub advance_delta_px: f64,
    /// Resulting effective advance (`(original_advance + advance_delta_px).max(0.0)`).
    pub effective_advance_px: f64,
}

/// Summary report of CJK punctuation squeezing applied to a line.
#[derive(Debug, Clone, PartialEq)]
pub struct CjkSqueezeOutcome {
    pub adjustments: Vec<GlyphSqueezeAdjustment>,
    pub original_width_px: f64,
    pub squeezed_width_px: f64,
    pub total_width_saved_px: f64,
    pub line_start_saved_px: f64,
    pub adjacent_pairs_squeezed: usize,
    pub full_half_pairs_kerned: usize,
}

/// Summary report for direct [`ShapedCluster`] mutation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CjkSqueezeReport {
    pub total_width_saved_px: f64,
    pub line_start_saved_px: f64,
    pub adjacent_pairs_squeezed: usize,
    pub full_half_pairs_kerned: usize,
}

/// Result of optical line-end hanging punctuation (`줄끝 내어쓰기`) evaluation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpticalHangingResult {
    /// Number of trailing punctuation glyphs allowed to hang optically.
    pub hung_glyph_count: usize,
    /// Total optical protrusion width hanging past the right margin (px).
    pub hang_width_px: f64,
    /// Effective line width counted against `available_width_px` (`line_width_px - hang_width_px`).
    pub effective_line_width_px: f64,
    /// Whether `effective_line_width_px <= available_width_px + 1e-6`.
    pub fits_within_margin: bool,
}

// ============================================================================
// Pairwise Squeeze & Optical Kerning Tables
// ============================================================================

/// True if `ch` is treated as a full-width CJK punctuation glyph with built-in half-em sidebearing.
#[inline]
pub fn is_fullwidth_cjk_punct(ch: char) -> bool {
    let p = char_props(ch);
    if !p.cjk_punct().is_punct() {
        return false;
    }
    // Curly quotes `‘’“”` (Ambiguous EAW) are full-width in Korean/CJK typesetting
    p.east_asian_width().is_full_em() || matches!(ch, '‘' | '’' | '“' | '”' | '·')
}

/// Compute the adjacent CJK punctuation squeeze amount in **em units** (`>= 0.0`, amount to REMOVE)
/// between consecutive characters `prev` and `next`.
///
/// Examples under [`SqueezeStrength::Normal`]:
/// - `」` + `「` -> `0.5`
/// - `）` + `（` -> `0.5`
/// - `。` + `「` -> `0.5`
/// - `、` + `「` -> `0.5`
/// - `』` + `」` -> `0.5`
/// - `「` + `『` -> `0.5`
/// - `・` + `「` -> `0.25`
#[inline]
pub fn adjacent_squeeze_em(prev: char, next: char, strength: SqueezeStrength) -> f64 {
    if strength == SqueezeStrength::Off {
        return 0.0;
    }
    if !is_fullwidth_cjk_punct(prev) || !is_fullwidth_cjk_punct(next) {
        return 0.0;
    }

    use CjkPunctClass::*;
    let p = char_props(prev).cjk_punct();
    let n = char_props(next).cjk_punct();

    match (p, n) {
        // Close + Open (e.g. `」「`, `）（`, `】「`): both have 0.5em facing whitespace
        (Close, Open) => match strength {
            SqueezeStrength::Tight => 0.75,
            SqueezeStrength::Normal => 0.5,
            SqueezeStrength::Off => 0.0,
        },
        // FullStop/Comma + Open (e.g. `。「`, `、「`, `，（`)
        (FullStop | Comma, Open) => match strength {
            SqueezeStrength::Tight => 0.75,
            SqueezeStrength::Normal => 0.5,
            SqueezeStrength::Off => 0.0,
        },
        // Close + Close (`』」`, `））`), Open + Open (`「『`, `（（`),
        // FullStop/Comma + Close (`。」`, `、）`), Close + FullStop/Comma (`」。`, `）、`)
        (Close, Close) | (Open, Open) | (FullStop | Comma, Close) | (Close, FullStop | Comma) => {
            0.5
        }
        // Middle dot / fullwidth colon / semicolon adjacent to brackets, stops, or another middle dot
        (MiddleDot, Open | Close | FullStop | Comma | MiddleDot)
        | (Open | Close | FullStop | Comma, MiddleDot) => 0.25,
        _ => 0.0,
    }
}

/// Compute full-width / half-width optical kerning adjustment in **em units** (`<= 0.0` tightens).
///
/// Handles mixed CJK-punctuation + ASCII-punctuation/space optical pairs:
/// - Full-width `FullStop`/`Comma`/`Close` followed by ASCII space (`' '`) -> `-0.25em`
/// - Full-width `Close` (`」`, `）`) followed by Narrow `)` / `]` / `,` / `.` -> `-0.25em`
/// - Narrow `(` / `[` / `,` / `.` followed by Full-width `Open` (`「`, `（`) -> `-0.25em`
/// - ASCII space (`' '`) followed by Full-width `Open` (`「`, `（`) -> `-0.25em`
/// - Full-width `FullStop`/`Comma` followed by Narrow `)` / `]` / `"` / `'` -> `-0.25em`
#[inline]
pub fn optical_full_half_kerning_em(prev: char, next: char) -> f64 {
    use CjkPunctClass::*;

    let p_props = char_props(prev);
    let n_props = char_props(next);
    let p_cjk = p_props.cjk_punct();
    let n_cjk = n_props.cjk_punct();
    let p_fw = is_fullwidth_cjk_punct(prev);
    let n_fw = is_fullwidth_cjk_punct(next);

    // Already handled by adjacent_squeeze_em if both are full-width CJK punctuation
    if p_fw && n_fw {
        return 0.0;
    }

    // Full-width trailing-whitespace punct followed by ASCII space or narrow closing/stop punct
    if p_fw
        && matches!(p_cjk, Close | FullStop | Comma)
        && (next == ' ' || matches!(next, ')' | ']' | '}' | ',' | '.' | ';' | ':' | '"' | '\''))
    {
        return -0.25;
    }

    // ASCII space or narrow opening/separator punct followed by full-width opening bracket
    if n_fw
        && n_cjk == Open
        && (prev == ' ' || matches!(prev, '(' | '[' | '{' | ',' | '.' | ';' | ':' | '"' | '\''))
    {
        return -0.25;
    }

    // Narrow opening bracket followed by Hangul/CJK wide glyph, or Hangul/CJK wide glyph before narrow closing
    if matches!(prev, '(' | '[') && n_props.east_asian_width().is_full_em() && !n_fw {
        return -0.05;
    }
    if p_props.east_asian_width().is_full_em() && !p_fw && matches!(next, ')' | ']') {
        return -0.05;
    }

    0.0
}

/// Compute the line-start opening bracket indent reduction in **em units** (`>= 0.0`).
#[inline]
pub fn line_start_open_reduction_em(
    first_char: char,
    line_index: usize,
    mode: LineStartOpenMode,
) -> f64 {
    if !is_fullwidth_cjk_punct(first_char)
        || char_props(first_char).cjk_punct() != CjkPunctClass::Open
    {
        return 0.0;
    }
    match mode {
        LineStartOpenMode::FullWidth => 0.0,
        LineStartOpenMode::HalfWidth => 0.5,
        LineStartOpenMode::ParagraphFirstFullRestHalf => {
            if line_index == 0 {
                0.0
            } else {
                0.5
            }
        }
    }
}

/// Optical hanging allowance (in em units) for a single trailing character at line end.
#[inline]
pub fn char_hanging_allowance_em(ch: char, mode: HangingPunctuationMode) -> f64 {
    if mode == HangingPunctuationMode::Off {
        return 0.0;
    }
    let p = char_props(ch);
    match p.cjk_punct() {
        CjkPunctClass::FullStop | CjkPunctClass::Comma => match mode {
            HangingPunctuationMode::FullBurasage => 1.0,
            HangingPunctuationMode::OpticalHalf => 0.5,
            HangingPunctuationMode::Off => 0.0,
        },
        CjkPunctClass::Close => 0.5,
        _ => match ch {
            '.' | ',' | '-' | '\u{2010}' | ')' | ']' | '\'' | '"' => 0.35,
            _ => 0.0,
        },
    }
}

// ============================================================================
// Line Squeeze & Optical Hanging Solvers
// ============================================================================

/// Compute per-glyph CJK punctuation squeeze (`약물 압축`), line-start bracket reduction,
/// and full/half-width optical kerning across a line of [`SqueezeGlyph`]s.
pub fn compute_cjk_squeeze(
    glyphs: &[SqueezeGlyph],
    line_index: usize,
    config: &CjkSqueezeConfig,
) -> CjkSqueezeOutcome {
    let n = glyphs.len();
    let original_width_px: f64 = glyphs.iter().map(|g| g.advance_px).sum();
    if n == 0 {
        return CjkSqueezeOutcome {
            adjustments: Vec::new(),
            original_width_px: 0.0,
            squeezed_width_px: 0.0,
            total_width_saved_px: 0.0,
            line_start_saved_px: 0.0,
            adjacent_pairs_squeezed: 0,
            full_half_pairs_kerned: 0,
        };
    }

    let mut x_shifts = vec![0.0f64; n];
    let mut adv_deltas = vec![0.0f64; n];
    let mut line_start_saved_px = 0.0f64;
    let mut adjacent_pairs_squeezed = 0usize;
    let mut full_half_pairs_kerned = 0usize;

    // 1. Line-start opening bracket indent reduction (`행두 여는 괄호 반각`)
    let start_red_em =
        line_start_open_reduction_em(glyphs[0].ch, line_index, config.line_start_open);
    if start_red_em > 0.0 {
        let trim_px = (start_red_em * glyphs[0].font_size_px).min(glyphs[0].advance_px * 0.5);
        x_shifts[0] -= trim_px;
        adv_deltas[0] -= trim_px;
        line_start_saved_px = trim_px;
    }

    // 2. Pairwise adjacent CJK squeeze & full/half optical kerning
    for i in 1..n {
        let prev = glyphs[i - 1];
        let curr = glyphs[i];
        let pair_em_px = prev.font_size_px.min(curr.font_size_px);

        let sq_em = adjacent_squeeze_em(prev.ch, curr.ch, config.strength);
        if sq_em > 0.0 {
            let max_prev_trim = (prev.advance_px + adv_deltas[i - 1]) * 0.5;
            let max_curr_trim = curr.advance_px * 0.5;
            let desired = sq_em * pair_em_px;

            let p_cls = char_props(prev.ch).cjk_punct();
            let n_cls = char_props(curr.ch).cjk_punct();

            let actual = match (p_cls, n_cls) {
                // Both have facing half-em whitespace: split trim between prev's trailing and curr's leading
                (
                    CjkPunctClass::Close | CjkPunctClass::FullStop | CjkPunctClass::Comma,
                    CjkPunctClass::Open,
                ) => {
                    let prev_cut = (desired * 0.5).min(max_prev_trim);
                    let curr_cut = (desired - prev_cut).min(max_curr_trim);
                    adv_deltas[i - 1] -= prev_cut;
                    x_shifts[i] -= curr_cut;
                    adv_deltas[i] -= curr_cut;
                    prev_cut + curr_cut
                }
                // Consecutive opening brackets: trim leading half-em of the second opening bracket
                (CjkPunctClass::Open, CjkPunctClass::Open) => {
                    let curr_cut = desired.min(max_curr_trim);
                    x_shifts[i] -= curr_cut;
                    adv_deltas[i] -= curr_cut;
                    curr_cut
                }
                // Consecutive closing/stop/comma: trim trailing half-em of the first glyph
                (
                    CjkPunctClass::Close | CjkPunctClass::FullStop | CjkPunctClass::Comma,
                    CjkPunctClass::Close | CjkPunctClass::FullStop | CjkPunctClass::Comma,
                ) => {
                    let prev_cut = desired.min(max_prev_trim);
                    adv_deltas[i - 1] -= prev_cut;
                    prev_cut
                }
                // MiddleDot pairs: split across the boundary
                _ => {
                    let prev_cut = (desired * 0.5).min(max_prev_trim);
                    let curr_cut = (desired - prev_cut).min(max_curr_trim);
                    adv_deltas[i - 1] -= prev_cut;
                    x_shifts[i] -= curr_cut;
                    adv_deltas[i] -= curr_cut;
                    prev_cut + curr_cut
                }
            };

            if actual > 1e-6 {
                adjacent_pairs_squeezed += 1;
            }
            continue;
        }

        if config.enable_full_half_kerning {
            let kern_em = optical_full_half_kerning_em(prev.ch, curr.ch);
            if kern_em < -1e-6 {
                let cut_px = (-kern_em * pair_em_px).min(curr.advance_px * 0.5);
                if cut_px > 1e-6 {
                    x_shifts[i] -= cut_px;
                    adv_deltas[i] -= cut_px;
                    full_half_pairs_kerned += 1;
                }
            }
        }
    }

    let mut adjustments = Vec::with_capacity(n);
    let mut squeezed_width_px = 0.0f64;
    for i in 0..n {
        let eff = (glyphs[i].advance_px + adv_deltas[i]).max(0.0);
        squeezed_width_px += eff;
        adjustments.push(GlyphSqueezeAdjustment {
            x_shift_px: x_shifts[i],
            advance_delta_px: adv_deltas[i],
            effective_advance_px: eff,
        });
    }

    CjkSqueezeOutcome {
        adjustments,
        original_width_px,
        squeezed_width_px,
        total_width_saved_px: (original_width_px - squeezed_width_px).max(0.0),
        line_start_saved_px,
        adjacent_pairs_squeezed,
        full_half_pairs_kerned,
    }
}

/// Evaluate line-end optical hanging punctuation (`줄끝 내어쓰기` / `ぶら下げ`) for `glyphs`
/// against `available_width_px`.
///
/// Inspects trailing non-whitespace punctuation (e.g. `。`, `、`, `.`, `,`, `)`, `」`) and
/// computes how much width may optically hang past the right margin without violating
/// `config.max_hanging_em`.
pub fn compute_optical_hanging(
    glyphs: &[SqueezeGlyph],
    available_width_px: f64,
    config: &CjkSqueezeConfig,
) -> OpticalHangingResult {
    // Strip trailing ASCII/ideographic whitespace for ink measurement
    let mut end = glyphs.len();
    while end > 0 && glyphs[end - 1].ch.is_whitespace() {
        end -= 1;
    }
    let line_width_px: f64 = glyphs[..end].iter().map(|g| g.advance_px).sum();

    if end == 0
        || config.hanging_mode == HangingPunctuationMode::Off
        || config.max_hanging_em <= 0.0
    {
        return OpticalHangingResult {
            hung_glyph_count: 0,
            hang_width_px: 0.0,
            effective_line_width_px: line_width_px,
            fits_within_margin: line_width_px <= available_width_px + 1e-6,
        };
    }

    let ref_font_size = glyphs[end - 1].font_size_px.max(1.0);
    let max_budget_px = config.max_hanging_em * ref_font_size;

    let mut hung_count = 0usize;
    let mut hang_width_px = 0.0f64;

    // Allow hanging up to 2 trailing punctuation marks (e.g. `。」` or `.,`) within total budget
    let mut idx = end;
    while idx > 0 && hung_count < 2 {
        let g = glyphs[idx - 1];
        let allow_em = char_hanging_allowance_em(g.ch, config.hanging_mode);
        if allow_em <= 0.0 {
            break;
        }
        let glyph_hang = (allow_em * g.font_size_px).min(g.advance_px);
        let remaining_budget = (max_budget_px - hang_width_px).max(0.0);
        if remaining_budget <= 1e-6 {
            break;
        }
        hang_width_px += glyph_hang.min(remaining_budget);
        hung_count += 1;
        idx -= 1;
    }

    let effective_line_width_px = (line_width_px - hang_width_px).max(0.0);
    OpticalHangingResult {
        hung_glyph_count: hung_count,
        hang_width_px,
        effective_line_width_px,
        fits_within_margin: effective_line_width_px <= available_width_px + 1e-6,
    }
}

/// Apply CJK punctuation squeezing (`약물 압축`), line-start bracket reduction, and full/half
/// optical kerning directly to a line's [`ShapedCluster`] slice.
///
/// Updates `kerning_px` (leading shift) and `condense_delta_px` (trailing trim) on affected
/// clusters while preserving exact total line width savings.
pub fn apply_cjk_squeeze_to_clusters(
    clusters: &mut [ShapedCluster],
    line_index: usize,
    config: &CjkSqueezeConfig,
) -> CjkSqueezeReport {
    if clusters.is_empty() {
        return CjkSqueezeReport {
            total_width_saved_px: 0.0,
            line_start_saved_px: 0.0,
            adjacent_pairs_squeezed: 0,
            full_half_pairs_kerned: 0,
        };
    }

    let glyphs: Vec<SqueezeGlyph> = clusters
        .iter()
        .map(|c| SqueezeGlyph {
            ch: c.primary_char().unwrap_or(' '),
            advance_px: c.total_advance_px(),
            font_size_px: c.style.effective_size_px,
        })
        .collect();

    let outcome = compute_cjk_squeeze(&glyphs, line_index, config);
    for (cluster, adj) in clusters.iter_mut().zip(&outcome.adjustments) {
        if adj.x_shift_px.abs() > 1e-6 {
            cluster.kerning_px += adj.x_shift_px;
        }
        let trailing_delta = adj.advance_delta_px - adj.x_shift_px;
        if trailing_delta.abs() > 1e-6 {
            cluster.condense_delta_px += trailing_delta;
        }
    }

    CjkSqueezeReport {
        total_width_saved_px: outcome.total_width_saved_px,
        line_start_saved_px: outcome.line_start_saved_px,
        adjacent_pairs_squeezed: outcome.adjacent_pairs_squeezed,
        full_half_pairs_kerned: outcome.full_half_pairs_kerned,
    }
}
