//! Advanced Group, Mono, and Jukugo Ruby (`그룹/모노/숙어 덧말`) Layout Solver.
//!
//! Implements W3C JLREQ (§3.3) and KLREQ (`덧말`) ruby typography rules:
//! - **Mono Ruby (`모노 덧말`)**: strict 1-to-1 base/ruby cells; sibling pairs do not spill into
//!   each other, while outer edges may overhang eligible external neighbors.
//! - **Group Ruby (`그룹 덧말`)**: atomic base word/phrase with unified ruby distribution
//!   (`1-2-1` Divide, Distribute, Center, Left, Right).
//! - **Jukugo Ruby (`숙어 덧말`)**: compound-word ruby where an overlong ruby segment can borrow
//!   slack above an adjacent sibling base character inside the same compound before expanding base
//!   spacing.
//! - **JLREQ / KLREQ Overhang**: allows ruby annotations to overhang adjacent Hiragana, Katakana,
//!   Hangul, or punctuation up to `0.5em` per side without distorting base text spacing, while
//!   strictly prohibiting overhang over Kanji/Hanja ideographs, adjacent ruby bases, or line edges.

use crate::model::{RubyAlign, RubyPosition};
use crate::paint::{PaintColor, PaintCommand, TextDecorations};
use crate::renderer::font_env::FontCategory;
use crate::renderer::font_metrics::measure_glyph_advance_for_category_px;

/// Default JLREQ/KLREQ maximum ruby overhang into an eligible adjacent character (`0.5em`).
pub const DEFAULT_MAX_RUBY_OVERHANG_EM: f64 = 0.5;

/// Advanced ruby pairing & layout mode (`그룹/모노/숙어 덧말`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RubyMode {
    /// Strict 1-to-1 per-character pairing (`모노 덧말` / モノルビ).
    Mono,
    /// Single atomic base span with unified ruby annotation (`그룹 덧말` / グループルビ).
    #[default]
    Group,
    /// Compound-word ruby allowing internal sibling borrowing (`숙어 덧말` / 熟語ルビ).
    Jukugo,
}

/// Classification of an adjacent character outside a ruby run for JLREQ/KLREQ overhang eligibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RubyNeighborKind {
    Hiragana,
    Katakana,
    Hangul,
    Punctuation,
    Ideograph,
    LatinOrDigit,
    Other,
}

/// Classify a character outside a ruby run into its [`RubyNeighborKind`].
pub fn classify_ruby_neighbor(ch: char) -> RubyNeighborKind {
    let cp = ch as u32;
    match cp {
        0x3040..=0x309F => RubyNeighborKind::Hiragana,
        0x30A0..=0x30FF | 0x31F0..=0x31FF => RubyNeighborKind::Katakana,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF => {
            RubyNeighborKind::Hangul
        }
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F => {
            RubyNeighborKind::Ideograph
        }
        0x00B7
        | 0x2010..=0x2027
        | 0x2030..=0x205E
        | 0x3001..=0x301F
        | 0xFE30..=0xFE6B
        | 0xFF01..=0xFF0F
        | 0xFF1A..=0xFF20
        | 0xFF3B..=0xFF40
        | 0xFF5B..=0xFF65 => RubyNeighborKind::Punctuation,
        _ if ch.is_ascii_punctuation() => RubyNeighborKind::Punctuation,
        _ if ch.is_ascii_alphanumeric() => RubyNeighborKind::LatinOrDigit,
        _ => RubyNeighborKind::Other,
    }
}

/// Description of an external character immediately preceding or following a ruby compound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RubyNeighbor {
    pub ch: char,
    pub advance_px: f64,
    /// True if this neighbor itself carries a ruby annotation (blocks overhang to prevent collision).
    pub has_ruby: bool,
}

impl RubyNeighbor {
    pub const fn new(ch: char, advance_px: f64) -> Self {
        Self {
            ch,
            advance_px,
            has_ruby: false,
        }
    }

    pub const fn with_ruby(mut self) -> Self {
        self.has_ruby = true;
        self
    }
}

/// Surrounding inline context governing left/right JLREQ/KLREQ overhang allowances.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OverhangContext {
    pub left: Option<RubyNeighbor>,
    pub right: Option<RubyNeighbor>,
    /// True when the ruby run begins at the left edge of a visual line (blocks left overhang).
    pub at_line_start: bool,
    /// True when the ruby run ends at the right edge of a visual line (blocks right overhang).
    pub at_line_end: bool,
}

/// Configuration for the advanced Group / Mono / Jukugo ruby solver.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdvancedRubyConfig {
    pub mode: RubyMode,
    pub position: RubyPosition,
    pub align: RubyAlign,
    /// Ruby font size ratio relative to main base font size (default `0.5`).
    pub ruby_size_ratio: f64,
    /// Maximum overhang into an eligible adjacent character in main em units (default `0.5`).
    pub max_overhang_em: f64,
    pub allow_overhang_hiragana: bool,
    pub allow_overhang_katakana: bool,
    pub allow_overhang_hangul: bool,
    pub allow_overhang_punctuation: bool,
    /// JLREQ §3.3.5 prohibits overhang over Kanji/Hanja (`false` by default).
    pub allow_overhang_ideograph: bool,
    /// Minimum horizontal clearance between consecutive ruby segments in Jukugo mode (px).
    pub jukugo_min_ruby_gap_px: f64,
}

impl Default for AdvancedRubyConfig {
    fn default() -> Self {
        Self::jlreq_klreq(RubyMode::Jukugo)
    }
}

impl AdvancedRubyConfig {
    /// Standard JLREQ / KLREQ configuration with `0.5em` overhang over Hiragana/Katakana/Hangul/punctuation.
    pub const fn jlreq_klreq(mode: RubyMode) -> Self {
        Self {
            mode,
            position: RubyPosition::Top,
            align: RubyAlign::Divide,
            ruby_size_ratio: 0.5,
            max_overhang_em: DEFAULT_MAX_RUBY_OVERHANG_EM,
            allow_overhang_hiragana: true,
            allow_overhang_katakana: true,
            allow_overhang_hangul: true,
            allow_overhang_punctuation: true,
            allow_overhang_ideograph: false,
            jukugo_min_ruby_gap_px: 0.0,
        }
    }

    /// Strict no-overhang configuration (`max_overhang_em = 0.0`).
    pub const fn no_overhang(mode: RubyMode) -> Self {
        Self {
            max_overhang_em: 0.0,
            ..Self::jlreq_klreq(mode)
        }
    }

    /// Return `true` if ruby is permitted to overhang `neighbor`.
    pub fn can_overhang_neighbor(&self, neighbor: RubyNeighbor) -> bool {
        if neighbor.has_ruby || self.max_overhang_em <= 0.0 || neighbor.advance_px <= 0.0 {
            return false;
        }
        match classify_ruby_neighbor(neighbor.ch) {
            RubyNeighborKind::Hiragana => self.allow_overhang_hiragana,
            RubyNeighborKind::Katakana => self.allow_overhang_katakana,
            RubyNeighborKind::Hangul => self.allow_overhang_hangul,
            RubyNeighborKind::Punctuation => self.allow_overhang_punctuation,
            RubyNeighborKind::Ideograph => self.allow_overhang_ideograph,
            RubyNeighborKind::LatinOrDigit | RubyNeighborKind::Other => false,
        }
    }

    /// Maximum allowed overhang distance in CSS px for one side.
    pub fn max_side_overhang_px(
        &self,
        neighbor: Option<RubyNeighbor>,
        at_line_edge: bool,
        main_font_size_px: f64,
    ) -> f64 {
        if at_line_edge {
            return 0.0;
        }
        let Some(n) = neighbor else {
            return 0.0;
        };
        if !self.can_overhang_neighbor(n) {
            return 0.0;
        }
        let cap_em = self.max_overhang_em.clamp(0.0, 1.0) * main_font_size_px.max(0.0);
        cap_em.min(n.advance_px.max(0.0))
    }
}

/// One `(base, ruby)` pairing inside a Mono, Group, or Jukugo ruby run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RubyPairInput {
    pub base_text: String,
    pub ruby_text: String,
}

impl RubyPairInput {
    pub fn new(base_text: impl Into<String>, ruby_text: impl Into<String>) -> Self {
        Self {
            base_text: base_text.into(),
            ruby_text: ruby_text.into(),
        }
    }
}

/// A positioned base or ruby text fragment relative to the ruby box origin (`x = 0.0`).
#[derive(Debug, Clone, PartialEq)]
pub struct PositionedRubySegment {
    pub text: String,
    /// Relative X coordinate from the base box's left edge (may be `< 0.0` when overhanging left).
    pub x_px: f64,
    pub width_px: f64,
    /// Originating pair index inside `pairs` (`0` for unified Group ruby).
    pub pair_index: usize,
}

/// Complete solved geometry for an advanced Mono / Group / Jukugo ruby compound.
#[derive(Debug, Clone, PartialEq)]
pub struct AdvancedRubyLayout {
    pub mode: RubyMode,
    pub position: RubyPosition,
    pub main_font_size_px: f64,
    pub ruby_font_size_px: f64,
    /// Natural sum of base character advances before any ruby-driven expansion (px).
    pub base_natural_width_px: f64,
    /// Natural sum of ruby annotation advances (px).
    pub ruby_natural_width_px: f64,
    /// Actual ruby overhang extending into the left neighbor (px, `>= 0.0`).
    pub left_overhang_px: f64,
    /// Actual ruby overhang extending into the right neighbor (px, `>= 0.0`).
    pub right_overhang_px: f64,
    /// Extra horizontal space added to the base box AFTER overhang absorption (`0.0` = zero distortion).
    pub base_expansion_px: f64,
    /// Final inline advance occupied by the base text on the line (`base_natural_width_px + base_expansion_px`).
    pub effective_box_width_px: f64,
    /// Relative Y offset of the ruby baseline from the base text baseline (Y-down px).
    pub ruby_baseline_offset_y: f64,
    /// Visual ascent above main baseline including top ruby (px).
    pub visual_ascent_px: f64,
    /// Visual descent below main baseline including bottom ruby (px).
    pub visual_descent_px: f64,
    /// Positioned base fragments inside `[0.0, effective_box_width_px]`.
    pub base_segments: Vec<PositionedRubySegment>,
    /// Positioned ruby fragments inside `[-left_overhang_px, effective_box_width_px + right_overhang_px]`.
    pub ruby_segments: Vec<PositionedRubySegment>,
    /// True in Jukugo mode when at least one ruby segment borrowed width above a sibling base char.
    pub jukugo_spilled_internally: bool,
}

fn measure_text_width(text: &str, category: FontCategory, font_size_px: f64, bold: bool) -> f64 {
    text.chars()
        .map(|ch| measure_glyph_advance_for_category_px(ch, category, font_size_px, bold))
        .sum()
}

/// Distribute `text` characters inside `[origin_x, origin_x + target_width]` honoring `align`.
#[allow(clippy::too_many_arguments)]
fn layout_aligned_chars(
    text: &str,
    origin_x: f64,
    target_width: f64,
    align: RubyAlign,
    category: FontCategory,
    font_size_px: f64,
    bold: bool,
    pair_index: usize,
) -> Vec<PositionedRubySegment> {
    let chars: Vec<(char, f64)> = text
        .chars()
        .map(|ch| {
            (
                ch,
                measure_glyph_advance_for_category_px(ch, category, font_size_px, bold),
            )
        })
        .collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let nat_w: f64 = chars.iter().map(|&(_, w)| w).sum();
    let slack = (target_width - nat_w).max(0.0);
    if slack <= 1e-6 {
        return vec![PositionedRubySegment {
            text: text.to_string(),
            x_px: origin_x,
            width_px: nat_w,
            pair_index,
        }];
    }

    match align {
        RubyAlign::Left => vec![PositionedRubySegment {
            text: text.to_string(),
            x_px: origin_x,
            width_px: nat_w,
            pair_index,
        }],
        RubyAlign::Right => vec![PositionedRubySegment {
            text: text.to_string(),
            x_px: origin_x + slack,
            width_px: nat_w,
            pair_index,
        }],
        RubyAlign::Center => vec![PositionedRubySegment {
            text: text.to_string(),
            x_px: origin_x + slack * 0.5,
            width_px: nat_w,
            pair_index,
        }],
        RubyAlign::Distribute | RubyAlign::Justify => {
            let n = chars.len();
            if n == 1 {
                return vec![PositionedRubySegment {
                    text: text.to_string(),
                    x_px: origin_x + slack * 0.5,
                    width_px: nat_w,
                    pair_index,
                }];
            }
            let gap = slack / (n - 1) as f64;
            let mut cursor = origin_x;
            let mut out = Vec::with_capacity(n);
            for (idx, (ch, w)) in chars.into_iter().enumerate() {
                out.push(PositionedRubySegment {
                    text: ch.to_string(),
                    x_px: cursor,
                    width_px: w,
                    pair_index,
                });
                cursor += w;
                if idx + 1 < n {
                    cursor += gap;
                }
            }
            out
        }
        RubyAlign::Divide => {
            // Classic JLREQ `1 : 2 : 1` distribution: half-gap outer margins, full-gap inner rhythm
            let n = chars.len();
            let inner_gap = slack / n as f64;
            let margin = inner_gap * 0.5;
            let mut cursor = origin_x + margin;
            let mut out = Vec::with_capacity(n);
            for (idx, (ch, w)) in chars.into_iter().enumerate() {
                out.push(PositionedRubySegment {
                    text: ch.to_string(),
                    x_px: cursor,
                    width_px: w,
                    pair_index,
                });
                cursor += w;
                if idx + 1 < n {
                    cursor += inner_gap;
                }
            }
            out
        }
    }
}

/// Allocate excess ruby width `excess > 0` across left/right available overhang capacities,
/// returning `(left_hang_px, right_hang_px, remaining_base_expansion_px)`.
fn allocate_overhang(excess: f64, avail_left: f64, avail_right: f64) -> (f64, f64, f64) {
    if excess <= 1e-6 {
        return (0.0, 0.0, 0.0);
    }
    let half = excess * 0.5;
    let mut left = half.min(avail_left);
    let mut right = half.min(avail_right);
    let mut rem = (excess - left - right).max(0.0);

    // If one side still has overhang headroom while the opposite side hit a Kanji/edge cap,
    // use remaining headroom per JLREQ §3.3.5.
    if rem > 1e-6 && left < avail_left {
        let extra = rem.min(avail_left - left);
        left += extra;
        rem -= extra;
    }
    if rem > 1e-6 && right < avail_right {
        let extra = rem.min(avail_right - right);
        right += extra;
        rem -= extra;
    }

    (left, right, rem.max(0.0))
}

fn compute_vertical_ruby_metrics(
    position: RubyPosition,
    main_fs: f64,
    ruby_fs: f64,
) -> (f64, f64, f64) {
    let main_ascent = main_fs * 0.88;
    let main_descent = main_fs * 0.16;
    let ruby_ascent = ruby_fs * 0.88;
    let ruby_descent = ruby_fs * 0.16;
    let gap = (main_fs * 0.08).max(0.8);

    match position {
        RubyPosition::Top => {
            let ruby_bl = -(main_ascent + gap + ruby_descent);
            (
                ruby_bl,
                main_ascent + gap + ruby_descent + ruby_ascent,
                main_descent,
            )
        }
        RubyPosition::Bottom => {
            let ruby_bl = main_descent + gap + ruby_ascent;
            (
                ruby_bl,
                main_ascent,
                main_descent + gap + ruby_ascent + ruby_descent,
            )
        }
        RubyPosition::Center => {
            let ruby_bl = -(main_ascent - ruby_ascent) * 0.5;
            (
                ruby_bl,
                main_ascent.max(ruby_ascent),
                main_descent.max(ruby_descent),
            )
        }
    }
}

/// Solve an advanced Group, Mono, or Jukugo ruby layout with JLREQ/KLREQ overhang rules.
pub fn solve_advanced_ruby(
    pairs: &[RubyPairInput],
    main_font_size_px: f64,
    category: FontCategory,
    bold: bool,
    config: &AdvancedRubyConfig,
    context: &OverhangContext,
) -> AdvancedRubyLayout {
    let main_fs = main_font_size_px.max(1.0);
    let ratio = config.ruby_size_ratio.clamp(0.15, 1.5);
    let ruby_fs = (main_fs * ratio).max(1.0);
    let (ruby_baseline_offset_y, visual_ascent_px, visual_descent_px) =
        compute_vertical_ruby_metrics(config.position, main_fs, ruby_fs);

    let avail_left = config.max_side_overhang_px(context.left, context.at_line_start, main_fs);
    let avail_right = config.max_side_overhang_px(context.right, context.at_line_end, main_fs);

    if pairs.is_empty() {
        return AdvancedRubyLayout {
            mode: config.mode,
            position: config.position,
            main_font_size_px: main_fs,
            ruby_font_size_px: ruby_fs,
            base_natural_width_px: 0.0,
            ruby_natural_width_px: 0.0,
            left_overhang_px: 0.0,
            right_overhang_px: 0.0,
            base_expansion_px: 0.0,
            effective_box_width_px: 0.0,
            ruby_baseline_offset_y,
            visual_ascent_px,
            visual_descent_px,
            base_segments: Vec::new(),
            ruby_segments: Vec::new(),
            jukugo_spilled_internally: false,
        };
    }

    match config.mode {
        RubyMode::Group => solve_group_ruby(
            pairs,
            main_fs,
            ruby_fs,
            category,
            bold,
            config,
            avail_left,
            avail_right,
            (ruby_baseline_offset_y, visual_ascent_px, visual_descent_px),
        ),
        RubyMode::Mono => solve_mono_ruby(
            pairs,
            main_fs,
            ruby_fs,
            category,
            bold,
            config,
            avail_left,
            avail_right,
            (ruby_baseline_offset_y, visual_ascent_px, visual_descent_px),
        ),
        RubyMode::Jukugo => solve_jukugo_ruby(
            pairs,
            main_fs,
            ruby_fs,
            category,
            bold,
            config,
            avail_left,
            avail_right,
            (ruby_baseline_offset_y, visual_ascent_px, visual_descent_px),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn solve_group_ruby(
    pairs: &[RubyPairInput],
    main_fs: f64,
    ruby_fs: f64,
    category: FontCategory,
    bold: bool,
    config: &AdvancedRubyConfig,
    avail_left: f64,
    avail_right: f64,
    v_metrics: (f64, f64, f64),
) -> AdvancedRubyLayout {
    let base_text: String = pairs.iter().map(|p| p.base_text.as_str()).collect();
    let ruby_text: String = pairs.iter().map(|p| p.ruby_text.as_str()).collect();
    let base_w = measure_text_width(&base_text, category, main_fs, bold);
    let ruby_w = measure_text_width(&ruby_text, category, ruby_fs, false);

    let excess = (ruby_w - base_w).max(0.0);
    let (left_overhang_px, right_overhang_px, base_expansion_px) =
        allocate_overhang(excess, avail_left, avail_right);
    let effective_box_width_px = base_w + base_expansion_px;

    let base_segments = layout_aligned_chars(
        &base_text,
        0.0,
        effective_box_width_px,
        config.align,
        category,
        main_fs,
        bold,
        0,
    );
    let ruby_span_w = effective_box_width_px + left_overhang_px + right_overhang_px;
    let ruby_segments = layout_aligned_chars(
        &ruby_text,
        -left_overhang_px,
        ruby_span_w,
        config.align,
        category,
        ruby_fs,
        false,
        0,
    );

    AdvancedRubyLayout {
        mode: RubyMode::Group,
        position: config.position,
        main_font_size_px: main_fs,
        ruby_font_size_px: ruby_fs,
        base_natural_width_px: base_w,
        ruby_natural_width_px: ruby_w,
        left_overhang_px,
        right_overhang_px,
        base_expansion_px,
        effective_box_width_px,
        ruby_baseline_offset_y: v_metrics.0,
        visual_ascent_px: v_metrics.1,
        visual_descent_px: v_metrics.2,
        base_segments,
        ruby_segments,
        jukugo_spilled_internally: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn solve_mono_ruby(
    pairs: &[RubyPairInput],
    main_fs: f64,
    ruby_fs: f64,
    category: FontCategory,
    bold: bool,
    config: &AdvancedRubyConfig,
    avail_left: f64,
    avail_right: f64,
    v_metrics: (f64, f64, f64),
) -> AdvancedRubyLayout {
    let n = pairs.len();
    let mut base_natural_width_px = 0.0;
    let mut ruby_natural_width_px = 0.0;
    let mut base_expansion_px = 0.0;
    let mut left_overhang_px = 0.0;
    let mut right_overhang_px = 0.0;
    let mut cursor_x = 0.0;
    let mut base_segments = Vec::with_capacity(n);
    let mut ruby_segments = Vec::with_capacity(n);

    for (idx, pair) in pairs.iter().enumerate() {
        let bw = measure_text_width(&pair.base_text, category, main_fs, bold);
        let rw = measure_text_width(&pair.ruby_text, category, ruby_fs, false);
        base_natural_width_px += bw;
        ruby_natural_width_px += rw;

        // Mono ruby: internal siblings NEVER borrow space from each other;
        // only the outer boundaries (pair 0 left, pair n-1 right) may overhang external neighbors.
        let cell_avail_l = if idx == 0 { avail_left } else { 0.0 };
        let cell_avail_r = if idx + 1 == n { avail_right } else { 0.0 };

        let excess = (rw - bw).max(0.0);
        let (lh, rh, exp) = allocate_overhang(excess, cell_avail_l, cell_avail_r);
        if idx == 0 {
            left_overhang_px = lh;
        }
        if idx + 1 == n {
            right_overhang_px = rh;
        }
        base_expansion_px += exp;

        let cell_w = bw + exp;
        base_segments.extend(layout_aligned_chars(
            &pair.base_text,
            cursor_x,
            cell_w,
            config.align,
            category,
            main_fs,
            bold,
            idx,
        ));
        ruby_segments.extend(layout_aligned_chars(
            &pair.ruby_text,
            cursor_x - lh,
            cell_w + lh + rh,
            config.align,
            category,
            ruby_fs,
            false,
            idx,
        ));
        cursor_x += cell_w;
    }

    AdvancedRubyLayout {
        mode: RubyMode::Mono,
        position: config.position,
        main_font_size_px: main_fs,
        ruby_font_size_px: ruby_fs,
        base_natural_width_px,
        ruby_natural_width_px,
        left_overhang_px,
        right_overhang_px,
        base_expansion_px,
        effective_box_width_px: cursor_x,
        ruby_baseline_offset_y: v_metrics.0,
        visual_ascent_px: v_metrics.1,
        visual_descent_px: v_metrics.2,
        base_segments,
        ruby_segments,
        jukugo_spilled_internally: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn solve_jukugo_ruby(
    pairs: &[RubyPairInput],
    main_fs: f64,
    ruby_fs: f64,
    category: FontCategory,
    bold: bool,
    config: &AdvancedRubyConfig,
    avail_left: f64,
    avail_right: f64,
    v_metrics: (f64, f64, f64),
) -> AdvancedRubyLayout {
    let n = pairs.len();
    let min_gap = config.jukugo_min_ruby_gap_px.max(0.0);

    let mut base_widths = Vec::with_capacity(n);
    let mut ruby_widths = Vec::with_capacity(n);
    for pair in pairs {
        base_widths.push(measure_text_width(&pair.base_text, category, main_fs, bold));
        ruby_widths.push(measure_text_width(
            &pair.ruby_text,
            category,
            ruby_fs,
            false,
        ));
    }

    let base_natural_width_px: f64 = base_widths.iter().sum();
    let ruby_natural_width_px: f64 = ruby_widths.iter().sum();
    let total_ruby_needed = ruby_natural_width_px + min_gap * n.saturating_sub(1) as f64;
    let total_capacity = base_natural_width_px + avail_left + avail_right;

    let (effective_box_width_px, base_expansion_px, base_starts) =
        if total_ruby_needed <= total_capacity + 1e-6 {
            // Compound ruby fits via internal sibling sharing + external overhang: ZERO base distortion!
            let mut starts = Vec::with_capacity(n);
            let mut x = 0.0;
            for &bw in &base_widths {
                starts.push(x);
                x += bw;
            }
            (base_natural_width_px, 0.0, starts)
        } else {
            // Compound ruby still overflows even after full external overhang -> expand base cleanly.
            let exp = total_ruby_needed - total_capacity;
            let eff_w = base_natural_width_px + exp;
            let mut starts = Vec::with_capacity(n);
            if n == 1 {
                starts.push(exp * 0.5);
            } else {
                // `1 : 2 : 1` base rhythm matching JLREQ compound expansion
                let inner_gap = exp / n as f64;
                let mut x = inner_gap * 0.5;
                for (i, &bw) in base_widths.iter().enumerate() {
                    starts.push(x);
                    x += bw;
                    if i + 1 < n {
                        x += inner_gap;
                    }
                }
            }
            (eff_w, exp, starts)
        };

    // Place each pair's ruby centered over its own base character as initial proposal.
    let mut ruby_starts: Vec<f64> = (0..n)
        .map(|i| base_starts[i] + (base_widths[i] - ruby_widths[i]) * 0.5)
        .collect();

    let min_x = -avail_left;
    let max_x = effective_box_width_px + avail_right;

    // Pass 1 (Forward relaxation): enforce left boundary and non-overlapping sibling spacing.
    if ruby_starts[0] < min_x {
        ruby_starts[0] = min_x;
    }
    for i in 1..n {
        let prev_end = ruby_starts[i - 1] + ruby_widths[i - 1] + min_gap;
        if ruby_starts[i] < prev_end {
            ruby_starts[i] = prev_end;
        }
    }

    // Pass 2 (Backward relaxation): enforce right boundary, pushing sibling ruby leftward into slack!
    let last = n - 1;
    let last_end = ruby_starts[last] + ruby_widths[last];
    if last_end > max_x {
        ruby_starts[last] = (max_x - ruby_widths[last]).max(min_x);
    }
    for i in (0..last).rev() {
        let next_limit = ruby_starts[i + 1] - min_gap;
        if ruby_starts[i] + ruby_widths[i] > next_limit {
            ruby_starts[i] = (next_limit - ruby_widths[i]).max(min_x);
        }
    }

    // Pass 3 (Forward safety clamp): guarantee strict non-overlap even under floating rounding.
    for i in 1..n {
        let prev_end = ruby_starts[i - 1] + ruby_widths[i - 1] + min_gap;
        if ruby_starts[i] < prev_end {
            ruby_starts[i] = prev_end;
        }
    }

    let actual_min_ruby = ruby_starts.first().copied().unwrap_or(0.0);
    let actual_max_ruby = ruby_starts
        .last()
        .zip(ruby_widths.last())
        .map_or(0.0, |(&s, &w)| s + w);

    let left_overhang_px = (-actual_min_ruby).max(0.0);
    let right_overhang_px = (actual_max_ruby - effective_box_width_px).max(0.0);

    // Detect whether any ruby segment internally spilled across a sibling base character boundary.
    let mut jukugo_spilled_internally = false;
    if n > 1 {
        for i in 0..n {
            let b_start = base_starts[i];
            let b_end = b_start + base_widths[i];
            let r_start = ruby_starts[i];
            let r_end = r_start + ruby_widths[i];
            let spilled_left_into_sibling = i > 0 && r_start < b_start - 0.5;
            let spilled_right_into_sibling = i + 1 < n && r_end > b_end + 0.5;
            if spilled_left_into_sibling || spilled_right_into_sibling {
                jukugo_spilled_internally = true;
                break;
            }
        }
    }

    let mut base_segments = Vec::with_capacity(n);
    let mut ruby_segments = Vec::with_capacity(n);
    for i in 0..n {
        base_segments.push(PositionedRubySegment {
            text: pairs[i].base_text.clone(),
            x_px: base_starts[i],
            width_px: base_widths[i],
            pair_index: i,
        });
        if !pairs[i].ruby_text.is_empty() {
            ruby_segments.push(PositionedRubySegment {
                text: pairs[i].ruby_text.clone(),
                x_px: ruby_starts[i],
                width_px: ruby_widths[i],
                pair_index: i,
            });
        }
    }

    AdvancedRubyLayout {
        mode: RubyMode::Jukugo,
        position: config.position,
        main_font_size_px: main_fs,
        ruby_font_size_px: ruby_fs,
        base_natural_width_px,
        ruby_natural_width_px,
        left_overhang_px,
        right_overhang_px,
        base_expansion_px,
        effective_box_width_px,
        ruby_baseline_offset_y: v_metrics.0,
        visual_ascent_px: v_metrics.1,
        visual_descent_px: v_metrics.2,
        base_segments,
        ruby_segments,
        jukugo_spilled_internally,
    }
}

impl AdvancedRubyLayout {
    /// Emit concrete Paint IR v2 [`PaintCommand::DrawText`] commands for all positioned base
    /// and ruby segments anchored at `(box_x, main_baseline_y)`.
    pub fn emit_paint_commands(
        &self,
        box_x: f64,
        main_baseline_y: f64,
        font_family: &str,
        color: PaintColor,
        bold: bool,
        italic: bool,
    ) -> Vec<PaintCommand> {
        let mut cmds = Vec::with_capacity(self.base_segments.len() + self.ruby_segments.len());

        for seg in &self.base_segments {
            cmds.push(PaintCommand::DrawText {
                x: box_x + seg.x_px,
                y: main_baseline_y,
                text: seg.text.clone(),
                font_family: font_family.to_string(),
                font_resource_id: None,
                font_size_px: self.main_font_size_px,
                bold,
                italic,
                color,
                width_px: seg.width_px,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: None,
                editor_only: false,
            });
        }

        let ruby_y = main_baseline_y + self.ruby_baseline_offset_y;
        for seg in &self.ruby_segments {
            cmds.push(PaintCommand::DrawText {
                x: box_x + seg.x_px,
                y: ruby_y,
                text: seg.text.clone(),
                font_family: font_family.to_string(),
                font_resource_id: None,
                font_size_px: self.ruby_font_size_px,
                bold: false,
                italic,
                color,
                width_px: seg.width_px,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: None,
                editor_only: false,
            });
        }

        cmds
    }
}
