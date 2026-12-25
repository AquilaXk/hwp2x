//! 90° / 270° / Vertical-Text & Skewed Table Cell Layout Engine.
//!
//! Provides:
//! - Complete writing-mode axis transposition for `HorizontalLrTb`, `Rotate90Cw`, `Rotate270Cw`,
//!   `VerticalRlTb` (traditional East Asian vertical writing with upright Hangul/CJK, Tate-Chu-Yoko
//!   short numbers, and sideways/upright Latin), and `Skewed { angle_deg, shear_x_deg }` oblique
//!   table header cells.
//! - Unicode-aware Hangul/CJK/Latin/numeric token width estimation and line wrapping (respecting
//!   explicit line breaks, word boundaries, CJK break opportunities, and Korean/CJK kinsoku
//!   line-start prohibition punctuation).
//! - Exact binary-search minimum intrinsic height solver for rotated cells given an assigned
//!   physical column width.
//! - Full 3×3 alignment matrix (`Top`/`Middle`/`Bottom` × `Left`/`Center`/`Right`) in transposed
//!   logical coordinates mapped through exact 2D affine [`Transform2D`] matrices.
//! - Balanced Paint IR v2 [`PaintCommand`] emission (`Save` / `PushClip` / `ConcatTransform` /
//!   `DrawText` / `PopClip` / `Restore`).

use crate::model::section::VerticalTextMode;
use crate::model::table::{CellRotation, VerticalAlign};
use crate::paint::commands::{PaintColor, PaintCommand, RotatedText, TextDecorations};
use crate::paint::tree::{ClipShape, Transform2D};
use crate::renderer::table_layout::grid::CellPadding;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

const ROT_EPS: f64 = 1e-6;
const DEFAULT_LINE_HEIGHT_RATIO: f64 = 1.3;
const DEFAULT_FONT_SIZE_PX: f64 = 12.0;

/// Writing mode and rotation orientation of a table cell.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum CellWritingMode {
    /// Standard horizontal left-to-right, top-to-bottom (`0°`).
    #[default]
    HorizontalLrTb,
    /// Rotated 90° clockwise: inline runs top-to-bottom (`+Y`), lines stack right-to-left (`-X`).
    Rotate90Cw,
    /// Rotated 270° clockwise (`-90°`): inline runs bottom-to-top (`-Y`), lines stack left-to-right (`+X`).
    Rotate270Cw,
    /// Traditional East Asian vertical writing (`세로쓰기`): upright CJK/Hangul glyphs stack
    /// top-to-bottom (`+Y`), columns progress right-to-left (`-X`).
    VerticalRlTb,
    /// Oblique / slanted header cell rotated by `angle_deg` and optionally sheared horizontally
    /// by `shear_x_deg` (e.g., 45° slanted column header).
    Skewed { angle_deg: f64, shear_x_deg: f64 },
}

impl CellWritingMode {
    /// Derive [`CellWritingMode`] from model [`CellRotation`] and [`VerticalTextMode`].
    pub fn from_model(rotation: CellRotation, text_dir: VerticalTextMode) -> Self {
        match text_dir {
            VerticalTextMode::VerticalRotateLatin | VerticalTextMode::VerticalUprightLatin => {
                Self::VerticalRlTb
            }
            VerticalTextMode::Horizontal => match rotation {
                CellRotation::Deg0 => Self::HorizontalLrTb,
                CellRotation::Deg90 => Self::Rotate90Cw,
                CellRotation::Deg270 => Self::Rotate270Cw,
                CellRotation::Custom(deg) => {
                    let norm = deg.rem_euclid(360);
                    match norm {
                        0 => Self::HorizontalLrTb,
                        90 => Self::Rotate90Cw,
                        270 => Self::Rotate270Cw,
                        other => Self::Skewed {
                            angle_deg: f64::from(other),
                            shear_x_deg: 0.0,
                        },
                    }
                }
            },
        }
    }

    /// True if inline and block axes are swapped relative to physical `(width, height)`.
    #[inline]
    pub const fn is_transposed_axes(self) -> bool {
        matches!(
            self,
            Self::Rotate90Cw | Self::Rotate270Cw | Self::VerticalRlTb
        )
    }

    /// Nominal rotation angle in degrees (`0.0`, `90.0`, `270.0`, or skewed angle).
    #[inline]
    pub const fn nominal_angle_deg(self) -> f64 {
        match self {
            Self::HorizontalLrTb | Self::VerticalRlTb => 0.0,
            Self::Rotate90Cw => 90.0,
            Self::Rotate270Cw => 270.0,
            Self::Skewed { angle_deg, .. } => angle_deg,
        }
    }
}

/// Logical inline alignment inside a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HorzAlign {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

/// Logical block alignment inside a cell (`Top` / `Middle` / `Bottom`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VertAlign {
    Top,
    #[default]
    Middle,
    Bottom,
}

impl From<VerticalAlign> for VertAlign {
    fn from(v: VerticalAlign) -> Self {
        match v {
            VerticalAlign::Top => Self::Top,
            VerticalAlign::Center => Self::Middle,
            VerticalAlign::Bottom => Self::Bottom,
        }
    }
}

/// Handling of Latin / ASCII / numeric runs inside [`CellWritingMode::VerticalRlTb`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VerticalLatinMode {
    /// Rotate Latin & digits 90° clockwise (Hancom `영문 눕힘`).
    Rotate90Cw,
    /// Stack Latin glyphs upright one per em-square (Hancom `영문 세움`).
    Upright,
    /// Render short digit/ASCII clusters of length `<= max_digits` upright side-by-side
    /// (`Tate-Chu-Yoko` / `세로중가로`), rotating longer Latin runs 90° clockwise.
    TateChuYoko { max_digits: usize },
}

impl Default for VerticalLatinMode {
    fn default() -> Self {
        Self::TateChuYoko { max_digits: 2 }
    }
}

/// Complete typographic and alignment style for a rotated/vertical/skewed table cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotatedCellStyle {
    pub writing_mode: CellWritingMode,
    pub horz_align: HorzAlign,
    pub vert_align: VertAlign,
    pub font_family: String,
    pub font_size_px: f64,
    pub line_height_ratio: f64,
    pub bold: bool,
    pub italic: bool,
    pub color: PaintColor,
    pub padding: CellPadding,
    pub vertical_latin_mode: VerticalLatinMode,
    pub clip_overflow: bool,
    pub letter_spacing_px: f64,
}

impl Default for RotatedCellStyle {
    fn default() -> Self {
        Self {
            writing_mode: CellWritingMode::HorizontalLrTb,
            horz_align: HorzAlign::Left,
            vert_align: VertAlign::Middle,
            font_family: "Malgun Gothic".to_string(),
            font_size_px: DEFAULT_FONT_SIZE_PX,
            line_height_ratio: DEFAULT_LINE_HEIGHT_RATIO,
            bold: false,
            italic: false,
            color: PaintColor::BLACK,
            padding: CellPadding::new(4.0, 4.0, 2.0, 2.0),
            vertical_latin_mode: VerticalLatinMode::default(),
            clip_overflow: true,
            letter_spacing_px: 0.0,
        }
    }
}

impl RotatedCellStyle {
    /// Effective line/column step height in pixels.
    #[inline]
    pub fn line_height_px(&self) -> f64 {
        let fs = if self.font_size_px.is_finite() && self.font_size_px > 0.5 {
            self.font_size_px
        } else {
            DEFAULT_FONT_SIZE_PX
        };
        let ratio = if self.line_height_ratio.is_finite() && self.line_height_ratio >= 1.0 {
            self.line_height_ratio
        } else {
            DEFAULT_LINE_HEIGHT_RATIO
        };
        fs * ratio
    }

    /// Effective sanitized font size in pixels.
    #[inline]
    pub fn sanitized_font_size(&self) -> f64 {
        if self.font_size_px.is_finite() && self.font_size_px > 0.5 {
            self.font_size_px
        } else {
            DEFAULT_FONT_SIZE_PX
        }
    }
}

/// Cell input passed to the rotated cell layout and intrinsic height solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotatedCellInput {
    pub cell_index: usize,
    pub text: String,
    pub style: RotatedCellStyle,
}

impl RotatedCellInput {
    pub fn new(cell_index: usize, text: impl Into<String>, style: RotatedCellStyle) -> Self {
        Self {
            cell_index,
            text: text.into(),
            style,
        }
    }
}

/// Physical padding mapped onto logical `(inline_start, inline_end, block_start, block_end)`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogicalPadding {
    pub inline_start: f64,
    pub inline_end: f64,
    pub block_start: f64,
    pub block_end: f64,
}

impl LogicalPadding {
    #[inline]
    pub fn inline_total(self) -> f64 {
        self.inline_start + self.inline_end
    }

    #[inline]
    pub fn block_total(self) -> f64 {
        self.block_start + self.block_end
    }
}

/// Transposed local-to-physical coordinate system for a cell.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransposedAxes {
    /// Available logical inline wrap measure (`u` axis extent) in `px`.
    pub inline_extent: f64,
    /// Available logical block stacking extent (`v` axis extent) in `px`.
    pub block_extent: f64,
    /// Logical padding mapped from physical cell padding.
    pub logical_padding: LogicalPadding,
    /// Physical inner content box after subtracting cell padding.
    pub physical_content_rect: RectPx,
    /// Exact 2D affine matrix mapping local `(u, v)` text coordinates to physical `(x, y)` coordinates.
    pub transform_to_physical: Transform2D,
    /// Analytical inverse mapping physical `(x, y)` back to local `(u, v)` coordinates.
    pub inverse_transform: Option<Transform2D>,
    /// Effective rotation angle in degrees.
    pub angle_deg: f64,
}

/// Orientation of an individual micro-segment inside a vertical-writing column (`VerticalRlTb`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VerticalSegmentKind {
    /// Single upright CJK/Hangul/fullwidth glyph or upright Latin character.
    UprightGlyph,
    /// Short upright horizontal micro-cluster (`Tate-Chu-Yoko` / `세로중가로`, e.g., `"26"`).
    TateChuYoko,
    /// Sideways 90°-clockwise Latin/ASCII run.
    SidewaysLatin,
}

/// Individual positioned text segment inside a `VerticalRlTb` column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerticalRunSegment {
    pub text: String,
    pub kind: VerticalSegmentKind,
    /// Offset along the vertical inline axis (`+Y` from top of content rect).
    pub inline_pos_px: f64,
    /// Advance consumed along the vertical inline axis (`+Y`).
    pub inline_advance_px: f64,
    /// Horizontal width of this segment in `px` (used to center inside the vertical column).
    pub glyph_width_px: f64,
}

/// One wrapped logical line (or vertical column in `VerticalRlTb`) positioned in local `(u, v)` space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WrappedRotatedLine {
    pub line_index: usize,
    pub text: String,
    /// Measured logical inline width of this line in `px`.
    pub inline_width_px: f64,
    /// Logical block height (line step) in `px`.
    pub block_height_px: f64,
    /// Aligned inline start offset (`u`) in logical coordinates (`0..inline_extent`).
    pub inline_offset_px: f64,
    /// Aligned block start offset (`v`) in logical coordinates (`0..block_extent`).
    pub block_offset_px: f64,
    /// Baseline offset from `block_offset_px` (`~0.82 * font_size_px`).
    pub baseline_offset_px: f64,
    /// Physical transformed anchor point `(x, y)` of this line's baseline origin.
    pub physical_baseline_origin: (f64, f64),
    /// Per-segment breakdown populated for [`CellWritingMode::VerticalRlTb`].
    pub vertical_segments: Vec<VerticalRunSegment>,
}

/// Intrinsic size measurements and overflow diagnostics for a rotated cell.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotatedCellMetrics {
    /// Minimum physical cell height required so text wraps cleanly within assigned physical width.
    pub min_intrinsic_height_px: f64,
    /// Minimum physical cell width required (at least one line/column + horizontal padding).
    pub min_intrinsic_width_px: f64,
    /// Unwrapped single-line inline advance of the longest explicit paragraph in `px`.
    pub preferred_single_line_inline_px: f64,
    /// Total logical block extent required by the wrapped lines (`wrapped_line_count * line_height`).
    pub required_block_px: f64,
    /// Number of wrapped logical lines (or vertical columns in `VerticalRlTb`).
    pub wrapped_line_count: usize,
    /// True if all wrapped lines fit cleanly within both inline and block extents.
    pub fits_without_overflow: bool,
    /// Inline overflow past `inline_extent` (`0.0` if fitting).
    pub overflow_inline_px: f64,
    /// Block overflow past `block_extent` (`0.0` if fitting).
    pub overflow_block_px: f64,
}

/// Complete laid-out geometry for a single rotated/vertical/skewed table cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotatedCellLayout {
    pub cell_index: usize,
    pub writing_mode: CellWritingMode,
    pub outer_rect: RectPx,
    pub content_rect: RectPx,
    pub axes: TransposedAxes,
    pub lines: Vec<WrappedRotatedLine>,
    pub metrics: RotatedCellMetrics,
    /// Physical coordinates of the aligned text block's `(inline_anchor, block_anchor)` origin.
    pub anchor_origin_physical: (f64, f64),
    /// Optional 4-corner parallelogram vertices for [`CellWritingMode::Skewed`] headers.
    pub skewed_quad: Option<[(f64, f64); 4]>,
    /// True if `clip_overflow` is active and text overflowed the inner content box.
    pub clipped: bool,
}

// ─────────────────────────────────────────────────────────────────────────────
// Character Classification & Unicode Width Estimation
// ─────────────────────────────────────────────────────────────────────────────

/// Classify whether `ch` is a wide CJK / Hangul / fullwidth character (~1.0 em).
#[inline]
pub fn is_cjk_or_hangul(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1100..=0x11FF   // Hangul Jamo
        | 0x2E80..=0x2EFF // CJK Radicals
        | 0x3000..=0x303F // CJK Symbols & Punctuation
        | 0x3040..=0x30FF // Hiragana & Katakana
        | 0x3130..=0x318F // Hangul Compatibility Jamo
        | 0x3400..=0x4DBF // CJK Ext A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xAC00..=0xD7A3 // Hangul Syllables
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0xFF01..=0xFF60 // Fullwidth ASCII variants
        | 0xFFE0..=0xFFE6
    )
}

/// Line-start prohibition punctuation (kinsoku / 행두 금칙 문자) that should stay attached
/// to the preceding character when wrapping Korean/CJK text.
#[inline]
fn is_line_start_prohibited(ch: char) -> bool {
    matches!(
        ch,
        ',' | '.'
            | '!'
            | '?'
            | ':'
            | ';'
            | ')'
            | ']'
            | '}'
            | '%'
            | '。'
            | '、'
            | '，'
            | '．'
            | '！'
            | '？'
            | '）'
            | '】'
            | '』'
            | '」'
            | '〉'
            | '》'
    )
}

/// Estimate horizontal glyph advance of a single character in pixels.
pub fn estimate_char_advance_px(
    ch: char,
    font_size_px: f64,
    bold: bool,
    letter_spacing_px: f64,
) -> f64 {
    if ch == '\n' || ch == '\r' {
        return 0.0;
    }
    let bold_scale = if bold { 1.05 } else { 1.0 };
    let base = if ch.is_whitespace() {
        font_size_px * 0.30
    } else if is_cjk_or_hangul(ch) {
        font_size_px * 1.00
    } else if matches!(
        ch,
        'i' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\''
    ) {
        font_size_px * 0.32
    } else if matches!(ch, 'm' | 'M' | 'w' | 'W' | '@' | '%') {
        font_size_px * 0.78
    } else if ch.is_ascii_uppercase() {
        font_size_px * 0.64
    } else if ch.is_ascii_digit() {
        font_size_px * 0.56
    } else {
        font_size_px * 0.54
    };
    (base * bold_scale + letter_spacing_px).max(0.0)
}

/// Measure single-line horizontal advance of `text` in pixels.
pub fn measure_text_inline_px(text: &str, style: &RotatedCellStyle) -> f64 {
    let fs = style.sanitized_font_size();
    let ls = if style.letter_spacing_px.is_finite() {
        style.letter_spacing_px
    } else {
        0.0
    };
    let mut width = 0.0;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let adv = estimate_char_advance_px(ch, fs, style.bold, 0.0);
        width += adv;
        if chars.peek().is_some() {
            width += ls;
        }
    }
    width.max(0.0)
}

/// Tokenize a single paragraph (no `\n`) into breakable inline atoms preserving kinsoku attachment.
#[derive(Debug, Clone)]
struct InlineAtom {
    text: String,
    width_px: f64,
    is_space: bool,
}

fn tokenize_horizontal_atoms(paragraph: &str, style: &RotatedCellStyle) -> Vec<InlineAtom> {
    let fs = style.sanitized_font_size();
    let ls = if style.letter_spacing_px.is_finite() {
        style.letter_spacing_px
    } else {
        0.0
    };
    let mut atoms: Vec<InlineAtom> = Vec::new();
    let chars: Vec<char> = paragraph.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            let start = i;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            let w = measure_text_inline_px(&s, style);
            atoms.push(InlineAtom {
                text: s,
                width_px: w,
                is_space: true,
            });
        } else if is_cjk_or_hangul(ch) {
            let mut s = String::new();
            s.push(ch);
            i += 1;
            // Attach trailing kinsoku punctuation to the preceding CJK/Hangul glyph.
            while i < chars.len() && is_line_start_prohibited(chars[i]) {
                s.push(chars[i]);
                i += 1;
            }
            let w = measure_text_inline_px(&s, style);
            atoms.push(InlineAtom {
                text: s,
                width_px: w,
                is_space: false,
            });
        } else {
            // Contiguous Latin / numeric / symbol run up to whitespace or CJK.
            let start = i;
            i += 1;
            while i < chars.len() && !chars[i].is_whitespace() && !is_cjk_or_hangul(chars[i]) {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            let mut w = 0.0;
            for (k, c) in s.chars().enumerate() {
                w += estimate_char_advance_px(c, fs, style.bold, 0.0);
                if k + 1 < s.chars().count() {
                    w += ls;
                }
            }
            atoms.push(InlineAtom {
                text: s,
                width_px: w.max(0.0),
                is_space: false,
            });
        }
    }

    atoms
}

/// Wrap text into horizontal logical lines constrained to `max_inline_px`.
fn wrap_horizontal_lines(
    text: &str,
    max_inline_px: f64,
    style: &RotatedCellStyle,
) -> Vec<(String, f64)> {
    let limit = max_inline_px.max(1.0);
    let mut out = Vec::new();
    let paragraphs: Vec<&str> = if text.is_empty() {
        vec![""]
    } else {
        text.split('\n').collect()
    };

    for para in paragraphs {
        if para.is_empty() {
            out.push((String::new(), 0.0));
            continue;
        }
        let atoms = tokenize_horizontal_atoms(para, style);
        let mut cur_text = String::new();
        let mut cur_width = 0.0_f64;

        for atom in atoms {
            if cur_text.is_empty() {
                if atom.is_space {
                    continue;
                }
                if atom.width_px <= limit + ROT_EPS {
                    cur_text.push_str(&atom.text);
                    cur_width = atom.width_px;
                } else {
                    // Emergency mid-word split when a single Latin word exceeds `limit`.
                    let mut chunk = String::new();
                    let mut chunk_w = 0.0;
                    for ch in atom.text.chars() {
                        let cw = estimate_char_advance_px(
                            ch,
                            style.sanitized_font_size(),
                            style.bold,
                            style.letter_spacing_px.max(0.0),
                        );
                        if !chunk.is_empty() && chunk_w + cw > limit + ROT_EPS {
                            out.push((std::mem::take(&mut chunk), chunk_w));
                            chunk_w = 0.0;
                        }
                        chunk.push(ch);
                        chunk_w += cw;
                    }
                    cur_text = chunk;
                    cur_width = chunk_w;
                }
            } else if cur_width + atom.width_px <= limit + ROT_EPS {
                cur_text.push_str(&atom.text);
                cur_width += atom.width_px;
            } else {
                // Flush current line (trim trailing whitespace).
                let trimmed = cur_text.trim_end().to_string();
                let tw = if trimmed.len() == cur_text.len() {
                    cur_width
                } else {
                    measure_text_inline_px(&trimmed, style)
                };
                out.push((trimmed, tw));
                cur_text.clear();
                cur_width = 0.0;

                if !atom.is_space {
                    if atom.width_px <= limit + ROT_EPS {
                        cur_text.push_str(&atom.text);
                        cur_width = atom.width_px;
                    } else {
                        let mut chunk = String::new();
                        let mut chunk_w = 0.0;
                        for ch in atom.text.chars() {
                            let cw = estimate_char_advance_px(
                                ch,
                                style.sanitized_font_size(),
                                style.bold,
                                style.letter_spacing_px.max(0.0),
                            );
                            if !chunk.is_empty() && chunk_w + cw > limit + ROT_EPS {
                                out.push((std::mem::take(&mut chunk), chunk_w));
                                chunk_w = 0.0;
                            }
                            chunk.push(ch);
                            chunk_w += cw;
                        }
                        cur_text = chunk;
                        cur_width = chunk_w;
                    }
                }
            }
        }

        if !cur_text.is_empty() {
            let trimmed = cur_text.trim_end().to_string();
            let tw = if trimmed.len() == cur_text.len() {
                cur_width
            } else {
                measure_text_inline_px(&trimmed, style)
            };
            out.push((trimmed, tw));
        }
    }

    if out.is_empty() {
        out.push((String::new(), 0.0));
    }
    out
}

/// Tokenize a single paragraph for [`CellWritingMode::VerticalRlTb`] (East Asian vertical text),
/// producing upright CJK/Hangul glyphs, `Tate-Chu-Yoko` short digit clusters, and sideways or
/// upright Latin runs.
fn tokenize_vertical_segments(
    paragraph: &str,
    style: &RotatedCellStyle,
) -> Vec<VerticalRunSegment> {
    let fs = style.sanitized_font_size();
    let ls = if style.letter_spacing_px.is_finite() {
        style.letter_spacing_px
    } else {
        0.0
    };
    let chars: Vec<char> = paragraph.chars().collect();
    let mut segs = Vec::new();
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        if is_cjk_or_hangul(ch) {
            segs.push(VerticalRunSegment {
                text: ch.to_string(),
                kind: VerticalSegmentKind::UprightGlyph,
                inline_pos_px: 0.0,
                inline_advance_px: fs + ls,
                glyph_width_px: fs,
            });
            i += 1;
        } else if ch.is_whitespace() {
            segs.push(VerticalRunSegment {
                text: ch.to_string(),
                kind: VerticalSegmentKind::UprightGlyph,
                inline_pos_px: 0.0,
                inline_advance_px: fs * 0.45,
                glyph_width_px: fs * 0.45,
            });
            i += 1;
        } else {
            // Contiguous non-CJK run (ASCII / Latin / digits / punctuation).
            let start = i;
            let all_digits_start = ch.is_ascii_digit();
            i += 1;
            while i < chars.len() && !is_cjk_or_hangul(chars[i]) && !chars[i].is_whitespace() {
                if all_digits_start && !chars[i].is_ascii_digit() {
                    break;
                }
                if !all_digits_start && chars[i].is_ascii_digit() {
                    break;
                }
                i += 1;
            }
            let run: String = chars[start..i].iter().collect();
            let run_chars = i - start;

            match style.vertical_latin_mode {
                VerticalLatinMode::Upright => {
                    for c in run.chars() {
                        let gw = estimate_char_advance_px(c, fs, style.bold, 0.0);
                        segs.push(VerticalRunSegment {
                            text: c.to_string(),
                            kind: VerticalSegmentKind::UprightGlyph,
                            inline_pos_px: 0.0,
                            inline_advance_px: fs * 0.92 + ls,
                            glyph_width_px: gw,
                        });
                    }
                }
                VerticalLatinMode::Rotate90Cw => {
                    let adv = measure_text_inline_px(&run, style);
                    segs.push(VerticalRunSegment {
                        text: run,
                        kind: VerticalSegmentKind::SidewaysLatin,
                        inline_pos_px: 0.0,
                        inline_advance_px: adv,
                        glyph_width_px: fs,
                    });
                }
                VerticalLatinMode::TateChuYoko { max_digits } => {
                    let is_short_tcy =
                        run_chars <= max_digits.max(1) && run.chars().all(|c| c.is_ascii_digit());
                    if is_short_tcy {
                        // Tate-Chu-Yoko sits upright in a single vertical em-square!
                        let w = measure_text_inline_px(&run, style).min(fs * 1.05);
                        segs.push(VerticalRunSegment {
                            text: run,
                            kind: VerticalSegmentKind::TateChuYoko,
                            inline_pos_px: 0.0,
                            inline_advance_px: fs + ls,
                            glyph_width_px: w,
                        });
                    } else {
                        let adv = measure_text_inline_px(&run, style);
                        segs.push(VerticalRunSegment {
                            text: run,
                            kind: VerticalSegmentKind::SidewaysLatin,
                            inline_pos_px: 0.0,
                            inline_advance_px: adv,
                            glyph_width_px: fs,
                        });
                    }
                }
            }
        }
    }

    segs
}

/// Wrap text into vertical columns for [`CellWritingMode::VerticalRlTb`] constrained to `max_inline_px`.
fn wrap_vertical_columns(
    text: &str,
    max_inline_px: f64,
    style: &RotatedCellStyle,
) -> Vec<(String, f64, Vec<VerticalRunSegment>)> {
    let limit = max_inline_px.max(1.0);
    let mut cols = Vec::new();
    let paragraphs: Vec<&str> = if text.is_empty() {
        vec![""]
    } else {
        text.split('\n').collect()
    };

    for para in paragraphs {
        if para.is_empty() {
            cols.push((String::new(), 0.0, Vec::new()));
            continue;
        }
        let segs = tokenize_vertical_segments(para, style);
        let mut cur_segs: Vec<VerticalRunSegment> = Vec::new();
        let mut cur_text = String::new();
        let mut cur_adv = 0.0_f64;

        for mut seg in segs {
            if !cur_segs.is_empty() && cur_adv + seg.inline_advance_px > limit + ROT_EPS {
                cols.push((
                    std::mem::take(&mut cur_text),
                    cur_adv,
                    std::mem::take(&mut cur_segs),
                ));
                cur_adv = 0.0;
            }
            seg.inline_pos_px = cur_adv;
            cur_adv += seg.inline_advance_px;
            cur_text.push_str(&seg.text);
            cur_segs.push(seg);
        }

        if !cur_segs.is_empty() || cols.is_empty() {
            cols.push((cur_text, cur_adv, cur_segs));
        }
    }

    if cols.is_empty() {
        cols.push((String::new(), 0.0, Vec::new()));
    }
    cols
}

// ─────────────────────────────────────────────────────────────────────────────
// Axis Transposition & Affine Transform Construction
// ─────────────────────────────────────────────────────────────────────────────

/// Map physical cell padding `(left, right, top, bottom)` to logical `(inline_start, inline_end,
/// block_start, block_end)` for `mode`.
pub const fn transpose_padding(padding: CellPadding, mode: CellWritingMode) -> LogicalPadding {
    match mode {
        CellWritingMode::HorizontalLrTb | CellWritingMode::Skewed { .. } => LogicalPadding {
            inline_start: padding.left,
            inline_end: padding.right,
            block_start: padding.top,
            block_end: padding.bottom,
        },
        // 90° CW & VerticalRlTb: inline = top->bottom (+Y), block = right->left (-X).
        CellWritingMode::Rotate90Cw | CellWritingMode::VerticalRlTb => LogicalPadding {
            inline_start: padding.top,
            inline_end: padding.bottom,
            block_start: padding.right,
            block_end: padding.left,
        },
        // 270° CW: inline = bottom->top (-Y), block = left->right (+X).
        CellWritingMode::Rotate270Cw => LogicalPadding {
            inline_start: padding.bottom,
            inline_end: padding.top,
            block_start: padding.left,
            block_end: padding.right,
        },
    }
}

/// Compute exact transposed coordinate axes and local-to-physical affine [`Transform2D`]
/// for a cell with `outer_rect`, `padding`, and `mode`.
pub fn compute_transposed_axes(
    outer_rect: RectPx,
    padding: CellPadding,
    mode: CellWritingMode,
) -> TransposedAxes {
    let pad_l = padding.left.max(0.0);
    let pad_r = padding.right.max(0.0);
    let pad_t = padding.top.max(0.0);
    let pad_b = padding.bottom.max(0.0);

    let inner_w = (outer_rect.width - pad_l - pad_r).max(0.0);
    let inner_h = (outer_rect.height - pad_t - pad_b).max(0.0);
    let content_rect = RectPx {
        x: outer_rect.x + pad_l,
        y: outer_rect.y + pad_t,
        width: inner_w,
        height: inner_h,
    };
    let logical_padding = transpose_padding(padding, mode);

    let (inline_extent, block_extent, transform, angle_deg) = match mode {
        CellWritingMode::HorizontalLrTb => {
            let tf = Transform2D::translate(content_rect.x, content_rect.y);
            (inner_w, inner_h, tf, 0.0)
        }
        CellWritingMode::Rotate90Cw | CellWritingMode::VerticalRlTb => {
            // u in [0, inner_h] maps along +Y; v in [0, inner_w] maps along -X from right edge.
            // x' = (content_rect.x + inner_w) - v,  y' = content_rect.y + u
            let tf = Transform2D {
                a: 0.0,
                b: 1.0,
                c: -1.0,
                d: 0.0,
                e: content_rect.x + inner_w,
                f: content_rect.y,
            };
            let ang = match mode {
                CellWritingMode::Rotate90Cw => 90.0,
                _ => 0.0,
            };
            (inner_h, inner_w, tf, ang)
        }
        CellWritingMode::Rotate270Cw => {
            // u in [0, inner_h] maps along -Y from bottom edge; v in [0, inner_w] maps along +X.
            // x' = content_rect.x + v,  y' = (content_rect.y + inner_h) - u
            let tf = Transform2D {
                a: 0.0,
                b: -1.0,
                c: 1.0,
                d: 0.0,
                e: content_rect.x,
                f: content_rect.y + inner_h,
            };
            (inner_h, inner_w, tf, 270.0)
        }
        CellWritingMode::Skewed {
            angle_deg,
            shear_x_deg,
        } => {
            let safe_ang = if angle_deg.is_finite() {
                angle_deg.rem_euclid(360.0)
            } else {
                0.0
            };
            let safe_shear = if shear_x_deg.is_finite() {
                shear_x_deg.clamp(-75.0, 75.0)
            } else {
                0.0
            };
            let rad = safe_ang * (PI / 180.0);
            let (sin_a, cos_a) = rad.sin_cos();
            let abs_s = sin_a.abs();
            let abs_c = cos_a.abs();

            // Effective usable inline run length & perpendicular block thickness inside content_rect:
            let inline_len = if abs_s <= 1e-4 {
                inner_w
            } else if abs_c <= 1e-4 {
                inner_h
            } else {
                (inner_h / abs_s).min(inner_w / abs_c)
            };
            let block_len = (inner_w * abs_s + inner_h * abs_c).min(inner_w.max(inner_h));

            // Center-anchored rotation + horizontal shear transform so rotated text sits inside the box.
            let cx = content_rect.x + inner_w * 0.5;
            let cy = content_rect.y + inner_h * 0.5;
            let rot = Transform2D::rotate(rad);
            let shear = Transform2D::skew(safe_shear * (PI / 180.0), 0.0);
            let tf = Transform2D::translate(cx, cy)
                .compose(&rot)
                .compose(&shear)
                .compose(&Transform2D::translate(-inline_len * 0.5, -block_len * 0.5));
            (inline_len.max(0.0), block_len.max(0.0), tf, safe_ang)
        }
    };

    TransposedAxes {
        inline_extent,
        block_extent,
        logical_padding,
        physical_content_rect: content_rect,
        transform_to_physical: transform,
        inverse_transform: transform.invert(),
        angle_deg,
    }
}

/// Compute the 4-corner parallelogram vertices for a [`CellWritingMode::Skewed`] cell border/backdrop.
pub fn compute_skewed_cell_quad(
    outer_rect: RectPx,
    angle_deg: f64,
    shear_x_deg: f64,
) -> [(f64, f64); 4] {
    let eff_shear = if shear_x_deg.is_finite() && shear_x_deg.abs() > ROT_EPS {
        shear_x_deg.clamp(-75.0, 75.0)
    } else if angle_deg.is_finite() {
        (90.0 - angle_deg.abs().clamp(15.0, 90.0)).clamp(-60.0, 60.0)
    } else {
        0.0
    };
    let dx = outer_rect.height * (eff_shear * (PI / 180.0)).tan();
    let x0 = outer_rect.x;
    let y0 = outer_rect.y;
    let x1 = outer_rect.x + outer_rect.width;
    let y1 = outer_rect.y + outer_rect.height;
    [
        (x0 + dx, y0), // top-left (shifted by slant)
        (x1 + dx, y0), // top-right
        (x1, y1),      // bottom-right
        (x0, y1),      // bottom-left
    ]
}

// ─────────────────────────────────────────────────────────────────────────────
// Minimum Intrinsic Height Solver for Rotated / Vertical / Skewed Cells
// ─────────────────────────────────────────────────────────────────────────────

/// Compute the longest unwrapped single-line inline advance and minimum unbreakable atom width.
fn measure_inline_bounds(text: &str, style: &RotatedCellStyle) -> (f64, f64) {
    let mut max_single_line = 0.0_f64;
    let mut min_atom = 0.0_f64;

    match style.writing_mode {
        CellWritingMode::VerticalRlTb => {
            for para in text.split('\n') {
                let segs = tokenize_vertical_segments(para, style);
                let mut para_adv = 0.0;
                for seg in segs {
                    min_atom = min_atom.max(seg.inline_advance_px);
                    para_adv += seg.inline_advance_px;
                }
                max_single_line = max_single_line.max(para_adv);
            }
        }
        _ => {
            for para in text.split('\n') {
                let atoms = tokenize_horizontal_atoms(para, style);
                let mut para_w = 0.0;
                for atom in atoms {
                    if !atom.is_space {
                        min_atom = min_atom.max(atom.width_px);
                    }
                    para_w += atom.width_px;
                }
                max_single_line = max_single_line.max(para_w);
            }
        }
    }

    (min_atom, max_single_line)
}

/// Count how many lines/columns `text` wraps into at logical measure `inline_measure_px`.
fn count_wrapped_lines(text: &str, inline_measure_px: f64, style: &RotatedCellStyle) -> usize {
    match style.writing_mode {
        CellWritingMode::VerticalRlTb => {
            wrap_vertical_columns(text, inline_measure_px, style).len()
        }
        _ => wrap_horizontal_lines(text, inline_measure_px, style).len(),
    }
}

/// Compute the minimum intrinsic physical row height required for a cell given its assigned
/// physical column width `assigned_width_px`!
///
/// - For `HorizontalLrTb`: wraps text to `assigned_width_px - pad_h`, returning
///   `lines * line_height + pad_v`.
/// - For `Rotate90Cw`, `Rotate270Cw`, `VerticalRlTb`: physical width constrains the maximum
///   number of stacked lines/columns (`max_lines = floor(inner_w / line_height).max(1)`).
///   Uses exact 32-step binary search over inline measure `L` to find the **minimum physical
///   height** `L + pad_v` such that the rotated text wraps in `<= max_lines` lines!
/// - For `Skewed { angle_deg, .. }`: projects the unwrapped text run length `L` and line block
///   thickness `H` onto the vertical axis (`L * |sin θ| + H * |cos θ| + pad_v`).
pub fn compute_min_intrinsic_height_for_width(
    input: &RotatedCellInput,
    assigned_width_px: f64,
) -> RotatedCellMetrics {
    let style = &input.style;
    let lh = style.line_height_px();
    let pad_h = style.padding.horiz();
    let pad_v = style.padding.vert();
    let inner_w = (assigned_width_px - pad_h).max(1.0);
    let (min_atom, single_line) = measure_inline_bounds(&input.text, style);
    let explicit_para_count = input.text.split('\n').count().max(1);

    match style.writing_mode {
        CellWritingMode::HorizontalLrTb => {
            let lines = wrap_horizontal_lines(&input.text, inner_w, style);
            let line_count = lines.len().max(1);
            let req_block = (line_count as f64) * lh;
            let max_line_w = lines.iter().map(|(_, w)| *w).fold(0.0_f64, f64::max);
            RotatedCellMetrics {
                min_intrinsic_height_px: req_block + pad_v,
                min_intrinsic_width_px: min_atom + pad_h,
                preferred_single_line_inline_px: single_line,
                required_block_px: req_block,
                wrapped_line_count: line_count,
                fits_without_overflow: max_line_w <= inner_w + ROT_EPS,
                overflow_inline_px: (max_line_w - inner_w).max(0.0),
                overflow_block_px: 0.0,
            }
        }
        CellWritingMode::Rotate90Cw
        | CellWritingMode::Rotate270Cw
        | CellWritingMode::VerticalRlTb => {
            let max_lines = ((inner_w / lh).floor() as usize).max(1);
            let min_req_width = (explicit_para_count as f64) * lh + pad_h;

            let min_inline = if single_line <= ROT_EPS {
                lh
            } else if max_lines <= explicit_para_count {
                // Only 1 line available per explicit paragraph -> must fit unwrapped paragraph!
                single_line
            } else {
                // Binary search for the smallest inline height L such that wrap(L).len() <= max_lines.
                let mut lo = min_atom.min(single_line).max(1.0);
                let mut hi = single_line.max(lo);
                if count_wrapped_lines(&input.text, lo, style) <= max_lines {
                    lo
                } else {
                    for _ in 0..32 {
                        let mid = 0.5 * (lo + hi);
                        if count_wrapped_lines(&input.text, mid, style) <= max_lines {
                            hi = mid;
                        } else {
                            lo = mid;
                        }
                    }
                    hi
                }
            };

            let actual_lines = count_wrapped_lines(&input.text, min_inline, style).max(1);
            let req_block = (actual_lines as f64) * lh;
            RotatedCellMetrics {
                min_intrinsic_height_px: min_inline + pad_v,
                min_intrinsic_width_px: min_req_width,
                preferred_single_line_inline_px: single_line,
                required_block_px: req_block,
                wrapped_line_count: actual_lines,
                fits_without_overflow: req_block <= inner_w + ROT_EPS,
                overflow_inline_px: 0.0,
                overflow_block_px: (req_block - inner_w).max(0.0),
            }
        }
        CellWritingMode::Skewed { angle_deg, .. } => {
            let rad = (if angle_deg.is_finite() {
                angle_deg
            } else {
                45.0
            }) * (PI / 180.0);
            let (sin_a, cos_a) = rad.sin_cos();
            let abs_s = sin_a.abs();
            let abs_c = cos_a.abs();
            let lines = wrap_horizontal_lines(&input.text, single_line.max(lh), style);
            let line_count = lines.len().max(1);
            let block_h = (line_count as f64) * lh;
            let inline_w = lines.iter().map(|(_, w)| *w).fold(0.0_f64, f64::max);

            // Vertical projection of rotated text bounding box `[inline_w x block_h]`.
            let proj_h = inline_w * abs_s + block_h * abs_c;
            let proj_w = inline_w * abs_c + block_h * abs_s;

            RotatedCellMetrics {
                min_intrinsic_height_px: proj_h.max(lh) + pad_v,
                min_intrinsic_width_px: proj_w.max(lh) + pad_h,
                preferred_single_line_inline_px: single_line,
                required_block_px: block_h,
                wrapped_line_count: line_count,
                fits_without_overflow: proj_w <= inner_w + ROT_EPS,
                overflow_inline_px: 0.0,
                overflow_block_px: (proj_w - inner_w).max(0.0),
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Full Cell Layout & Transposed 3×3 Alignment Engine
// ─────────────────────────────────────────────────────────────────────────────

/// Compute aligned logical inline offset (`u`) for a line of width `line_w` inside `inline_extent`.
#[inline]
pub fn compute_inline_align_offset(inline_extent: f64, line_w: f64, align: HorzAlign) -> f64 {
    let slack = (inline_extent - line_w).max(0.0);
    match align {
        HorzAlign::Left | HorzAlign::Justify => 0.0,
        HorzAlign::Center => slack * 0.5,
        HorzAlign::Right => slack,
    }
}

/// Compute aligned logical block offset (`v`) for a text block of extent `total_block`
/// inside `block_extent`.
#[inline]
pub fn compute_block_align_offset(block_extent: f64, total_block: f64, align: VertAlign) -> f64 {
    let slack = (block_extent - total_block).max(0.0);
    match align {
        VertAlign::Top => 0.0,
        VertAlign::Middle => slack * 0.5,
        VertAlign::Bottom => slack,
    }
}

/// Lay out a single rotated, vertical, skewed, or horizontal table cell inside `outer_rect`.
///
/// Transposes axes & padding, wraps text to `axes.inline_extent`, applies all 9 `(Top/Middle/Bottom)
/// × (Left/Center/Right)` alignments in logical coordinates, and projects every line's baseline
/// origin through `axes.transform_to_physical`.
pub fn layout_rotated_cell(input: &RotatedCellInput, outer_rect: RectPx) -> RotatedCellLayout {
    let style = &input.style;
    let axes = compute_transposed_axes(outer_rect, style.padding, style.writing_mode);
    let lh = style.line_height_px();
    let fs = style.sanitized_font_size();
    let baseline_off = fs * 0.82;

    let wrap_limit = axes.inline_extent.max(1.0);
    let mut wrapped_lines: Vec<WrappedRotatedLine> = Vec::new();
    let mut max_line_inline = 0.0_f64;

    match style.writing_mode {
        CellWritingMode::VerticalRlTb => {
            let cols = wrap_vertical_columns(&input.text, wrap_limit, style);
            let total_block = (cols.len() as f64) * lh;
            let block_origin =
                compute_block_align_offset(axes.block_extent, total_block, style.vert_align);

            for (idx, (col_text, col_adv, mut segs)) in cols.into_iter().enumerate() {
                max_line_inline = max_line_inline.max(col_adv);
                let inline_off =
                    compute_inline_align_offset(axes.inline_extent, col_adv, style.horz_align);
                let block_off = block_origin + (idx as f64) * lh;
                for seg in &mut segs {
                    seg.inline_pos_px += inline_off;
                }
                let phys_origin = axes
                    .transform_to_physical
                    .transform_point(inline_off, block_off + lh * 0.5);

                wrapped_lines.push(WrappedRotatedLine {
                    line_index: idx,
                    text: col_text,
                    inline_width_px: col_adv,
                    block_height_px: lh,
                    inline_offset_px: inline_off,
                    block_offset_px: block_off,
                    baseline_offset_px: baseline_off,
                    physical_baseline_origin: phys_origin,
                    vertical_segments: segs,
                });
            }
        }
        _ => {
            let raw_lines = wrap_horizontal_lines(&input.text, wrap_limit, style);
            let total_block = (raw_lines.len() as f64) * lh;
            let block_origin =
                compute_block_align_offset(axes.block_extent, total_block, style.vert_align);

            for (idx, (line_text, line_w)) in raw_lines.into_iter().enumerate() {
                max_line_inline = max_line_inline.max(line_w);
                let inline_off =
                    compute_inline_align_offset(axes.inline_extent, line_w, style.horz_align);
                let block_off = block_origin + (idx as f64) * lh;
                let phys_origin = axes
                    .transform_to_physical
                    .transform_point(inline_off, block_off + baseline_off);

                wrapped_lines.push(WrappedRotatedLine {
                    line_index: idx,
                    text: line_text,
                    inline_width_px: line_w,
                    block_height_px: lh,
                    inline_offset_px: inline_off,
                    block_offset_px: block_off,
                    baseline_offset_px: baseline_off,
                    physical_baseline_origin: phys_origin,
                    vertical_segments: Vec::new(),
                });
            }
        }
    }

    let req_block = (wrapped_lines.len() as f64) * lh;
    let overflow_inline = (max_line_inline - axes.inline_extent).max(0.0);
    let overflow_block = (req_block - axes.block_extent).max(0.0);
    let fits = overflow_inline <= ROT_EPS && overflow_block <= ROT_EPS;

    let intrinsic = compute_min_intrinsic_height_for_width(input, outer_rect.width);
    let metrics = RotatedCellMetrics {
        min_intrinsic_height_px: intrinsic.min_intrinsic_height_px,
        min_intrinsic_width_px: intrinsic.min_intrinsic_width_px,
        preferred_single_line_inline_px: intrinsic.preferred_single_line_inline_px,
        required_block_px: req_block,
        wrapped_line_count: wrapped_lines.len(),
        fits_without_overflow: fits,
        overflow_inline_px: overflow_inline,
        overflow_block_px: overflow_block,
    };

    let anchor_u =
        compute_inline_align_offset(axes.inline_extent, max_line_inline, style.horz_align);
    let anchor_v = compute_block_align_offset(axes.block_extent, req_block, style.vert_align);
    let anchor_origin_physical = axes
        .transform_to_physical
        .transform_point(anchor_u, anchor_v);

    let skewed_quad = match style.writing_mode {
        CellWritingMode::Skewed {
            angle_deg,
            shear_x_deg,
        } => Some(compute_skewed_cell_quad(outer_rect, angle_deg, shear_x_deg)),
        _ => None,
    };

    let clipped = style.clip_overflow && !fits;

    RotatedCellLayout {
        cell_index: input.cell_index,
        writing_mode: style.writing_mode,
        outer_rect,
        content_rect: axes.physical_content_rect,
        axes,
        lines: wrapped_lines,
        metrics,
        anchor_origin_physical,
        skewed_quad,
        clipped,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Paint IR v2 Command Emission
// ─────────────────────────────────────────────────────────────────────────────

/// Emit exact Paint IR v2 [`PaintCommand`]s (with balanced `Save`/`Restore`, optional
/// `PushClip`/`PopClip`, and `ConcatTransform` + `DrawText`) for a laid-out [`RotatedCellLayout`].
pub fn emit_rotated_cell_paint_commands(
    layout: &RotatedCellLayout,
    style: &RotatedCellStyle,
    origin_x: f64,
    origin_y: f64,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::new();
    let has_text = layout.lines.iter().any(|l| !l.text.is_empty());
    if !has_text {
        return cmds;
    }

    let fs = style.sanitized_font_size();
    let lh = style.line_height_px();
    let spacing_percent = if fs > ROT_EPS {
        ((style.letter_spacing_px / fs) * 100.0)
            .round()
            .clamp(-50.0, 50.0) as i16
    } else {
        0
    };

    cmds.push(PaintCommand::Save);
    if style.clip_overflow {
        let clip_rect = RectPx {
            x: origin_x + layout.content_rect.x,
            y: origin_y + layout.content_rect.y,
            width: layout.content_rect.width,
            height: layout.content_rect.height,
        };
        cmds.push(PaintCommand::PushClip {
            shape: ClipShape::Rect(clip_rect),
        });
    }

    match layout.writing_mode {
        CellWritingMode::VerticalRlTb => {
            // Emit per-segment commands directly in physical coordinates:
            // upright CJK/Hangul & Tate-Chu-Yoko render unrotated; SidewaysLatin wraps a 90° CW transform!
            for line in &layout.lines {
                // Column centerline X in physical coordinates (progressing right-to-left).
                let col_center_x = origin_x + layout.content_rect.x + layout.content_rect.width
                    - line.block_offset_px
                    - lh * 0.5;
                let base_y = origin_y + layout.content_rect.y;

                for seg in &line.vertical_segments {
                    if seg.text.trim().is_empty() {
                        continue;
                    }
                    match seg.kind {
                        VerticalSegmentKind::UprightGlyph | VerticalSegmentKind::TateChuYoko => {
                            let gx = col_center_x - seg.glyph_width_px * 0.5;
                            let gy = base_y + seg.inline_pos_px + fs * 0.85;
                            cmds.push(PaintCommand::DrawText {
                                x: gx,
                                y: gy,
                                text: seg.text.clone(),
                                font_family: style.font_family.clone(),
                                font_resource_id: None,
                                font_size_px: fs,
                                bold: style.bold,
                                italic: style.italic,
                                color: style.color,
                                width_px: seg.glyph_width_px,
                                ratio_percent: 100,
                                spacing_percent,
                                decorations: Box::new(TextDecorations::default()),
                                source_id: None,
                                editor_only: false,
                            });
                        }
                        VerticalSegmentKind::SidewaysLatin => {
                            let pivot_x = col_center_x;
                            let pivot_y = base_y + seg.inline_pos_px;
                            let seg_tf = Transform2D::translate(pivot_x, pivot_y)
                                .compose(&Transform2D::rotate_deg(90.0));
                            cmds.push(PaintCommand::Save);
                            cmds.push(PaintCommand::ConcatTransform(seg_tf));
                            let dec = TextDecorations {
                                rotated: Some(RotatedText {
                                    angle_deg: 90.0,
                                    pivot_x,
                                    pivot_y,
                                }),
                                ..TextDecorations::default()
                            };
                            cmds.push(PaintCommand::DrawText {
                                x: 0.0,
                                y: fs * 0.35,
                                text: seg.text.clone(),
                                font_family: style.font_family.clone(),
                                font_resource_id: None,
                                font_size_px: fs,
                                bold: style.bold,
                                italic: style.italic,
                                color: style.color,
                                width_px: seg.inline_advance_px,
                                ratio_percent: 100,
                                spacing_percent,
                                decorations: Box::new(dec),
                                source_id: None,
                                editor_only: false,
                            });
                            cmds.push(PaintCommand::Restore);
                        }
                    }
                }
            }
        }
        CellWritingMode::HorizontalLrTb => {
            let world_tf = Transform2D::translate(origin_x, origin_y)
                .compose(&layout.axes.transform_to_physical);
            if !world_tf.is_identity() {
                cmds.push(PaintCommand::ConcatTransform(world_tf));
            }
            for line in &layout.lines {
                if line.text.is_empty() {
                    continue;
                }
                cmds.push(PaintCommand::DrawText {
                    x: line.inline_offset_px,
                    y: line.block_offset_px + line.baseline_offset_px,
                    text: line.text.clone(),
                    font_family: style.font_family.clone(),
                    font_resource_id: None,
                    font_size_px: fs,
                    bold: style.bold,
                    italic: style.italic,
                    color: style.color,
                    width_px: line.inline_width_px,
                    ratio_percent: 100,
                    spacing_percent,
                    decorations: Box::new(TextDecorations::default()),
                    source_id: None,
                    editor_only: false,
                });
            }
        }
        CellWritingMode::Rotate90Cw
        | CellWritingMode::Rotate270Cw
        | CellWritingMode::Skewed { .. } => {
            let world_tf = Transform2D::translate(origin_x, origin_y)
                .compose(&layout.axes.transform_to_physical);
            cmds.push(PaintCommand::ConcatTransform(world_tf));
            let pivot = (
                origin_x + layout.anchor_origin_physical.0,
                origin_y + layout.anchor_origin_physical.1,
            );
            for line in &layout.lines {
                if line.text.is_empty() {
                    continue;
                }
                let dec = TextDecorations {
                    rotated: Some(RotatedText {
                        angle_deg: layout.axes.angle_deg,
                        pivot_x: pivot.0,
                        pivot_y: pivot.1,
                    }),
                    ..TextDecorations::default()
                };
                cmds.push(PaintCommand::DrawText {
                    x: line.inline_offset_px,
                    y: line.block_offset_px + line.baseline_offset_px,
                    text: line.text.clone(),
                    font_family: style.font_family.clone(),
                    font_resource_id: None,
                    font_size_px: fs,
                    bold: style.bold,
                    italic: style.italic,
                    color: style.color,
                    width_px: line.inline_width_px,
                    ratio_percent: 100,
                    spacing_percent,
                    decorations: Box::new(dec),
                    source_id: None,
                    editor_only: false,
                });
            }
        }
    }

    if style.clip_overflow {
        cmds.push(PaintCommand::PopClip);
    }
    cmds.push(PaintCommand::Restore);
    cmds
}
