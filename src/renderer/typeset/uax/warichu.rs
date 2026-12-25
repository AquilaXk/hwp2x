//! Inline Dual-Row `Warichu` (`주석 두줄쓰기` / `割注`) & `Bouten` (`방점` / `강조점` / `傍点`)
//! Layout and PaintCommand Emitters.
//!
//! - **Warichu (`주석 두줄쓰기`)**: Splits an inline commentary span into two balanced stacked
//!   half-size rows respecting UAX #14 line-break rules (never stranding closing punctuation or
//!   breaking mid-word when a clean break exists), supports optional full-height enclosing
//!   parentheses, multi-line wrapping across line boundaries, and `PaintCommand` emission.
//! - **Bouten (`방점` / `傍点`)**: Computes emphasis mark positions centered above each eligible
//!   glyph in horizontal mode or centered to the right flank in vertical (`tategaki`) mode,
//!   honoring KLREQ/JLREQ punctuation-skip policies and Hancom [`SymMark`] styles.

use crate::model::SymMark;
use crate::paint::{PaintColor, PaintCommand, TextDecorations};
use crate::renderer::font_env::FontCategory;
use crate::renderer::font_metrics::measure_glyph_advance_for_category_px;
use crate::renderer::typeset::uax::tables::char_props;
use crate::renderer::typeset::uax::uax14::{Uax14Config, line_break_opportunities_with_config};

// ============================================================================
// Warichu (`주석 두줄쓰기` / `割注`)
// ============================================================================

/// Horizontal alignment of the two stacked rows inside a [`WarichuBox`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WarichuAlign {
    /// Flush left inside the warichu box (KLREQ/JLREQ default).
    #[default]
    Start,
    /// Center both rows horizontally inside `inner_width_px`.
    Center,
    /// Justify the top row across `inner_width_px` and left-align the bottom row.
    Justify,
}

/// Configuration for inline dual-row [`WarichuBox`] layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WarichuConfig {
    /// Surrounding body text font size (px).
    pub body_font_size_px: f64,
    /// Font size scale factor for warichu rows relative to body text (typically `0.5`).
    pub scale: f64,
    /// Vertical gap between top and bottom rows as a fraction of `body_font_size_px` (typically `0.06`).
    pub row_gap_ratio: f64,
    /// Optional opening bracket drawn at full body height (e.g., `Some('（')` or `Some('(')`).
    pub open_bracket: Option<char>,
    /// Optional closing bracket drawn at full body height (e.g., `Some('）')` or `Some(')')`).
    pub close_bracket: Option<char>,
    /// Horizontal alignment of the two rows.
    pub align: WarichuAlign,
    /// Font category used for glyph advance estimation.
    pub category: FontCategory,
    pub bold: bool,
}

impl WarichuConfig {
    /// Standard Hancom / JLREQ warichu defaults (50% font size, full-width parentheses `（...）`).
    pub fn hancom_default(body_font_size_px: f64) -> Self {
        Self {
            body_font_size_px: body_font_size_px.max(1.0),
            scale: 0.5,
            row_gap_ratio: 0.06,
            open_bracket: Some('（'),
            close_bracket: Some('）'),
            align: WarichuAlign::Start,
            category: FontCategory::CjkSerif,
            bold: false,
        }
    }

    /// Warichu defaults without enclosing brackets.
    pub fn unbracketed(body_font_size_px: f64) -> Self {
        Self {
            open_bracket: None,
            close_bracket: None,
            ..Self::hancom_default(body_font_size_px)
        }
    }

    #[inline]
    pub fn warichu_font_size_px(&self) -> f64 {
        (self.body_font_size_px * self.scale.clamp(0.35, 0.65)).max(1.0)
    }
}

/// One of the two stacked rows inside a [`WarichuBox`].
#[derive(Debug, Clone, PartialEq)]
pub struct WarichuRow {
    pub text: String,
    /// Horizontal offset relative to the box's left edge (px).
    pub rel_x: f64,
    /// Baseline Y offset relative to the body text baseline (negative = above baseline in Y-down).
    pub rel_baseline_y: f64,
    /// Natural measured width of `text` at `warichu_font_size_px` (px).
    pub width_px: f64,
    /// Extra per-character tracking distributed when `WarichuAlign::Justify` is active (px).
    pub extra_tracking_px: f64,
}

/// Solved inline dual-row warichu box geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct WarichuBox {
    pub body_font_size_px: f64,
    pub warichu_font_size_px: f64,
    pub open_bracket: Option<char>,
    pub close_bracket: Option<char>,
    pub open_bracket_width_px: f64,
    pub close_bracket_width_px: f64,
    /// Width of the inner dual-row area (`max(top.width_px, bottom.width_px)`).
    pub inner_width_px: f64,
    /// Total inline advance occupied by this warichu box (`open + inner + close`).
    pub box_width_px: f64,
    /// Combined vertical height of both rows plus inter-row gap (px).
    pub total_height_px: f64,
    /// Visual ascent required above the body baseline (px).
    pub ascent_px: f64,
    /// Visual descent required below the body baseline (px).
    pub descent_px: f64,
    pub top_row: WarichuRow,
    pub bottom_row: WarichuRow,
}

fn measure_str_chars(
    text: &str,
    category: FontCategory,
    font_size_px: f64,
    bold: bool,
) -> (Vec<usize>, Vec<f64>) {
    let mut byte_offsets = Vec::new();
    let mut prefix_widths = vec![0.0f64];
    let mut acc = 0.0f64;
    for (b, ch) in text.char_indices() {
        byte_offsets.push(b);
        acc += measure_glyph_advance_for_category_px(ch, category, font_size_px, bold);
        prefix_widths.push(acc);
    }
    byte_offsets.push(text.len());
    (byte_offsets, prefix_widths)
}

fn measure_slice_width(text: &str, category: FontCategory, font_size_px: f64, bold: bool) -> f64 {
    text.chars()
        .map(|ch| measure_glyph_advance_for_category_px(ch, category, font_size_px, bold))
        .sum()
}

/// Find the optimal balanced 2-row split byte offset in `text`, respecting UAX #14 break points.
///
/// Objective:
/// 1. Minimize `max(top_width, bottom_width)` so the inline box is as compact as possible.
/// 2. Prefer `top_width >= bottom_width` (JLREQ/KLREQ rule: upper line >= lower line).
/// 3. Break ties by minimizing `|top_width - bottom_width|`.
pub fn split_warichu_two_rows<'a>(text: &'a str, config: &WarichuConfig) -> (&'a str, &'a str) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return ("", "");
    }
    let char_count = trimmed.chars().count();
    if char_count <= 1 {
        return (trimmed, "");
    }

    let w_size = config.warichu_font_size_px();
    let (byte_offsets, prefix) = measure_str_chars(trimmed, config.category, w_size, config.bold);

    // Collect valid interior UAX #14 break offsets
    let uax_cfg = Uax14Config::standard_uax14();
    let breaks = line_break_opportunities_with_config(trimmed, &uax_cfg);
    let mut candidate_bytes: Vec<usize> = breaks
        .into_iter()
        .filter(|pt| pt.byte_offset > 0 && pt.byte_offset < trimmed.len())
        .map(|pt| pt.byte_offset)
        .collect();

    // If UAX #14 found no interior breaks (e.g. a single long Latin token), fall back to char indices
    if candidate_bytes.is_empty() {
        candidate_bytes.extend(byte_offsets[1..char_count].iter().copied());
    }

    let mut best_split = trimmed.len();
    let mut best_score = (f64::INFINITY, true, f64::INFINITY);

    for split_byte in candidate_bytes {
        let top_raw = &trimmed[..split_byte];
        let bot_raw = &trimmed[split_byte..];
        let top = top_raw.trim_end();
        let bot = bot_raw.trim_start();
        if top.is_empty() {
            continue;
        }
        let w_top = if top.len() == top_raw.len() {
            if let Ok(idx) = byte_offsets.binary_search(&split_byte) {
                prefix[idx]
            } else {
                measure_slice_width(top, config.category, w_size, config.bold)
            }
        } else {
            measure_slice_width(top, config.category, w_size, config.bold)
        };
        let w_bot = measure_slice_width(bot, config.category, w_size, config.bold);

        let max_w = w_top.max(w_bot);
        // Prefer top >= bottom (bottom_heavier == false sorts before true)
        let bottom_heavier = w_bot > w_top + 1e-3;
        let imbalance = (w_top - w_bot).abs();

        let better = if (max_w - best_score.0).abs() > 0.25 {
            max_w < best_score.0
        } else if bottom_heavier != best_score.1 {
            !bottom_heavier
        } else {
            imbalance < best_score.2
        };

        if better {
            best_score = (max_w, bottom_heavier, imbalance);
            best_split = split_byte;
        }
    }

    let top = trimmed[..best_split].trim_end();
    let bot = trimmed[best_split..].trim_start();
    (top, bot)
}

fn build_warichu_box(
    top_text: &str,
    bottom_text: &str,
    open_bracket: Option<char>,
    close_bracket: Option<char>,
    config: &WarichuConfig,
) -> WarichuBox {
    let body_sz = config.body_font_size_px.max(1.0);
    let w_sz = config.warichu_font_size_px();

    let open_w = open_bracket
        .map(|ch| measure_glyph_advance_for_category_px(ch, config.category, body_sz, config.bold))
        .unwrap_or(0.0);
    let close_w = close_bracket
        .map(|ch| measure_glyph_advance_for_category_px(ch, config.category, body_sz, config.bold))
        .unwrap_or(0.0);

    let top_w = measure_slice_width(top_text, config.category, w_sz, config.bold);
    let bot_w = measure_slice_width(bottom_text, config.category, w_sz, config.bold);
    let inner_w = top_w.max(bot_w);
    let box_w = open_w + inner_w + close_w;

    let row_gap_px = (config.row_gap_ratio.max(0.0)) * body_sz;
    let total_height_px = 2.0 * w_sz + row_gap_px;

    // Body text visual centerline is ~0.35em above baseline (Y-down coordinates)
    let center_y = -0.35 * body_sz;
    let top_edge_y = center_y - total_height_px * 0.5;
    let bottom_edge_y = center_y + total_height_px * 0.5;

    let top_baseline_y = top_edge_y + 0.80 * w_sz;
    let bottom_baseline_y = top_edge_y + w_sz + row_gap_px + 0.80 * w_sz;

    let (top_rel_x, top_tracking) = match config.align {
        WarichuAlign::Start => (open_w, 0.0),
        WarichuAlign::Center => (open_w + (inner_w - top_w) * 0.5, 0.0),
        WarichuAlign::Justify => {
            let n_chars = top_text.chars().count();
            let extra = if n_chars > 1 && inner_w > top_w + 1e-3 {
                (inner_w - top_w) / (n_chars - 1) as f64
            } else {
                0.0
            };
            (open_w, extra)
        }
    };

    let bot_rel_x = match config.align {
        WarichuAlign::Start | WarichuAlign::Justify => open_w,
        WarichuAlign::Center => open_w + (inner_w - bot_w) * 0.5,
    };

    WarichuBox {
        body_font_size_px: body_sz,
        warichu_font_size_px: w_sz,
        open_bracket,
        close_bracket,
        open_bracket_width_px: open_w,
        close_bracket_width_px: close_w,
        inner_width_px: inner_w,
        box_width_px: box_w,
        total_height_px,
        ascent_px: (-top_edge_y).max(0.80 * body_sz),
        descent_px: bottom_edge_y.max(0.20 * body_sz),
        top_row: WarichuRow {
            text: top_text.to_string(),
            rel_x: top_rel_x,
            rel_baseline_y: top_baseline_y,
            width_px: top_w,
            extra_tracking_px: top_tracking,
        },
        bottom_row: WarichuRow {
            text: bottom_text.to_string(),
            rel_x: bot_rel_x,
            rel_baseline_y: bottom_baseline_y,
            width_px: bot_w,
            extra_tracking_px: 0.0,
        },
    }
}

/// Lay out `text` as a single balanced dual-row [`WarichuBox`].
pub fn layout_warichu(text: &str, config: &WarichuConfig) -> WarichuBox {
    let (top, bottom) = split_warichu_two_rows(text, config);
    build_warichu_box(
        top,
        bottom,
        config.open_bracket,
        config.close_bracket,
        config,
    )
}

/// Lay out `text` as one or more [`WarichuBox`] fragments when a long warichu annotation must
/// wrap across line boundaries (`first_line_avail_px` on the starting line, then
/// `continuation_line_avail_px` on each following line).
///
/// The opening bracket appears only on the first fragment and the closing bracket appears only
/// on the final fragment, matching JLREQ/KLREQ warichu line-breaking rules.
pub fn layout_warichu_wrapped(
    text: &str,
    first_line_avail_px: f64,
    continuation_line_avail_px: f64,
    config: &WarichuConfig,
) -> Vec<WarichuBox> {
    let whole = layout_warichu(text, config);
    if whole.box_width_px <= first_line_avail_px + 1e-6 || text.trim().is_empty() {
        return vec![whole];
    }

    let mut remaining = text.trim();
    let mut boxes = Vec::new();
    let mut is_first = true;

    while !remaining.is_empty() {
        let avail = if is_first {
            first_line_avail_px.max(config.body_font_size_px)
        } else {
            continuation_line_avail_px.max(config.body_font_size_px)
        };
        let open_br = if is_first { config.open_bracket } else { None };

        // Check if entire remainder fits on this line with closing bracket
        let trial_end = build_warichu_box(
            split_warichu_two_rows(remaining, config).0,
            split_warichu_two_rows(remaining, config).1,
            open_br,
            config.close_bracket,
            config,
        );
        if trial_end.box_width_px <= avail + 1e-6 {
            boxes.push(trial_end);
            break;
        }

        // Find longest prefix (at UAX #14 break or char boundary) whose 2-row box fits `avail`
        let uax_cfg = Uax14Config::standard_uax14();
        let breaks: Vec<usize> = line_break_opportunities_with_config(remaining, &uax_cfg)
            .into_iter()
            .filter(|pt| pt.byte_offset > 0 && pt.byte_offset < remaining.len())
            .map(|pt| pt.byte_offset)
            .collect();

        let char_ends: Vec<usize> = remaining.char_indices().skip(1).map(|(b, _)| b).collect();

        let candidates = if breaks.is_empty() {
            &char_ends
        } else {
            &breaks
        };

        let mut chosen: Option<(usize, WarichuBox)> = None;
        for &cut in candidates {
            let chunk = remaining[..cut].trim();
            if chunk.is_empty() {
                continue;
            }
            let (t, b) = split_warichu_two_rows(chunk, config);
            let candidate_box = build_warichu_box(t, b, open_br, None, config);
            if candidate_box.box_width_px <= avail + 1e-6 {
                chosen = Some((cut, candidate_box));
            } else if chosen.is_some() {
                break;
            }
        }

        match chosen {
            Some((cut, b)) => {
                boxes.push(b);
                remaining = remaining[cut..].trim_start();
            }
            None => {
                // Force at least one character to guarantee forward progress
                let first_end = remaining
                    .chars()
                    .next()
                    .map_or(remaining.len(), char::len_utf8);
                let chunk = &remaining[..first_end];
                let close_br = if first_end >= remaining.len() {
                    config.close_bracket
                } else {
                    None
                };
                boxes.push(build_warichu_box(chunk, "", open_br, close_br, config));
                remaining = remaining[first_end..].trim_start();
            }
        }

        is_first = false;
    }

    boxes
}

/// Emit [`PaintCommand`]s for a positioned [`WarichuBox`] anchored at `(origin_x, body_baseline_y)`.
pub fn emit_warichu_paint_commands(
    warichu: &WarichuBox,
    origin_x: f64,
    body_baseline_y: f64,
    font_family: &str,
    bold: bool,
    italic: bool,
    color: PaintColor,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::with_capacity(4);

    if let Some(open) = warichu.open_bracket {
        cmds.push(PaintCommand::DrawText {
            x: origin_x,
            y: body_baseline_y,
            text: open.to_string(),
            font_family: font_family.to_string(),
            font_resource_id: None,
            font_size_px: warichu.body_font_size_px,
            bold,
            italic,
            color,
            width_px: warichu.open_bracket_width_px,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        });
    }

    if !warichu.top_row.text.is_empty() {
        cmds.push(PaintCommand::DrawText {
            x: origin_x + warichu.top_row.rel_x,
            y: body_baseline_y + warichu.top_row.rel_baseline_y,
            text: warichu.top_row.text.clone(),
            font_family: font_family.to_string(),
            font_resource_id: None,
            font_size_px: warichu.warichu_font_size_px,
            bold,
            italic,
            color,
            width_px: warichu.top_row.width_px,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        });
    }

    if !warichu.bottom_row.text.is_empty() {
        cmds.push(PaintCommand::DrawText {
            x: origin_x + warichu.bottom_row.rel_x,
            y: body_baseline_y + warichu.bottom_row.rel_baseline_y,
            text: warichu.bottom_row.text.clone(),
            font_family: font_family.to_string(),
            font_resource_id: None,
            font_size_px: warichu.warichu_font_size_px,
            bold,
            italic,
            color,
            width_px: warichu.bottom_row.width_px,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        });
    }

    if let Some(close) = warichu.close_bracket {
        cmds.push(PaintCommand::DrawText {
            x: origin_x + warichu.open_bracket_width_px + warichu.inner_width_px,
            y: body_baseline_y,
            text: close.to_string(),
            font_family: font_family.to_string(),
            font_resource_id: None,
            font_size_px: warichu.body_font_size_px,
            bold,
            italic,
            color,
            width_px: warichu.close_bracket_width_px,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        });
    }

    cmds
}

// ============================================================================
// Bouten (`방점` / `강조점` / `傍点`) Emphasis Mark Layout
// ============================================================================

/// Visual style of a `Bouten` (`방점` / emphasis mark).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoutenStyle {
    /// Filled dot (`•` / `●`)
    FilledDot,
    /// Open dot (`◦` / `○`)
    OpenDot,
    /// Filled double circle (`◉`)
    FilledDoubleCircle,
    /// Open double circle (`◎`)
    OpenDoubleCircle,
    /// Filled triangle (`▲`)
    FilledTriangle,
    /// Open triangle (`△`)
    OpenTriangle,
    /// Filled sesame dot (`﹅` / `고마점`)
    FilledSesame,
    /// Open sesame dot (`﹆`)
    OpenSesame,
    /// Caron (`ˇ`)
    Caron,
    /// Tilde (`~`)
    Tilde,
    /// Colon (`:`)
    Colon,
    /// Comma (`,`)
    Comma,
}

impl BoutenStyle {
    /// Convert a Hancom [`SymMark`] into a [`BoutenStyle`].
    pub const fn from_sym_mark(mark: SymMark) -> Option<Self> {
        match mark {
            SymMark::None => None,
            SymMark::DotAbove | SymMark::DotAbove2 | SymMark::DotMiddle => Some(Self::FilledDot),
            SymMark::RingAbove => Some(Self::OpenDot),
            SymMark::Caron => Some(Self::Caron),
            SymMark::Tilde => Some(Self::Tilde),
            SymMark::Colon => Some(Self::Colon),
            SymMark::Comma => Some(Self::Comma),
            SymMark::SesameFilled => Some(Self::FilledSesame),
            SymMark::SesameOpen => Some(Self::OpenSesame),
        }
    }

    /// Canonical Unicode glyph representing this emphasis mark.
    pub const fn glyph_char(self) -> char {
        match self {
            Self::FilledDot => '•',
            Self::OpenDot => '◦',
            Self::FilledDoubleCircle => '◉',
            Self::OpenDoubleCircle => '◎',
            Self::FilledTriangle => '▲',
            Self::OpenTriangle => '△',
            Self::FilledSesame => '﹅',
            Self::OpenSesame => '﹆',
            Self::Caron => 'ˇ',
            Self::Tilde => '~',
            Self::Colon => ':',
            Self::Comma => ',',
        }
    }
}

/// Which glyphs receive a `Bouten` emphasis mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BoutenSkipPolicy {
    /// Skip whitespace and punctuation (KLREQ/JLREQ standard `방점` rule).
    #[default]
    SkipWhitespaceAndPunctuation,
    /// Skip whitespace only (Hancom legacy `SymMark` behavior).
    SkipWhitespaceOnly,
    /// Place marks on every glyph.
    AllGlyphs,
}

/// Writing orientation for [`BoutenConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BoutenOrientation {
    /// Horizontal writing: marks placed centered **above** each glyph.
    #[default]
    Horizontal,
    /// Vertical writing (`tategaki`): marks placed centered to the **right** of each glyph.
    Vertical,
}

/// Configuration for `Bouten` (`방점`) emphasis mark layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoutenConfig {
    pub style: BoutenStyle,
    pub orientation: BoutenOrientation,
    pub skip_policy: BoutenSkipPolicy,
    /// Base body font size (px).
    pub body_font_size_px: f64,
    /// Mark size relative to body font size (typically `0.5`).
    pub mark_scale: f64,
    /// Clearance gap between glyph edge and emphasis mark center as fraction of `body_font_size_px`.
    pub gap_ratio: f64,
}

impl BoutenConfig {
    pub fn horizontal(style: BoutenStyle, body_font_size_px: f64) -> Self {
        Self {
            style,
            orientation: BoutenOrientation::Horizontal,
            skip_policy: BoutenSkipPolicy::SkipWhitespaceAndPunctuation,
            body_font_size_px: body_font_size_px.max(1.0),
            mark_scale: 0.5,
            gap_ratio: 0.18,
        }
    }

    pub fn vertical(style: BoutenStyle, body_font_size_px: f64) -> Self {
        Self {
            orientation: BoutenOrientation::Vertical,
            ..Self::horizontal(style, body_font_size_px)
        }
    }

    #[inline]
    pub fn mark_font_size_px(&self) -> f64 {
        (self.body_font_size_px * self.mark_scale.clamp(0.25, 0.75)).max(1.0)
    }
}

/// Anchor box describing a positioned base glyph for `Bouten` placement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoutenGlyphAnchor {
    pub ch: char,
    /// Glyph bounding box left X (px).
    pub x: f64,
    /// Glyph bounding box top Y (px).
    pub top_y: f64,
    /// Glyph advance width (px).
    pub width_px: f64,
    /// Glyph height (px; typically `font_size_px` or `ascent + descent`).
    pub height_px: f64,
}

/// Computed visual placement of a single `Bouten` emphasis mark.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoutenPlacement {
    /// Index into the input `anchors` slice.
    pub glyph_index: usize,
    pub mark: char,
    /// Visual center X of the emphasis mark (px).
    pub center_x: f64,
    /// Visual center Y of the emphasis mark (px).
    pub center_y: f64,
    pub mark_font_size_px: f64,
    pub orientation: BoutenOrientation,
}

fn is_bouten_eligible(ch: char, policy: BoutenSkipPolicy) -> bool {
    match policy {
        BoutenSkipPolicy::AllGlyphs => true,
        BoutenSkipPolicy::SkipWhitespaceOnly => !ch.is_whitespace() && !ch.is_control(),
        BoutenSkipPolicy::SkipWhitespaceAndPunctuation => {
            if ch.is_whitespace() || ch.is_control() {
                return false;
            }
            if ch.is_ascii_punctuation() || char_props(ch).cjk_punct().is_punct() {
                return false;
            }
            true
        }
    }
}

/// Compute `Bouten` (`방점`) emphasis mark placements for horizontal or vertical runs.
///
/// - In [`BoutenOrientation::Horizontal`], marks are centered horizontally over each eligible glyph
///   at `center_y = anchor.top_y - gap - 0.5 * mark_size`.
/// - In [`BoutenOrientation::Vertical`], marks are centered vertically alongside each eligible glyph
///   to its right flank at `center_x = anchor.x + anchor.width_px + gap + 0.5 * mark_size`.
pub fn layout_bouten(anchors: &[BoutenGlyphAnchor], config: &BoutenConfig) -> Vec<BoutenPlacement> {
    let mark = config.style.glyph_char();
    let mark_sz = config.mark_font_size_px();
    let gap_px = config.gap_ratio.max(0.0) * config.body_font_size_px;

    let mut out = Vec::new();
    for (idx, a) in anchors.iter().enumerate() {
        if !is_bouten_eligible(a.ch, config.skip_policy) {
            continue;
        }
        let (center_x, center_y) = match config.orientation {
            BoutenOrientation::Horizontal => {
                (a.x + a.width_px * 0.5, a.top_y - gap_px - mark_sz * 0.5)
            }
            BoutenOrientation::Vertical => (
                a.x + a.width_px + gap_px + mark_sz * 0.5,
                a.top_y + a.height_px * 0.5,
            ),
        };
        out.push(BoutenPlacement {
            glyph_index: idx,
            mark,
            center_x,
            center_y,
            mark_font_size_px: mark_sz,
            orientation: config.orientation,
        });
    }
    out
}

/// Emit [`PaintCommand::DrawText`] commands for computed [`BoutenPlacement`]s.
pub fn emit_bouten_paint_commands(
    placements: &[BoutenPlacement],
    font_family: &str,
    color: PaintColor,
) -> Vec<PaintCommand> {
    placements
        .iter()
        .map(|p| PaintCommand::DrawText {
            x: p.center_x - p.mark_font_size_px * 0.5,
            y: p.center_y + p.mark_font_size_px * 0.35,
            text: p.mark.to_string(),
            font_family: font_family.to_string(),
            font_resource_id: None,
            font_size_px: p.mark_font_size_px,
            bold: false,
            italic: false,
            color,
            width_px: p.mark_font_size_px,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        })
        .collect()
}
