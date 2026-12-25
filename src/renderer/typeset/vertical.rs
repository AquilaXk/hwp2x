//! Vertical Writing (`tategaki` / `세로쓰기`) & `tate-chu-yoko` (`세로중가로`) Engine (Spec §1.7).
//!
//! Features:
//! - Right-to-left column advancement, top-to-bottom glyph progression within each column.
//! - Vertical punctuation substitution (`「`→`﹁`, `(`→`︵`, `—`→`︱`, etc.).
//! - `VerticalRotateLatin` (90° clockwise Latin/digit runs) vs `VerticalUprightLatin` (stacked upright).
//! - `tate-chu-yoko` (`세로중가로`) horizontal upright 1–2 digit or short Latin clusters centered in 1 em.
//! - Vertical decoration flank anchors (underline, emphasis marks, ruby positioned to the right).

use crate::model::VerticalTextMode;
use crate::paint::{PaintColor, PaintCommand, RotatedText, TextDecorations};
use crate::renderer::font_env::FontCategory;
use crate::renderer::font_metrics::measure_glyph_advance_for_category_px;

/// Orientation of a single positioned vertical-writing item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VerticalGlyphOrientation {
    /// Upright CJK/Hangul/Kana/vertical-punctuation glyph (0° rotation).
    Upright,
    /// Rotated 90° clockwise (Latin/numeric run under `VerticalRotateLatin`).
    Rotated90Cw,
    /// Horizontal-in-vertical cluster (`tate-chu-yoko` / `세로중가로`), rendered upright centered in 1 em.
    TateChuYoko,
}

/// A single positioned glyph or run inside a vertical column.
#[derive(Debug, Clone, PartialEq)]
pub struct VerticalPositionedItem {
    /// Display text (with vertical presentation-form punctuation substituted where applicable).
    pub text: String,
    /// Original logical source text before vertical substitution.
    pub original_text: String,
    /// Column index (0 = rightmost column, advancing right-to-left).
    pub col_index: usize,
    /// Visual X coordinate (column centerline or run origin).
    pub x: f64,
    /// Visual Y coordinate (top of glyph cell or baseline anchor).
    pub y: f64,
    /// Horizontal width of this item (px).
    pub width_px: f64,
    /// Vertical advance consumed downward in the column (px).
    pub vertical_advance_px: f64,
    pub orientation: VerticalGlyphOrientation,
    /// Rotation angle in degrees (`0.0` or `90.0`).
    pub angle_deg: f64,
    /// Flank X coordinate on the right side of the column for vertical underline/SymMark/Ruby.
    pub right_flank_x: f64,
}

/// A single vertical column produced by `layout_vertical_text`.
#[derive(Debug, Clone, PartialEq)]
pub struct VerticalColumn {
    pub col_index: usize,
    /// Centerline X of this column (progressing right-to-left).
    pub center_x: f64,
    pub top_y: f64,
    pub used_height_px: f64,
    pub items: Vec<VerticalPositionedItem>,
}

/// Configuration for vertical (`tategaki`) typesetting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VerticalLayoutConfig {
    pub mode: VerticalTextMode,
    /// Right edge of the vertical text box (`box_x + box_width`).
    pub box_right_x: f64,
    /// Top edge of the vertical text box.
    pub box_top_y: f64,
    /// Available vertical height per column before wrapping to the next column on the left.
    pub column_height_px: f64,
    /// Horizontal column advance pitch (typically `font_size_px * line_spacing_ratio`).
    pub column_pitch_px: f64,
    pub font_size_px: f64,
    /// Automatically render standalone 1–2 digit ASCII runs (e.g. `25`, `12`) as `tate-chu-yoko`.
    pub auto_tate_chu_yoko_digits: bool,
}

/// Explicit inline segment for vertical layout (allowing explicit `tate-chu-yoko` spans).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerticalSegment<'a> {
    Text(&'a str),
    /// Explicitly tagged horizontal-in-vertical cluster (`세로중가로`).
    TateChuYoko(&'a str),
}

/// Substitute horizontal punctuation into Unicode Vertical Presentation Forms (Spec §1.7).
/// Returns `(substituted_char, needs_90deg_rotation_fallback)`.
pub fn vertical_punctuation_substitute(ch: char) -> (char, bool) {
    match ch {
        '「' => ('﹁', false),
        '」' => ('﹂', false),
        '『' => ('﹃', false),
        '』' => ('﹄', false),
        '(' | '（' => ('︵', false),
        ')' | '）' => ('︶', false),
        '{' | '｛' => ('︷', false),
        '}' | '｝' => ('︸', false),
        '[' | '［' => ('﹇', false),
        ']' | '］' => ('﹈', false),
        '〈' => ('︿', false),
        '〉' => ('﹀', false),
        '《' => ('︽', false),
        '》' => ('︾', false),
        '【' => ('︻', false),
        '】' => ('︼', false),
        '〔' => ('︹', false),
        '〕' => ('︺', false),
        '—' => ('︱', false),
        '–' => ('︲', false),
        '…' => ('︙', false),
        '‥' => ('︰', false),
        '、' => ('︑', false),
        '。' => ('︒', false),
        '，' => ('︐', false),
        '：' => ('︓', false),
        '；' => ('︔', false),
        '！' => ('︕', false),
        '？' => ('︖', false),
        'ー' | '〜' | '~' | '-' => (ch, true),
        _ => (ch, false),
    }
}

/// Returns `true` if `ch` is a narrow Latin / ASCII / numeric character that rotates 90° clockwise
/// under `VerticalTextMode::VerticalRotateLatin`.
#[inline]
pub fn is_vertical_rotatable_latin(ch: char) -> bool {
    ch.is_ascii_alphanumeric()
        || matches!(
            ch,
            '.' | ',' | ':' | ';' | '/' | '+' | '=' | '_' | '@' | '%'
        )
        || matches!(ch as u32, 0x00C0..=0x024F)
}

/// Lay out plain text in vertical writing (`tategaki`), progressing top-to-bottom within each
/// column and right-to-left across columns.
pub fn layout_vertical_text(
    text: &str,
    config: &VerticalLayoutConfig,
    category: FontCategory,
    bold: bool,
) -> Vec<VerticalColumn> {
    layout_vertical_segments(&[VerticalSegment::Text(text)], config, category, bold)
}

/// Lay out a sequence of `VerticalSegment`s (supporting explicit `TateChuYoko` runs as well as
/// automatic 1–2 digit `tate-chu-yoko` detection).
pub fn layout_vertical_segments(
    segments: &[VerticalSegment<'_>],
    config: &VerticalLayoutConfig,
    category: FontCategory,
    bold: bool,
) -> Vec<VerticalColumn> {
    let fs = config.font_size_px.max(1.0);
    let col_pitch = config.column_pitch_px.max(fs * 1.1);
    let max_h = config.column_height_px.max(fs);

    let mut columns: Vec<VerticalColumn> = Vec::new();
    let mut col_idx = 0usize;
    let mut cur_y = config.box_top_y;

    let col_center_x =
        |c_idx: usize| -> f64 { config.box_right_x - (c_idx as f64) * col_pitch - col_pitch * 0.5 };

    let mut cur_items: Vec<VerticalPositionedItem> = Vec::new();

    let flush_column = |columns: &mut Vec<VerticalColumn>,
                        col_idx: &mut usize,
                        cur_y: &mut f64,
                        cur_items: &mut Vec<VerticalPositionedItem>| {
        let cx = col_center_x(*col_idx);
        columns.push(VerticalColumn {
            col_index: *col_idx,
            center_x: cx,
            top_y: config.box_top_y,
            used_height_px: (*cur_y - config.box_top_y).max(0.0),
            items: std::mem::take(cur_items),
        });
        *col_idx += 1;
        *cur_y = config.box_top_y;
    };

    for seg in segments {
        match *seg {
            VerticalSegment::TateChuYoko(tcy) => {
                if tcy.is_empty() {
                    continue;
                }
                let v_adv = fs;
                if cur_y - config.box_top_y + v_adv > max_h + 1e-6 && !cur_items.is_empty() {
                    flush_column(&mut columns, &mut col_idx, &mut cur_y, &mut cur_items);
                }
                let cx = col_center_x(col_idx);
                let run_w: f64 = tcy
                    .chars()
                    .map(|c| measure_glyph_advance_for_category_px(c, category, fs * 0.82, bold))
                    .sum::<f64>()
                    .min(fs);
                cur_items.push(VerticalPositionedItem {
                    text: tcy.to_string(),
                    original_text: tcy.to_string(),
                    col_index: col_idx,
                    x: cx - run_w * 0.5,
                    y: cur_y + fs * 0.85,
                    width_px: run_w,
                    vertical_advance_px: v_adv,
                    orientation: VerticalGlyphOrientation::TateChuYoko,
                    angle_deg: 0.0,
                    right_flank_x: cx + fs * 0.55,
                });
                cur_y += v_adv;
            }
            VerticalSegment::Text(text) => {
                let chars: Vec<char> = text.chars().collect();
                let mut i = 0usize;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == '\n' {
                        flush_column(&mut columns, &mut col_idx, &mut cur_y, &mut cur_items);
                        i += 1;
                        continue;
                    }
                    if ch == '\r' {
                        i += 1;
                        continue;
                    }

                    // Auto tate-chu-yoko for standalone 1..=2 ASCII digits when enabled
                    if config.auto_tate_chu_yoko_digits && ch.is_ascii_digit() {
                        let start = i;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            i += 1;
                        }
                        let len = i - start;
                        let prev_is_latin =
                            start > 0 && is_vertical_rotatable_latin(chars[start - 1]);
                        let next_is_latin =
                            i < chars.len() && is_vertical_rotatable_latin(chars[i]);
                        if (1..=2).contains(&len) && !prev_is_latin && !next_is_latin {
                            let tcy: String = chars[start..i].iter().collect();
                            let v_adv = fs;
                            if cur_y - config.box_top_y + v_adv > max_h + 1e-6
                                && !cur_items.is_empty()
                            {
                                flush_column(
                                    &mut columns,
                                    &mut col_idx,
                                    &mut cur_y,
                                    &mut cur_items,
                                );
                            }
                            let cx = col_center_x(col_idx);
                            let run_w: f64 = tcy
                                .chars()
                                .map(|c| {
                                    measure_glyph_advance_for_category_px(
                                        c,
                                        category,
                                        fs * 0.85,
                                        bold,
                                    )
                                })
                                .sum::<f64>()
                                .min(fs);
                            cur_items.push(VerticalPositionedItem {
                                text: tcy.clone(),
                                original_text: tcy,
                                col_index: col_idx,
                                x: cx - run_w * 0.5,
                                y: cur_y + fs * 0.85,
                                width_px: run_w,
                                vertical_advance_px: v_adv,
                                orientation: VerticalGlyphOrientation::TateChuYoko,
                                angle_deg: 0.0,
                                right_flank_x: cx + fs * 0.55,
                            });
                            cur_y += v_adv;
                            continue;
                        }
                        // Otherwise fall back to processing from `start`
                        i = start;
                    }

                    // Contiguous Latin / numeric run in `VerticalRotateLatin` mode -> rotate 90° CW
                    if config.mode == VerticalTextMode::VerticalRotateLatin
                        && is_vertical_rotatable_latin(ch)
                    {
                        let start = i;
                        while i < chars.len()
                            && (is_vertical_rotatable_latin(chars[i])
                                || (chars[i] == ' '
                                    && i + 1 < chars.len()
                                    && is_vertical_rotatable_latin(chars[i + 1])))
                        {
                            i += 1;
                        }
                        let run_str: String = chars[start..i].iter().collect();
                        let run_w: f64 = run_str
                            .chars()
                            .map(|c| measure_glyph_advance_for_category_px(c, category, fs, bold))
                            .sum();
                        if cur_y - config.box_top_y + run_w > max_h + 1e-6 && !cur_items.is_empty()
                        {
                            flush_column(&mut columns, &mut col_idx, &mut cur_y, &mut cur_items);
                        }
                        let cx = col_center_x(col_idx);
                        cur_items.push(VerticalPositionedItem {
                            text: run_str.clone(),
                            original_text: run_str,
                            col_index: col_idx,
                            x: cx,
                            y: cur_y,
                            width_px: run_w,
                            vertical_advance_px: run_w,
                            orientation: VerticalGlyphOrientation::Rotated90Cw,
                            angle_deg: 90.0,
                            right_flank_x: cx + fs * 0.55,
                        });
                        cur_y += run_w;
                        continue;
                    }

                    // Single upright character (with vertical punctuation substitution)
                    let (sub_ch, rotate_fallback) = vertical_punctuation_substitute(ch);
                    let glyph_w = measure_glyph_advance_for_category_px(sub_ch, category, fs, bold);
                    let v_adv = if ch == ' ' { fs * 0.5 } else { fs };
                    if cur_y - config.box_top_y + v_adv > max_h + 1e-6 && !cur_items.is_empty() {
                        flush_column(&mut columns, &mut col_idx, &mut cur_y, &mut cur_items);
                    }
                    let cx = col_center_x(col_idx);
                    let (orientation, angle_deg, draw_x, draw_y) = if rotate_fallback {
                        (VerticalGlyphOrientation::Rotated90Cw, 90.0, cx, cur_y)
                    } else {
                        (
                            VerticalGlyphOrientation::Upright,
                            0.0,
                            cx - glyph_w * 0.5,
                            cur_y + fs * 0.85,
                        )
                    };
                    cur_items.push(VerticalPositionedItem {
                        text: sub_ch.to_string(),
                        original_text: ch.to_string(),
                        col_index: col_idx,
                        x: draw_x,
                        y: draw_y,
                        width_px: glyph_w,
                        vertical_advance_px: v_adv,
                        orientation,
                        angle_deg,
                        right_flank_x: cx + fs * 0.55,
                    });
                    cur_y += v_adv;
                    i += 1;
                }
            }
        }
    }

    if !cur_items.is_empty() || columns.is_empty() {
        flush_column(&mut columns, &mut col_idx, &mut cur_y, &mut cur_items);
    }

    columns
}

/// Emit `PaintCommand::DrawText` commands for all columns produced by `layout_vertical_text`.
pub fn emit_vertical_paint_commands(
    columns: &[VerticalColumn],
    font_family: &str,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    color: PaintColor,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::new();
    for col in columns {
        for item in &col.items {
            let mut dec = TextDecorations::default();
            if item.angle_deg.abs() > 1e-6 {
                dec.rotated = Some(RotatedText {
                    angle_deg: item.angle_deg,
                    pivot_x: item.x,
                    pivot_y: item.y,
                });
            }
            let eff_fs = if item.orientation == VerticalGlyphOrientation::TateChuYoko {
                font_size_px * 0.85
            } else {
                font_size_px
            };
            cmds.push(PaintCommand::DrawText {
                x: item.x,
                y: item.y,
                text: item.text.clone(),
                font_family: font_family.to_string(),
                font_resource_id: None,
                font_size_px: eff_fs,
                bold,
                italic,
                color,
                width_px: item.width_px,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(dec),
                source_id: None,
                editor_only: false,
            });
        }
    }
    cmds
}
