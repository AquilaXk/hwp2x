//! Tate-Chu-Yoko (`가로 중 세로` / Horizontal-in-Vertical), Vertical Warichu (`할주` / `割注`),
//! and Bouten (`방점` / `傍点`) Compositor Engine.
//!
//! Provides three core East Asian vertical micro-layout systems:
//! 1. **Tate-Chu-Yoko (TCY)**: Automatic detection of 1–4 digit numerals, short Latin tokens,
//!    and double-punctuation pairs (`!!`, `!?`), horizontal width compression clamped to
//!    `0.5×..=1.0×` so the cluster fits inside a single vertical em-square, and vertical optical
//!    centering matching the CJK ideographic center.
//! 2. **Vertical Warichu (`할주` / `割注`)**: Dual sub-column inline annotations inside a vertical
//!    column (right sub-column read first, left sub-column read second in `VerticalRlTb`; reversed
//!    in `VerticalLrTb`), kinsoku-balanced splitting, vertical bracket placement (`︵`/`︶`), and
//!    column-boundary splitting.
//! 3. **Bouten (`방점` / `傍点`)**: Emphasis dot/sesame/circle/triangle rails positioned on the
//!    right flank (in `VerticalRlTb`), left flank (in `VerticalLrTb`), top rail (in horizontal
//!    mode), or bottom rail, with punctuation-skip policies and ruby-rail clearance.

use crate::model::SymMark;
use crate::renderer::font_env::FontCategory;
use crate::renderer::font_metrics::measure_glyph_advance_for_category_px;
use crate::renderer::typeset::vert_pro::uax50_orient::{
    TextOrientationPolicy, VertFontSupport, is_vertical_line_end_prohibited,
    is_vertical_line_start_prohibited, resolve_vertical_glyph, vertical_presentation_form,
};
use crate::units::RectPx;

// ============================================================================
// Tate-Chu-Yoko (`가로 중 세로` / Horizontal-in-Vertical)
// ============================================================================

/// Minimum horizontal scale factor applied to compressed Tate-Chu-Yoko clusters (`0.5×`).
pub const TCY_MIN_SCALE_X: f64 = 0.5;

/// Maximum horizontal scale factor applied to Tate-Chu-Yoko clusters (`1.0×`).
pub const TCY_MAX_SCALE_X: f64 = 1.0;

/// Default maximum ASCII digit count eligible for automatic TCY (`2` in classic CJK, up to `4`).
pub const TCY_DEFAULT_MAX_DIGITS: usize = 2;

/// Maximum supported automatic digit count for TCY compression (`4`, e.g., year `"2026"`).
pub const TCY_HARD_MAX_DIGITS: usize = 4;

/// Classification of a detected or explicit Tate-Chu-Yoko cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TcyKind {
    /// Pure ASCII digit run (`1`–`4` digits, e.g., `"25"`, `"2026"`).
    Digits,
    /// Short ASCII Latin token (`1`–`3` letters, e.g., `"AM"`, `"PM"`, `"OK"`, `"cm"`).
    ShortLatin,
    /// Short mixed alphanumeric or digit+unit cluster (e.g., `"5%"`, `"3F"`, `"10a"`).
    MixedAlnum,
    /// Double exclamation/question punctuation pair (`"!!"`, `"!?"`, `"?!"`, `"??"`).
    DoublePunctuation,
    /// Explicitly marked by document markup (`<hp:tcy>` / CSS `text-combine-upright: all`).
    Explicit,
}

/// Detection policy governing automatic horizontal-in-vertical cluster discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TcyDetectionPolicy {
    /// Master switch for automatic detection (explicit spans still compose when `false`).
    pub enabled: bool,
    /// Maximum consecutive ASCII digits to auto-combine (`0..=4`).
    pub max_digits: usize,
    /// Maximum consecutive ASCII Latin letters to auto-combine (`0..=4`, default `0` or `2`).
    pub max_short_latin: usize,
    /// Allow short digit+unit / alphanumeric pairs (e.g., `"5%"`, `"3F"`) up to `max_mixed_chars`.
    pub allow_mixed_alnum: bool,
    /// Maximum length for mixed alphanumeric clusters (`0..=4`).
    pub max_mixed_chars: usize,
    /// Auto-combine double punctuation pairs (`!!`, `!?`, `?!`, `??`).
    pub combine_double_punctuation: bool,
}

impl Default for TcyDetectionPolicy {
    fn default() -> Self {
        Self::hancom_digits_2()
    }
}

impl TcyDetectionPolicy {
    /// Disable automatic detection (only explicit TCY spans are composed).
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            max_digits: 0,
            max_short_latin: 0,
            allow_mixed_alnum: false,
            max_mixed_chars: 0,
            combine_double_punctuation: false,
        }
    }

    /// Standard Korean/Japanese 1–2 digit automatic TCY (`12월 25일`).
    pub const fn hancom_digits_2() -> Self {
        Self {
            enabled: true,
            max_digits: 2,
            max_short_latin: 0,
            allow_mixed_alnum: false,
            max_mixed_chars: 0,
            combine_double_punctuation: true,
        }
    }

    /// Extended 1–4 digit + up to 2-letter Latin automatic TCY (`2026년`, `AM`, `5%`, `!?`).
    pub const fn digits_up_to_4_and_short_latin() -> Self {
        Self {
            enabled: true,
            max_digits: 4,
            max_short_latin: 2,
            allow_mixed_alnum: true,
            max_mixed_chars: 3,
            combine_double_punctuation: true,
        }
    }

    /// Digits-only automatic TCY with configurable digit ceiling clamped to `1..=4`.
    pub const fn digits_only(max_digits: usize) -> Self {
        let clamped = if max_digits == 0 {
            1
        } else if max_digits > TCY_HARD_MAX_DIGITS {
            TCY_HARD_MAX_DIGITS
        } else {
            max_digits
        };
        Self {
            enabled: true,
            max_digits: clamped,
            max_short_latin: 0,
            allow_mixed_alnum: false,
            max_mixed_chars: 0,
            combine_double_punctuation: false,
        }
    }
}

/// Configuration controlling horizontal compression and vertical optical centering of a TCY cluster.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TcyComposeConfig {
    /// Surrounding vertical column font size (em-square size in px).
    pub font_size_px: f64,
    /// Target horizontal budget as a fraction of `font_size_px` (typically `1.0` or `0.96`).
    pub em_budget_ratio: f64,
    /// Minimum allowed horizontal scale factor (default `0.5`).
    pub min_scale_x: f64,
    /// Maximum allowed horizontal scale factor (default `1.0`).
    pub max_scale_x: f64,
    /// Nominal cap-height ratio of the Latin/digit font relative to em (`~0.72`).
    pub cap_height_ratio: f64,
    /// Ideographic vertical optical center from cell top as a fraction of em (`~0.50`).
    pub ideographic_center_ratio: f64,
    /// Font category for width estimation.
    pub category: FontCategory,
    /// Bold flag for width estimation.
    pub bold: bool,
}

impl TcyComposeConfig {
    /// Create standard TCY composition config for a given vertical `font_size_px`.
    pub fn standard(font_size_px: f64, category: FontCategory, bold: bool) -> Self {
        Self {
            font_size_px: font_size_px.max(1.0),
            em_budget_ratio: 1.0,
            min_scale_x: TCY_MIN_SCALE_X,
            max_scale_x: TCY_MAX_SCALE_X,
            cap_height_ratio: 0.72,
            ideographic_center_ratio: 0.50,
            category,
            bold,
        }
    }
}

/// Raw detected candidate span before geometric composition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcyCandidate {
    /// Byte start offset in the source string.
    pub byte_start: usize,
    /// Byte end offset (exclusive) in the source string.
    pub byte_end: usize,
    /// Character start index in the source string.
    pub char_start: usize,
    /// Character end index (exclusive) in the source string.
    pub char_end: usize,
    /// Text of the candidate cluster.
    pub text: String,
    /// Classification of the candidate.
    pub kind: TcyKind,
}

/// Positioned glyph inside a composed [`TcyCluster`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TcyGlyphPlacement {
    pub ch: char,
    /// Horizontal offset relative to the cluster's left edge (px).
    pub rel_x: f64,
    /// Baseline Y offset relative to the top of the 1-em vertical cell (px).
    pub rel_baseline_y: f64,
    /// Uncompressed natural advance of this glyph (px).
    pub natural_advance_px: f64,
    /// Compressed horizontal advance (`natural_advance_px * scale_x`).
    pub compressed_advance_px: f64,
    /// Horizontal scale factor applied (`0.5..=1.0`).
    pub scale_x: f64,
}

/// Fully composed horizontal-in-vertical (`tate-chu-yoko`) cluster ready for layout or painting.
#[derive(Debug, Clone, PartialEq)]
pub struct TcyCluster {
    pub text: String,
    pub kind: TcyKind,
    pub byte_start: usize,
    pub byte_end: usize,
    pub char_start: usize,
    pub char_end: usize,
    /// Em-square size (vertical advance consumed in the column, px).
    pub em_size_px: f64,
    /// Effective font size used for drawing the horizontal glyphs (px).
    pub effective_font_size_px: f64,
    /// Sum of uncompressed natural glyph advances (px).
    pub natural_width_px: f64,
    /// Final horizontal width after compression (px).
    pub compressed_width_px: f64,
    /// Horizontal compression scale factor in `[0.5, 1.0]`.
    pub scale_x: f64,
    /// Left X offset relative to the column centerline (`-compressed_width_px * 0.5`).
    pub rel_left_x: f64,
    /// Optically centered baseline Y offset from the top of the 1-em cell (px).
    pub baseline_y_offset_px: f64,
    /// Optical vertical centering shift applied relative to a naive bottom baseline (px).
    pub optical_center_shift_px: f64,
    /// Per-glyph horizontal positions inside the cluster.
    pub glyphs: Vec<TcyGlyphPlacement>,
    /// `true` if `natural_width_px * min_scale_x > em_budget` (exceeded 0.5× compression floor).
    pub clamped_at_min_scale: bool,
}

impl TcyCluster {
    /// Compute the concrete axis-aligned bounding box when placed at `(col_center_x, cell_top_y)`.
    #[inline]
    pub fn bounding_rect(&self, col_center_x: f64, cell_top_y: f64) -> RectPx {
        RectPx {
            x: col_center_x + self.rel_left_x,
            y: cell_top_y,
            width: self.compressed_width_px,
            height: self.em_size_px,
        }
    }
}

/// Returns `true` if `ch` is an ASCII alphanumeric character or internal connector that extends
/// an English word or numeric literal (preventing partial-word TCY slicing).
#[inline]
fn is_ascii_word_neighbor(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | ',' | '+' | '-' | '/')
}

/// Returns `true` if `ch` is a short unit suffix allowed to attach to a 1–2 digit TCY cluster.
#[inline]
fn is_tcy_unit_suffix(ch: char) -> bool {
    matches!(ch, '%' | '$' | 'F' | 'f' | 'a' | 'b' | 'c')
}

/// Scan `text` and detect all automatic [`TcyCandidate`] clusters under `policy`.
///
/// Guarantees:
/// - Never slices inside a longer ASCII numeric run (e.g., `"20265"` yields zero candidates).
/// - Never slices inside a longer Latin word (e.g., `"Hello"`, `"v2026a"` yield zero candidates).
/// - Respects exact byte and char boundaries.
pub fn detect_tcy_candidates(text: &str, policy: TcyDetectionPolicy) -> Vec<TcyCandidate> {
    if !policy.enabled || text.is_empty() {
        return Vec::new();
    }

    let max_digits = policy.max_digits.min(TCY_HARD_MAX_DIGITS);
    let max_latin = policy.max_short_latin.min(TCY_HARD_MAX_DIGITS);
    let max_mixed = policy.max_mixed_chars.min(TCY_HARD_MAX_DIGITS);

    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < n {
        let (byte_start, ch) = chars[i];

        // 1. Double exclamation/question punctuation pairs (`!!`, `!?`, `?!`, `??`)
        if policy.combine_double_punctuation && matches!(ch, '!' | '?') {
            let start = i;
            while i < n && matches!(chars[i].1, '!' | '?') {
                i += 1;
            }
            let len = i - start;
            if len == 2 {
                let byte_end = chars[i - 1].0 + chars[i - 1].1.len_utf8();
                out.push(TcyCandidate {
                    byte_start,
                    byte_end,
                    char_start: start,
                    char_end: i,
                    text: text[byte_start..byte_end].to_string(),
                    kind: TcyKind::DoublePunctuation,
                });
            }
            continue;
        }

        // 2. Contiguous ASCII alphanumeric token (possibly followed by `%`)
        if ch.is_ascii_alphanumeric() {
            let prev_blocks = i > 0 && is_ascii_word_neighbor(chars[i - 1].1);
            let start = i;
            while i < n && chars[i].1.is_ascii_alphanumeric() {
                i += 1;
            }
            let mut end = i;
            let mut has_unit_symbol = false;
            if policy.allow_mixed_alnum
                && end < n
                && chars[end].1 == '%'
                && (end - start) < max_mixed
            {
                end += 1;
                i = end;
                has_unit_symbol = true;
            }
            let next_blocks = end < n && is_ascii_word_neighbor(chars[end].1);
            if prev_blocks || next_blocks {
                continue;
            }

            let len = end - start;
            let byte_end = chars[end - 1].0 + chars[end - 1].1.len_utf8();
            let slice = &text[byte_start..byte_end];

            let all_digits = slice.bytes().all(|b| b.is_ascii_digit());
            let all_alpha = slice.bytes().all(|b| b.is_ascii_alphabetic());

            if all_digits && max_digits > 0 && (1..=max_digits).contains(&len) {
                out.push(TcyCandidate {
                    byte_start,
                    byte_end,
                    char_start: start,
                    char_end: end,
                    text: slice.to_string(),
                    kind: TcyKind::Digits,
                });
            } else if all_alpha && max_latin > 0 && (1..=max_latin).contains(&len) {
                out.push(TcyCandidate {
                    byte_start,
                    byte_end,
                    char_start: start,
                    char_end: end,
                    text: slice.to_string(),
                    kind: TcyKind::ShortLatin,
                });
            } else if policy.allow_mixed_alnum
                && max_mixed >= 2
                && (2..=max_mixed).contains(&len)
                && (has_unit_symbol
                    || (slice.bytes().next().is_some_and(|b| b.is_ascii_digit())
                        && slice.chars().last().is_some_and(is_tcy_unit_suffix)))
            {
                out.push(TcyCandidate {
                    byte_start,
                    byte_end,
                    char_start: start,
                    char_end: end,
                    text: slice.to_string(),
                    kind: TcyKind::MixedAlnum,
                });
            }
            continue;
        }

        i += 1;
    }

    out
}

/// Measure a single glyph's horizontal advance for TCY composition, enforcing realistic
/// tabular/proportional lower bounds so compression math stays deterministic even without
/// installed system fonts.
fn measure_tcy_glyph_natural_advance_px(
    ch: char,
    font_size_px: f64,
    category: FontCategory,
    bold: bool,
) -> f64 {
    let measured = measure_glyph_advance_for_category_px(ch, category, font_size_px, bold);
    if measured > 0.1 {
        measured
    } else if ch.is_ascii_digit() {
        font_size_px * 0.56
    } else if ch.is_ascii_uppercase() {
        font_size_px * 0.64
    } else if ch.is_ascii_lowercase() {
        font_size_px * 0.52
    } else {
        font_size_px * 0.50
    }
}

/// Compose a single Tate-Chu-Yoko cluster (`text`) with horizontal compression (`0.5×..=1.0×`)
/// and vertical optical centering inside a `1 em × 1 em` vertical cell.
pub fn compose_tcy_cluster(
    text: &str,
    kind: TcyKind,
    byte_range: (usize, usize),
    char_range: (usize, usize),
    config: &TcyComposeConfig,
) -> TcyCluster {
    let em = config.font_size_px.max(1.0);
    let min_sx = config.min_scale_x.clamp(0.25, 1.0);
    let max_sx = config.max_scale_x.clamp(min_sx, 1.0);
    let budget_w = em * config.em_budget_ratio.clamp(0.6, 1.25);

    let char_count = text.chars().count();
    // Optical vertical size scaling: 1–2 chars stay full em size (only horizontal scale shrinks);
    // 3–4 chars apply mild vertical optical tightening (0.92×) while preserving 1-em cell advance.
    let size_scale = match char_count {
        0..=2 => 1.0,
        3 => 0.94,
        _ => 0.90,
    };
    let eff_fs = (em * size_scale).max(1.0);

    let mut natural_advances: Vec<(char, f64)> = Vec::with_capacity(char_count);
    let mut natural_width_px = 0.0;
    for ch in text.chars() {
        let adv = measure_tcy_glyph_natural_advance_px(ch, eff_fs, config.category, config.bold);
        natural_advances.push((ch, adv));
        natural_width_px += adv;
    }

    let raw_scale_x = if natural_width_px > budget_w && natural_width_px > 1e-6 {
        budget_w / natural_width_px
    } else {
        1.0
    };
    let clamped_at_min_scale = raw_scale_x < min_sx - 1e-9;
    let scale_x = raw_scale_x.clamp(min_sx, max_sx);
    let compressed_width_px = natural_width_px * scale_x;

    // Vertical optical centering inside the 1-em vertical cell:
    // Cap top is at `baseline - cap_height`, cap midpoint is `baseline - 0.5 * cap_height`.
    // Align cap midpoint with `em * ideographic_center_ratio`:
    //   baseline_y = em * ideographic_center_ratio + 0.5 * (eff_fs * cap_height_ratio)
    let cap_h = eff_fs * config.cap_height_ratio.clamp(0.50, 0.90);
    let target_mid_y = em * config.ideographic_center_ratio.clamp(0.35, 0.65);
    let baseline_y_offset_px = (target_mid_y + cap_h * 0.5).clamp(cap_h, em * 0.96);
    let naive_baseline_y = em * 0.85;
    let optical_center_shift_px = baseline_y_offset_px - naive_baseline_y;

    let mut glyphs = Vec::with_capacity(natural_advances.len());
    let mut cursor_x = 0.0;
    for (ch, nat_adv) in natural_advances {
        let comp_adv = nat_adv * scale_x;
        glyphs.push(TcyGlyphPlacement {
            ch,
            rel_x: cursor_x,
            rel_baseline_y: baseline_y_offset_px,
            natural_advance_px: nat_adv,
            compressed_advance_px: comp_adv,
            scale_x,
        });
        cursor_x += comp_adv;
    }

    TcyCluster {
        text: text.to_string(),
        kind,
        byte_start: byte_range.0,
        byte_end: byte_range.1,
        char_start: char_range.0,
        char_end: char_range.1,
        em_size_px: em,
        effective_font_size_px: eff_fs,
        natural_width_px,
        compressed_width_px,
        scale_x,
        rel_left_x: -compressed_width_px * 0.5,
        baseline_y_offset_px,
        optical_center_shift_px,
        glyphs,
        clamped_at_min_scale,
    }
}

/// Detect and compose all automatic Tate-Chu-Yoko clusters within `text`.
pub fn detect_and_compose_tcy(
    text: &str,
    policy: TcyDetectionPolicy,
    compose_config: &TcyComposeConfig,
) -> Vec<TcyCluster> {
    detect_tcy_candidates(text, policy)
        .into_iter()
        .map(|cand| {
            compose_tcy_cluster(
                &cand.text,
                cand.kind,
                (cand.byte_start, cand.byte_end),
                (cand.char_start, cand.char_end),
                compose_config,
            )
        })
        .collect()
}

// ============================================================================
// Vertical Warichu (`할주` / `割注` — Two-Column Inline Annotations in Vertical Mode)
// ============================================================================

/// Alignment of the two vertical sub-columns within a [`VerticalWarichuLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VerticalWarichuAlign {
    /// Flush top inside the warichu vertical span (JLREQ/KLREQ default).
    #[default]
    Start,
    /// Vertically center both sub-columns within the longer sub-column's height.
    Center,
    /// Justify the first sub-column to match the full span height, top-align the second.
    Justify,
}

/// Reading order across the two warichu sub-columns inside a vertical line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VerticalWarichuColumnOrder {
    /// Right sub-column is read first, left sub-column second (`VerticalRlTb`, traditional CJK).
    #[default]
    RightThenLeft,
    /// Left sub-column is read first, right sub-column second (`VerticalLrTb`, Mongolian/modern).
    LeftThenRight,
}

/// Configuration for vertical two-column [`VerticalWarichuLayout`] composition.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VerticalWarichuConfig {
    /// Surrounding body vertical font size (px).
    pub body_font_size_px: f64,
    /// Sub-column font size ratio relative to `body_font_size_px` (typically `0.5`, clamped `0.35..=0.65`).
    pub scale: f64,
    /// Horizontal gap between the two sub-columns as a fraction of `body_font_size_px` (default `0.06`).
    pub sub_column_gap_ratio: f64,
    /// Optional opening vertical bracket drawn at full body size (default `Some('︵')`).
    pub open_bracket: Option<char>,
    /// Optional closing vertical bracket drawn at full body size (default `Some('︶')`).
    pub close_bracket: Option<char>,
    /// Vertical alignment of sub-column glyphs.
    pub align: VerticalWarichuAlign,
    /// Sub-column reading order (`RightThenLeft` for RL-TB, `LeftThenRight` for LR-TB).
    pub column_order: VerticalWarichuColumnOrder,
    /// Respect CJK vertical kinsoku rules when choosing the sub-column split point.
    pub enable_kinsoku: bool,
    /// Font support for vertical punctuation substitution inside warichu text.
    pub font_support: VertFontSupport,
    /// Font category for advance measurement.
    pub category: FontCategory,
    pub bold: bool,
}

impl VerticalWarichuConfig {
    /// Standard Hancom / JLREQ vertical warichu defaults (50% sub-columns, `︵...︶` brackets, RL-TB).
    pub fn standard_rl_tb(body_font_size_px: f64) -> Self {
        Self {
            body_font_size_px: body_font_size_px.max(1.0),
            scale: 0.5,
            sub_column_gap_ratio: 0.06,
            open_bracket: Some('\u{FE35}'),  // ︵
            close_bracket: Some('\u{FE36}'), // ︶
            align: VerticalWarichuAlign::Start,
            column_order: VerticalWarichuColumnOrder::RightThenLeft,
            enable_kinsoku: true,
            font_support: VertFontSupport::VertFormsAvailable,
            category: FontCategory::CjkSerif,
            bold: false,
        }
    }

    /// Standard vertical warichu configured for `VerticalLrTb` (`LeftThenRight` sub-columns).
    pub fn standard_lr_tb(body_font_size_px: f64) -> Self {
        Self {
            column_order: VerticalWarichuColumnOrder::LeftThenRight,
            ..Self::standard_rl_tb(body_font_size_px)
        }
    }

    /// Unbracketed vertical warichu preset.
    pub fn unbracketed(body_font_size_px: f64) -> Self {
        Self {
            open_bracket: None,
            close_bracket: None,
            ..Self::standard_rl_tb(body_font_size_px)
        }
    }

    /// Effective sub-column font size in pixels.
    #[inline]
    pub fn warichu_font_size_px(&self) -> f64 {
        (self.body_font_size_px * self.scale.clamp(0.35, 0.65)).max(1.0)
    }
}

/// A single positioned glyph inside a vertical warichu sub-column or enclosing bracket.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VerticalWarichuGlyph {
    pub source_char: char,
    pub display_char: char,
    /// Horizontal center offset relative to the parent column centerline (px).
    /// Positive = right of centerline, negative = left of centerline.
    pub rel_center_x: f64,
    /// Top Y offset relative to the start of this warichu span (px).
    pub rel_top_y: f64,
    /// Vertical advance consumed by this glyph (px).
    pub vertical_advance_px: f64,
    /// Font size used to render this glyph (px).
    pub font_size_px: f64,
    /// Clockwise rotation in degrees (`0.0` or `90.0`).
    pub rotation_deg: f64,
}

/// One of the two parallel sub-columns inside a [`VerticalWarichuLayout`].
#[derive(Debug, Clone, PartialEq)]
pub struct VerticalWarichuSubColumn {
    /// `0` = first-read sub-column, `1` = second-read sub-column.
    pub sub_col_index: u8,
    /// Source text slice assigned to this sub-column.
    pub text: String,
    /// Centerline X offset relative to the parent column centerline (px).
    pub rel_center_x: f64,
    /// Top Y offset relative to the start of the warichu span (px).
    pub rel_top_y: f64,
    /// Natural vertical height consumed by the glyphs in this sub-column (px).
    pub used_height_px: f64,
    /// Extra per-gap vertical tracking applied under [`VerticalWarichuAlign::Justify`] (px).
    pub extra_tracking_px: f64,
    /// Positioned glyphs progressing top-to-bottom.
    pub glyphs: Vec<VerticalWarichuGlyph>,
}

/// Solved two-column vertical warichu layout geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct VerticalWarichuLayout {
    /// Original full commentary text.
    pub source_text: String,
    /// Effective sub-column font size (px).
    pub warichu_font_size_px: f64,
    /// Total horizontal width spanned by both sub-columns plus inter-column gap (px).
    pub total_width_px: f64,
    /// Total vertical advance consumed in the parent column including brackets (px).
    pub total_vertical_advance_px: f64,
    /// Height of the inner dual-column region excluding brackets (px).
    pub inner_height_px: f64,
    /// Sub-column reading order.
    pub column_order: VerticalWarichuColumnOrder,
    /// Optional full-size opening vertical bracket at the top of the span.
    pub open_bracket: Option<VerticalWarichuGlyph>,
    /// Optional full-size closing vertical bracket at the bottom of the span.
    pub close_bracket: Option<VerticalWarichuGlyph>,
    /// First-read sub-column (right side in `RightThenLeft`, left side in `LeftThenRight`).
    pub first_column: VerticalWarichuSubColumn,
    /// Second-read sub-column (left side in `RightThenLeft`, right side in `LeftThenRight`).
    pub second_column: VerticalWarichuSubColumn,
}

/// Measure vertical advance of a single character in a warichu sub-column.
fn measure_warichu_char_vertical_advance_px(
    ch: char,
    warichu_fs: f64,
    category: FontCategory,
    bold: bool,
    font_support: VertFontSupport,
) -> f64 {
    let resolved = resolve_vertical_glyph(ch, TextOrientationPolicy::Mixed, font_support);
    if resolved.rotation_deg.abs() > 1e-6 {
        measure_glyph_advance_for_category_px(ch, category, warichu_fs, bold).max(warichu_fs * 0.4)
    } else if ch == ' ' {
        warichu_fs * 0.5
    } else {
        warichu_fs
    }
}

/// Find the optimal character index `split_idx` partitioning `chars` into two balanced
/// vertical sub-columns while honoring CJK kinsoku start/end prohibition rules.
pub fn find_balanced_vertical_warichu_split(
    chars: &[char],
    advances: &[f64],
    enable_kinsoku: bool,
) -> usize {
    let n = chars.len();
    if n <= 1 {
        return n;
    }

    let total: f64 = advances.iter().sum();
    let half = total * 0.5;

    let mut prefix = Vec::with_capacity(n + 1);
    prefix.push(0.0);
    for &adv in advances {
        prefix.push(prefix.last().copied().unwrap_or(0.0) + adv);
    }

    let mut best_idx = n.div_ceil(2);
    let mut best_cost = f64::INFINITY;

    for idx in 1..=n {
        let first_h = prefix[idx];
        let second_h = (total - first_h).max(0.0);

        // Prefer first column >= second column (traditional CJK warichu balance),
        // penalize imbalance and severely penalize kinsoku violations.
        let mut cost = (first_h - half).abs();
        if second_h > first_h + 1e-6 {
            cost += (second_h - first_h) * 0.65;
        }
        if enable_kinsoku {
            if idx < n && is_vertical_line_start_prohibited(chars[idx]) {
                cost += total * 0.75 + 100.0;
            }
            if is_vertical_line_end_prohibited(chars[idx - 1]) {
                cost += total * 0.75 + 100.0;
            }
        }
        if cost < best_cost {
            best_cost = cost;
            best_idx = idx;
        }
    }

    best_idx
}

/// Build positioned glyphs for one vertical warichu sub-column.
fn layout_warichu_sub_column(
    sub_col_index: u8,
    chars: &[char],
    advances: &[f64],
    rel_center_x: f64,
    start_y: f64,
    target_height_px: f64,
    config: &VerticalWarichuConfig,
) -> VerticalWarichuSubColumn {
    let warichu_fs = config.warichu_font_size_px();
    let used_height_px: f64 = advances.iter().sum();

    let (top_shift, extra_tracking_px) = match config.align {
        VerticalWarichuAlign::Start => (0.0, 0.0),
        VerticalWarichuAlign::Center => (((target_height_px - used_height_px).max(0.0)) * 0.5, 0.0),
        VerticalWarichuAlign::Justify => {
            if sub_col_index == 0 && chars.len() > 1 && target_height_px > used_height_px + 1e-6 {
                let gaps = (chars.len() - 1) as f64;
                (0.0, (target_height_px - used_height_px) / gaps)
            } else {
                (0.0, 0.0)
            }
        }
    };

    let mut glyphs = Vec::with_capacity(chars.len());
    let mut cur_y = start_y + top_shift;
    for (idx, (&ch, &v_adv)) in chars.iter().zip(advances.iter()).enumerate() {
        let resolved =
            resolve_vertical_glyph(ch, TextOrientationPolicy::Mixed, config.font_support);
        glyphs.push(VerticalWarichuGlyph {
            source_char: ch,
            display_char: resolved.display_char,
            rel_center_x,
            rel_top_y: cur_y,
            vertical_advance_px: v_adv,
            font_size_px: warichu_fs,
            rotation_deg: resolved.rotation_deg,
        });
        cur_y += v_adv;
        if idx + 1 < chars.len() {
            cur_y += extra_tracking_px;
        }
    }

    VerticalWarichuSubColumn {
        sub_col_index,
        text: chars.iter().collect(),
        rel_center_x,
        rel_top_y: start_y + top_shift,
        used_height_px,
        extra_tracking_px,
        glyphs,
    }
}

/// Lay out a vertical two-column Warichu (`할주`) annotation inside a vertical line.
pub fn layout_vertical_warichu(
    text: &str,
    config: &VerticalWarichuConfig,
) -> VerticalWarichuLayout {
    let body_fs = config.body_font_size_px.max(1.0);
    let warichu_fs = config.warichu_font_size_px();
    let gap_px = body_fs * config.sub_column_gap_ratio.clamp(0.0, 0.25);
    let total_width_px = (warichu_fs * 2.0 + gap_px).max(body_fs);

    // Sub-column centerline offsets relative to parent column centerline (`0.0`).
    let half_sep = (warichu_fs + gap_px) * 0.5;
    let (first_cx, second_cx) = match config.column_order {
        VerticalWarichuColumnOrder::RightThenLeft => (half_sep, -half_sep),
        VerticalWarichuColumnOrder::LeftThenRight => (-half_sep, half_sep),
    };

    let open_bracket_adv = if config.open_bracket.is_some() {
        body_fs * 0.55
    } else {
        0.0
    };
    let close_bracket_adv = if config.close_bracket.is_some() {
        body_fs * 0.55
    } else {
        0.0
    };

    let open_bracket = config.open_bracket.map(|ch| {
        let disp = vertical_presentation_form(ch).unwrap_or(ch);
        VerticalWarichuGlyph {
            source_char: ch,
            display_char: disp,
            rel_center_x: 0.0,
            rel_top_y: 0.0,
            vertical_advance_px: open_bracket_adv,
            font_size_px: body_fs,
            rotation_deg: 0.0,
        }
    });

    let chars: Vec<char> = text.chars().collect();
    let advances: Vec<f64> = chars
        .iter()
        .map(|&ch| {
            measure_warichu_char_vertical_advance_px(
                ch,
                warichu_fs,
                config.category,
                config.bold,
                config.font_support,
            )
        })
        .collect();

    let split_idx = find_balanced_vertical_warichu_split(&chars, &advances, config.enable_kinsoku);
    let (first_chars, second_chars) = chars.split_at(split_idx);
    let (first_advs, second_advs) = advances.split_at(split_idx);

    let first_h: f64 = first_advs.iter().sum();
    let second_h: f64 = second_advs.iter().sum();
    let inner_height_px = first_h.max(second_h);

    let first_column = layout_warichu_sub_column(
        0,
        first_chars,
        first_advs,
        first_cx,
        open_bracket_adv,
        inner_height_px,
        config,
    );
    let second_column = layout_warichu_sub_column(
        1,
        second_chars,
        second_advs,
        second_cx,
        open_bracket_adv,
        inner_height_px,
        config,
    );

    let close_bracket = config.close_bracket.map(|ch| {
        let disp = vertical_presentation_form(ch).unwrap_or(ch);
        VerticalWarichuGlyph {
            source_char: ch,
            display_char: disp,
            rel_center_x: 0.0,
            rel_top_y: open_bracket_adv + inner_height_px,
            vertical_advance_px: close_bracket_adv,
            font_size_px: body_fs,
            rotation_deg: 0.0,
        }
    });

    let total_vertical_advance_px = open_bracket_adv + inner_height_px + close_bracket_adv;

    VerticalWarichuLayout {
        source_text: text.to_string(),
        warichu_font_size_px: warichu_fs,
        total_width_px,
        total_vertical_advance_px,
        inner_height_px,
        column_order: config.column_order,
        open_bracket,
        close_bracket,
        first_column,
        second_column,
    }
}

/// Split a vertical warichu annotation across multiple vertical columns when it exceeds
/// `first_column_remaining_px`, placing the opening bracket on the first fragment and the
/// closing bracket on the last fragment.
pub fn split_vertical_warichu_across_columns(
    text: &str,
    first_column_remaining_px: f64,
    full_column_height_px: f64,
    config: &VerticalWarichuConfig,
) -> Vec<VerticalWarichuLayout> {
    let full = layout_vertical_warichu(text, config);
    if full.total_vertical_advance_px <= first_column_remaining_px + 1e-6 || text.is_empty() {
        return vec![full];
    }

    let chars: Vec<char> = text.chars().collect();
    let warichu_fs = config.warichu_font_size_px();
    let body_fs = config.body_font_size_px.max(1.0);
    let open_h = if config.open_bracket.is_some() {
        body_fs * 0.55
    } else {
        0.0
    };
    let close_h = if config.close_bracket.is_some() {
        body_fs * 0.55
    } else {
        0.0
    };

    let advances: Vec<f64> = chars
        .iter()
        .map(|&ch| {
            measure_warichu_char_vertical_advance_px(
                ch,
                warichu_fs,
                config.category,
                config.bold,
                config.font_support,
            )
        })
        .collect();

    let mut fragments: Vec<VerticalWarichuLayout> = Vec::new();
    let mut cursor = 0usize;
    let mut is_first_frag = true;

    while cursor < chars.len() {
        let avail_h = if is_first_frag {
            (first_column_remaining_px - open_h).max(warichu_fs)
        } else {
            full_column_height_px.max(warichu_fs)
        };
        // Two sub-columns hold roughly `2 * avail_h` worth of glyph vertical advances.
        let capacity = avail_h * 2.0;

        let mut acc = 0.0;
        let mut end = cursor;
        while end < chars.len() {
            let next_adv = advances[end];
            if end > cursor && acc + next_adv > capacity + 1e-6 {
                break;
            }
            acc += next_adv;
            end += 1;
        }
        // Pull back one char if the next fragment would start on a kinsoku-prohibited char.
        if config.enable_kinsoku
            && end < chars.len()
            && end > cursor + 1
            && is_vertical_line_start_prohibited(chars[end])
        {
            end -= 1;
        }

        // If this would be the final fragment, ensure the closing bracket fits within `avail_h`.
        if end >= chars.len()
            && close_h > 0.0
            && end > cursor + 2
            && acc * 0.5 + close_h > avail_h + 1e-6
        {
            end -= 1;
        }

        let is_last_frag = end >= chars.len();
        let mut frag_cfg = *config;
        if !is_first_frag {
            frag_cfg.open_bracket = None;
        }
        if !is_last_frag {
            frag_cfg.close_bracket = None;
        }

        let slice: String = chars[cursor..end].iter().collect();
        fragments.push(layout_vertical_warichu(&slice, &frag_cfg));

        cursor = end;
        is_first_frag = false;
    }

    fragments
}

// ============================================================================
// Bouten (`방점` / `강조점` / `傍点`) Rail Placement Engine
// ============================================================================

/// Visual style of Bouten (`방점` / emphasis marks) placed along the side or top rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BoutenStyle {
    /// Filled dot (`•` / `﹅` — Korean/Japanese default emphasis dot).
    #[default]
    FilledDot,
    /// Open dot / circle (`◦` / `○`).
    OpenDot,
    /// Filled sesame mark (`﹅` U+FE45 — traditional Japanese/East Asian vertical bouten).
    FilledSesame,
    /// Open sesame mark (`﹆` U+FE46).
    OpenSesame,
    /// Filled small circle (`●`).
    FilledCircle,
    /// Open circle (`○`).
    OpenCircle,
    /// Double circle (`◎`).
    DoubleCircle,
    /// Filled triangle (`▲`).
    FilledTriangle,
    /// Open triangle (`△`).
    OpenTriangle,
    /// Caron / wedge (`ˇ` — Hancom `SymMark::Caron`).
    Caron,
    /// Tilde (`˜` — Hancom `SymMark::Tilde`).
    Tilde,
    /// Colon / double dot (`:` — Hancom `SymMark::Colon` / `DotAbove2`).
    Colon,
    /// Comma (`、` — Hancom `SymMark::Comma`).
    Comma,
    /// User-specified custom mark glyph.
    Custom(char),
}

impl BoutenStyle {
    /// Convert Hancom's [`SymMark`] model attribute into a [`BoutenStyle`].
    pub const fn from_sym_mark(mark: SymMark) -> Option<Self> {
        match mark {
            SymMark::None => None,
            SymMark::DotAbove | SymMark::DotMiddle => Some(Self::FilledDot),
            SymMark::RingAbove => Some(Self::OpenCircle),
            SymMark::Caron => Some(Self::Caron),
            SymMark::Tilde => Some(Self::Tilde),
            SymMark::DotAbove2 | SymMark::Colon => Some(Self::Colon),
            SymMark::Comma => Some(Self::Comma),
            SymMark::SesameFilled => Some(Self::FilledSesame),
            SymMark::SesameOpen => Some(Self::OpenSesame),
        }
    }

    /// Return the canonical Unicode glyph representing this Bouten style in horizontal or vertical mode.
    #[inline]
    pub const fn glyph_char(self, vertical: bool) -> char {
        match self {
            Self::FilledDot => '\u{2022}',      // •
            Self::OpenDot => '\u{25E6}',        // ◦
            Self::FilledSesame => '\u{FE45}',   // ﹅ SESAME DOT
            Self::OpenSesame => '\u{FE46}',     // ﹆ WHITE SESAME DOT
            Self::FilledCircle => '\u{25CF}',   // ●
            Self::OpenCircle => '\u{25CB}',     // ○
            Self::DoubleCircle => '\u{25CE}',   // ◎
            Self::FilledTriangle => '\u{25B2}', // ▲
            Self::OpenTriangle => '\u{25B3}',   // △
            Self::Caron => '\u{02C7}',          // ˇ
            Self::Tilde => '\u{02DC}',          // ˜
            Self::Colon => '\u{003A}',          // :
            Self::Comma => {
                if vertical {
                    '\u{FE11}' // ︑ PRESENTATION FORM FOR VERTICAL IDEOGRAPHIC COMMA
                } else {
                    '\u{3001}' // 、
                }
            }
            Self::Custom(c) => c,
        }
    }
}

/// Which flank/rail carries the Bouten emphasis marks relative to the base text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BoutenRailSide {
    /// Right flank of a vertical column (standard for `VerticalRlTb` Korean/Japanese).
    #[default]
    Right,
    /// Left flank of a vertical column (standard for `VerticalLrTb` or historical Korean left-flank marks).
    Left,
    /// Above the line in horizontal mode (standard for `HorizontalLrTb`).
    Top,
    /// Below the line in horizontal mode (under-dot / Chinese emphasis style).
    Bottom,
}

impl BoutenRailSide {
    /// Returns `true` if this rail runs vertically alongside a vertical column (`Right` or `Left`).
    #[inline]
    pub const fn is_vertical_rail(self) -> bool {
        matches!(self, Self::Right | Self::Left)
    }
}

/// Rules specifying which characters should NOT receive a Bouten emphasis dot (JLREQ/KLREQ).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BoutenSkipPolicy {
    pub skip_whitespace: bool,
    pub skip_punctuation: bool,
    pub skip_ascii_alnum: bool,
    pub skip_control: bool,
}

impl Default for BoutenSkipPolicy {
    fn default() -> Self {
        Self::klreq_standard()
    }
}

impl BoutenSkipPolicy {
    /// Standard Korean/Japanese rule: skip whitespace, punctuation, and control characters.
    pub const fn klreq_standard() -> Self {
        Self {
            skip_whitespace: true,
            skip_punctuation: true,
            skip_ascii_alnum: false,
            skip_control: true,
        }
    }

    /// Strict CJK rule: also skip rotated ASCII alphanumerics.
    pub const fn cjk_strict() -> Self {
        Self {
            skip_whitespace: true,
            skip_punctuation: true,
            skip_ascii_alnum: true,
            skip_control: true,
        }
    }

    /// Returns `true` if `ch` is eligible to carry a Bouten mark under this policy.
    pub fn should_mark(self, ch: char) -> bool {
        if self.skip_control && ch.is_control() {
            return false;
        }
        if self.skip_whitespace && ch.is_whitespace() {
            return false;
        }
        if self.skip_ascii_alnum && ch.is_ascii_alphanumeric() {
            return false;
        }
        if self.skip_punctuation && is_bouten_skippable_punctuation(ch) {
            return false;
        }
        true
    }
}

/// Returns `true` if `ch` is punctuation skipped by JLREQ/KLREQ Bouten placement.
#[inline]
fn is_bouten_skippable_punctuation(ch: char) -> bool {
    ch.is_ascii_punctuation()
        || matches!(
            ch,
            '、' | '。'
                | '，'
                | '．'
                | '：'
                | '；'
                | '！'
                | '？'
                | '·'
                | '・'
                | '「'
                | '」'
                | '『'
                | '』'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '〈'
                | '〉'
                | '〔'
                | '〕'
                | '—'
                | '–'
                | '…'
                | '‥'
                | '〜'
                | '～'
                | '\u{FE10}'..='\u{FE19}'
                | '\u{FE30}'..='\u{FE48}'
        )
}

/// Configuration for Bouten rail calculation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoutenConfig {
    pub style: BoutenStyle,
    pub rail_side: BoutenRailSide,
    /// Mark size as a fraction of body `font_size_px` (typically `0.28..=0.40`).
    pub mark_size_ratio: f64,
    /// Clearance gap between the em-box edge and the near edge of the mark, as a fraction of `font_size_px`.
    pub rail_gap_ratio: f64,
    /// Additional outward clearance (px) when Ruby (`덧말`) already occupies the inner rail.
    pub ruby_clearance_px: f64,
    pub skip_policy: BoutenSkipPolicy,
}

impl BoutenConfig {
    /// Standard right-rail vertical Bouten configuration (`VerticalRlTb`).
    pub fn vertical_right(style: BoutenStyle) -> Self {
        Self {
            style,
            rail_side: BoutenRailSide::Right,
            mark_size_ratio: 0.32,
            rail_gap_ratio: 0.12,
            ruby_clearance_px: 0.0,
            skip_policy: BoutenSkipPolicy::klreq_standard(),
        }
    }

    /// Standard left-rail vertical Bouten configuration (`VerticalLrTb`).
    pub fn vertical_left(style: BoutenStyle) -> Self {
        Self {
            rail_side: BoutenRailSide::Left,
            ..Self::vertical_right(style)
        }
    }

    /// Standard top-rail horizontal Bouten configuration (`HorizontalLrTb`).
    pub fn horizontal_top(style: BoutenStyle) -> Self {
        Self {
            rail_side: BoutenRailSide::Top,
            ..Self::vertical_right(style)
        }
    }
}

/// Positioned glyph cell descriptor fed into [`compute_bouten_placements`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoutenGlyphCell {
    pub char_index: usize,
    pub ch: char,
    /// Center X of the base glyph's em-cell (px).
    pub cell_center_x: f64,
    /// Center Y of the base glyph's em-cell (px).
    pub cell_center_y: f64,
    /// Width of the base glyph cell (px).
    pub cell_width_px: f64,
    /// Height of the base glyph cell (px).
    pub cell_height_px: f64,
}

/// Concrete positioned Bouten emphasis mark along the right, left, top, or bottom rail.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoutenPlacement {
    pub char_index: usize,
    pub source_char: char,
    pub mark_char: char,
    /// Center X coordinate of the emphasis mark (px).
    pub x: f64,
    /// Center Y coordinate of the emphasis mark (px).
    pub y: f64,
    /// Primary rail coordinate (`x` for Right/Left rails, `y` for Top/Bottom rails).
    pub rail_coord_px: f64,
    /// Mark diameter / font size (px).
    pub size_px: f64,
    /// Rotation angle in degrees (`0.0` for symmetric marks; `90.0` for directional marks if needed).
    pub rotation_deg: f64,
    pub rail_side: BoutenRailSide,
    pub style: BoutenStyle,
}

/// Compute exact Bouten (`방점`) rail placements for a slice of positioned glyph cells.
///
/// In vertical mode (`Right`/`Left`), all marks in a column share a clean, optically aligned
/// rail coordinate outside the column's half-em boundary (`cell_center_x ± (0.5 * em + gap + 0.5 * mark_size + ruby_clearance)`).
/// In horizontal mode (`Top`/`Bottom`), all marks share a clean horizontal rail above or below
/// the em-box (`cell_center_y ∓ (0.5 * em + gap + 0.5 * mark_size + ruby_clearance)`).
pub fn compute_bouten_placements(
    cells: &[BoutenGlyphCell],
    font_size_px: f64,
    config: &BoutenConfig,
) -> Vec<BoutenPlacement> {
    let em = font_size_px.max(1.0);
    let mark_size = (em * config.mark_size_ratio.clamp(0.12, 0.60)).max(1.5);
    let gap = em * config.rail_gap_ratio.clamp(0.0, 0.50);
    let clearance = config.ruby_clearance_px.max(0.0);
    let vertical = config.rail_side.is_vertical_rail();
    let mark_char = config.style.glyph_char(vertical);
    let rotation_deg =
        if vertical && matches!(config.style, BoutenStyle::Caron | BoutenStyle::Tilde) {
            90.0
        } else {
            0.0
        };

    let mut placements = Vec::with_capacity(cells.len());
    for cell in cells {
        if !config.skip_policy.should_mark(cell.ch) {
            continue;
        }
        let half_w = (cell.cell_width_px * 0.5).max(em * 0.5);
        let half_h = (cell.cell_height_px * 0.5).max(em * 0.5);
        let offset = gap + mark_size * 0.5 + clearance;

        let (x, y, rail_coord_px) = match config.rail_side {
            BoutenRailSide::Right => {
                let rx = cell.cell_center_x + half_w + offset;
                (rx, cell.cell_center_y, rx)
            }
            BoutenRailSide::Left => {
                let lx = cell.cell_center_x - half_w - offset;
                (lx, cell.cell_center_y, lx)
            }
            BoutenRailSide::Top => {
                let ty = cell.cell_center_y - half_h - offset;
                (cell.cell_center_x, ty, ty)
            }
            BoutenRailSide::Bottom => {
                let by = cell.cell_center_y + half_h + offset;
                (cell.cell_center_x, by, by)
            }
        };

        placements.push(BoutenPlacement {
            char_index: cell.char_index,
            source_char: cell.ch,
            mark_char,
            x,
            y,
            rail_coord_px,
            size_px: mark_size,
            rotation_deg,
            rail_side: config.rail_side,
            style: config.style,
        });
    }

    placements
}
