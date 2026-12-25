//! Hancom `문단 첫 글자 장식` (Drop-Cap) Layout Engine.
//!
//! Supports all Hancom drop-cap placements:
//! - `TwoLines` (2줄), `ThreeLines` (3줄), `FourLines` (4줄), `CustomLines(n)`
//! - `MarginHang` (`여백` — left-margin hanging drop-cap with zero body text indentation)
//!
//! Computes exact glyph scaling, cap/baseline alignment, outer box border/fill/padding
//! geometry, and per-line horizontal exclusion widths for the first `N` lines of a paragraph.

use crate::model::{BorderLineStyle, FillBrush};
use crate::units::{ColorRef, HwpUnit, Margins, RectPx};
use serde::{Deserialize, Serialize};

/// Hancom `문단 첫 글자 장식` (Drop-Cap) placement mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DropCapMode {
    #[default]
    None,
    /// Span 2 lines inside the paragraph left edge (`2줄`).
    TwoLines,
    /// Span 3 lines inside the paragraph left edge (`3줄`).
    ThreeLines,
    /// Span 4 lines inside the paragraph left edge (`4줄`).
    FourLines,
    /// Span custom `N` lines (`2..=10`) inside the paragraph left edge.
    CustomLines(u8),
    /// Hang in the left page margin outside the paragraph column (`여백`).
    MarginHang {
        /// Number of body lines used to size the hanging glyph (Hancom default `2`).
        lines: u8,
    },
}

impl DropCapMode {
    /// Number of body lines spanned vertically (`0` for `None`).
    pub const fn spanned_lines(self) -> usize {
        match self {
            Self::None => 0,
            Self::TwoLines => 2,
            Self::ThreeLines => 3,
            Self::FourLines => 4,
            Self::CustomLines(n) => {
                if n < 2 {
                    2
                } else if n > 10 {
                    10
                } else {
                    n as usize
                }
            }
            Self::MarginHang { lines } => {
                if lines < 2 {
                    2
                } else if lines > 10 {
                    10
                } else {
                    lines as usize
                }
            }
        }
    }

    pub const fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }

    pub const fn is_margin_hang(self) -> bool {
        matches!(self, Self::MarginHang { .. })
    }
}

/// Complete Hancom Drop-Cap styling & geometry specification (`<hp:dropCap>` / `문단 첫 글자 장식`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropCapSpec {
    pub mode: DropCapMode,
    /// Optional font family override for the decorative initial character(s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_name: Option<String>,
    /// Number of leading character clusters decorated (Hancom default `1`).
    pub char_count: u8,
    pub text_color: ColorRef,
    pub bold: bool,
    pub italic: bool,
    /// Optional decorative box border stroke style (`BorderLineStyle::None` = unboxed).
    pub line_style: BorderLineStyle,
    pub line_width: HwpUnit,
    pub line_color: ColorRef,
    /// Optional decorative box background fill (`FillBrush::None` = transparent).
    pub fill: FillBrush,
    /// Inner padding between border box and glyph ink.
    pub padding: Margins,
    /// Horizontal clearance between the drop-cap outer box and adjacent body lines (`본문과의 간격`).
    pub distance_from_text: HwpUnit,
}

impl Default for DropCapSpec {
    fn default() -> Self {
        Self {
            mode: DropCapMode::None,
            font_name: None,
            char_count: 1,
            text_color: ColorRef::BLACK,
            bold: false,
            italic: false,
            line_style: BorderLineStyle::None,
            line_width: HwpUnit::from_mm(0.12),
            line_color: ColorRef::BLACK,
            fill: FillBrush::None,
            padding: Margins::default(),
            distance_from_text: HwpUnit::from_mm(2.0),
        }
    }
}

impl DropCapSpec {
    /// Construct an unboxed N-line drop-cap preset (`TwoLines`, `ThreeLines`, `FourLines`, etc.).
    pub fn preset(mode: DropCapMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    /// Construct a boxed & shaded drop-cap preset with solid border and inner padding.
    pub fn boxed(
        mode: DropCapMode,
        border_color: ColorRef,
        fill: FillBrush,
        padding: Margins,
    ) -> Self {
        Self {
            mode,
            line_style: BorderLineStyle::Solid,
            line_width: HwpUnit::from_mm(0.25),
            line_color: border_color,
            fill,
            padding,
            distance_from_text: HwpUnit::from_mm(2.5),
            ..Self::default()
        }
    }

    /// Returns `true` if a visible border stroke or background fill is active.
    pub fn has_box(&self) -> bool {
        !matches!(self.line_style, BorderLineStyle::None) || !matches!(self.fill, FillBrush::None)
    }
}

/// Paragraph metrics & column bounds needed to solve a drop-cap layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropCapParagraphMetrics {
    /// Column left X coordinate (px).
    pub content_x_px: f64,
    /// Paragraph line Y origin (top of line 0, px).
    pub paragraph_top_y_px: f64,
    /// Available paragraph content width before drop-cap exclusion (px).
    pub content_width_px: f64,
    /// Minimum X coordinate allowed on the page (for clamping `MarginHang`, typically `0.0` or page margin edge).
    pub page_min_x_px: f64,
    /// Nominal body font size (px).
    pub body_font_size_px: f64,
    /// Body font ascent (px).
    pub body_ascent_px: f64,
    /// Body font descent (px).
    pub body_descent_px: f64,
    /// Body cap-height (px); if `<= 0.0`, derived from `body_ascent_px * 0.85`.
    pub body_cap_height_px: f64,
    /// Computed body line height (px) for the first N lines.
    pub line_height_px: f64,
    /// Optional explicit advance width per character in em units (e.g. `1.0` for Hangul/CJK,
    /// `0.72` for Latin caps). If `None`, estimated automatically from the drop-cap script.
    pub glyph_advance_em: Option<f64>,
    /// Ascent ratio of the drop-cap font (`ascent / em`, default `0.85`).
    pub drop_cap_ascent_ratio: f64,
    /// Cap-height ratio of the drop-cap font (`cap_height / em`, default `0.78`).
    pub drop_cap_cap_ratio: f64,
}

impl DropCapParagraphMetrics {
    pub fn from_body_font(
        content_x_px: f64,
        paragraph_top_y_px: f64,
        content_width_px: f64,
        body_font_size_px: f64,
        line_spacing_percent: f64,
    ) -> Self {
        let fs = body_font_size_px.max(1.0);
        let ascent = fs * 0.85;
        let descent = fs * 0.15;
        let lh = fs * (line_spacing_percent.max(50.0) / 100.0);
        Self {
            content_x_px,
            paragraph_top_y_px,
            content_width_px: content_width_px.max(1.0),
            page_min_x_px: 0.0,
            body_font_size_px: fs,
            body_ascent_px: ascent,
            body_descent_px: descent,
            body_cap_height_px: fs * 0.78,
            line_height_px: lh,
            glyph_advance_em: None,
            drop_cap_ascent_ratio: 0.85,
            drop_cap_cap_ratio: 0.78,
        }
    }
}

/// Available horizontal span for a single indented line beside the drop-cap.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DropCapLineSlot {
    /// 0-based line index within the paragraph (`0..spanned_lines`).
    pub line_index: usize,
    /// Starting X coordinate for body text on this line (px).
    pub text_x_px: f64,
    /// Available horizontal width for body text on this line (px).
    pub available_width_px: f64,
}

/// Complete solved geometry for a Hancom Drop-Cap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropCapLayout {
    pub mode: DropCapMode,
    /// Extracted leading glyph text rendered as the drop-cap.
    pub drop_cap_text: String,
    /// Remaining paragraph text starting after the extracted drop-cap prefix.
    pub remaining_text: String,
    /// Number of body lines spanned vertically (`2..=10`).
    pub spanned_lines: usize,
    /// Exact computed font size for the drop-cap glyph(s) (px).
    pub scaled_font_size_px: f64,
    /// Measured/estimated ink width of the drop-cap glyph(s) (px).
    pub glyph_width_px: f64,
    /// Effective ink height of the drop-cap glyph(s) (px).
    pub glyph_height_px: f64,
    /// X origin where the drop-cap glyph(s) should be drawn (px).
    pub glyph_origin_x_px: f64,
    /// Baseline Y coordinate where the drop-cap glyph(s) should be drawn (px).
    pub glyph_baseline_y_px: f64,
    /// Outer decorative box (including border stroke and padding).
    pub box_rect: RectPx,
    /// Inner content box (inside border stroke and padding).
    pub inner_rect: RectPx,
    /// Border stroke width (`0.0` if `BorderLineStyle::None`).
    pub border_width_px: f64,
    /// Horizontal exclusion width deducted from the first `spanned_lines` (`0.0` for `MarginHang`).
    pub exclusion_width_px: f64,
    /// Per-line horizontal geometry for lines `0..spanned_lines`.
    pub line_slots: Vec<DropCapLineSlot>,
}

impl DropCapLayout {
    /// Query `(text_x_px, available_width_px)` for any 0-based `line_idx` of the paragraph.
    ///
    /// Lines `0..spanned_lines` receive the drop-cap exclusion; lines `>= spanned_lines`
    /// recover the full `(base_x_px, base_width_px)`.
    pub fn line_bounds_for(
        &self,
        line_idx: usize,
        base_x_px: f64,
        base_width_px: f64,
    ) -> (f64, f64) {
        if line_idx < self.spanned_lines && self.exclusion_width_px > 0.0 {
            let avail = (base_width_px - self.exclusion_width_px).max(1.0);
            (base_x_px + self.exclusion_width_px, avail)
        } else {
            (base_x_px, base_width_px.max(1.0))
        }
    }
}

/// Split `paragraph_text` into `(drop_cap_prefix, remaining_text)` for `char_count` leading
/// base characters (keeping attached Unicode combining marks with their base character).
pub fn split_drop_cap_prefix(paragraph_text: &str, char_count: u8) -> (String, String) {
    let target = usize::from(char_count.max(1));
    let mut base_seen = 0usize;
    let mut split_byte = 0usize;

    for (idx, ch) in paragraph_text.char_indices() {
        let is_combining = is_combining_mark(ch);
        if !is_combining {
            if base_seen >= target {
                break;
            }
            base_seen += 1;
        }
        split_byte = idx + ch.len_utf8();
    }

    (
        paragraph_text[..split_byte].to_string(),
        paragraph_text[split_byte..].to_string(),
    )
}

/// Solve exact glyph scaling, border/fill/padding box geometry, and per-line exclusion widths
/// for a Hancom Drop-Cap. Returns `None` if `spec.mode == DropCapMode::None` or text is empty.
pub fn compute_drop_cap_layout(
    spec: &DropCapSpec,
    paragraph_text: &str,
    metrics: &DropCapParagraphMetrics,
) -> Option<DropCapLayout> {
    if !spec.mode.is_active() || paragraph_text.is_empty() {
        return None;
    }

    let (drop_cap_text, remaining_text) = split_drop_cap_prefix(paragraph_text, spec.char_count);
    if drop_cap_text.is_empty() {
        return None;
    }

    let spanned_lines = spec.mode.spanned_lines();
    let n_f = spanned_lines as f64;
    let lh = metrics.line_height_px.max(1.0);
    let body_ascent = metrics.body_ascent_px.max(1.0);
    let body_descent = metrics.body_descent_px.max(0.0);
    let body_ink = (body_ascent + body_descent).max(1.0);
    let body_cap = if metrics.body_cap_height_px > 0.0 {
        metrics.body_cap_height_px
    } else {
        body_ascent * 0.85
    };
    let half_leading = ((lh - body_ink) * 0.5).max(0.0);

    let has_box = spec.has_box();
    let border_w = if matches!(spec.line_style, BorderLineStyle::None) {
        0.0
    } else {
        spec.line_width.to_px().max(0.5)
    };
    let pad_l = spec.padding.left.to_px().max(0.0);
    let pad_r = spec.padding.right.to_px().max(0.0);
    let pad_t = spec.padding.top.to_px().max(0.0);
    let pad_b = spec.padding.bottom.to_px().max(0.0);
    let dist_px = spec.distance_from_text.to_px().max(0.0);

    let cap_ratio = metrics.drop_cap_cap_ratio.clamp(0.45, 1.0);
    let ascent_ratio = metrics.drop_cap_ascent_ratio.clamp(0.5, 1.0);
    let descent_ratio = (1.0 - ascent_ratio).max(0.0);

    // Line 0 and Line (N-1) vertical anchors.
    let line0_ink_top = metrics.paragraph_top_y_px + half_leading;
    let line0_cap_top = line0_ink_top + (body_ascent - body_cap).max(0.0);
    let last_line_baseline =
        metrics.paragraph_top_y_px + (n_f - 1.0) * lh + half_leading + body_ascent;
    let last_line_ink_bottom = last_line_baseline + body_descent;

    let (box_y, box_h, scaled_font_size_px, glyph_baseline_y_px, glyph_height_px) = if has_box {
        // Boxed drop-cap spans from line 0 ink top to line (N-1) ink bottom.
        let b_y = line0_ink_top;
        let b_h = (last_line_ink_bottom - line0_ink_top).max(lh);
        let avail_inner_h = (b_h - 2.0 * border_w - pad_t - pad_b).max(metrics.body_font_size_px);
        let em_scale = avail_inner_h / (ascent_ratio + descent_ratio).max(0.5);
        let g_ascent = em_scale * ascent_ratio;
        let g_descent = em_scale * descent_ratio;
        let inner_top = b_y + border_w + pad_t;
        let inner_h = (b_h - 2.0 * border_w - pad_t - pad_b).max(1.0);
        let v_center_pad = ((inner_h - (g_ascent + g_descent)) * 0.5).max(0.0);
        let baseline_y = inner_top + v_center_pad + g_ascent;
        (b_y, b_h, em_scale, baseline_y, g_ascent + g_descent)
    } else {
        // Unboxed drop-cap aligns cap top to line 0 cap top and baseline to line (N-1) baseline.
        let target_cap_h = (last_line_baseline - line0_cap_top).max(body_cap);
        let em_scale = target_cap_h / cap_ratio;
        let g_descent = em_scale * descent_ratio;
        let b_y = line0_cap_top;
        let b_h = target_cap_h + g_descent;
        (
            b_y,
            b_h,
            em_scale,
            last_line_baseline,
            target_cap_h + g_descent,
        )
    };

    // Estimate glyph width from explicit advance ratio or script-aware defaults.
    let advance_em = metrics
        .glyph_advance_em
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or_else(|| estimate_drop_cap_advance_em(&drop_cap_text));
    let glyph_width_px = (scaled_font_size_px * advance_em).max(2.0);
    let box_w = glyph_width_px + pad_l + pad_r + 2.0 * border_w;

    // Position box horizontally: in-column vs left-margin hang.
    let (box_x, exclusion_width_px) = if spec.mode.is_margin_hang() {
        let bx = (metrics.content_x_px - dist_px - box_w).max(metrics.page_min_x_px);
        (bx, 0.0)
    } else {
        // Clamp exclusion width so at least 2 * body_font_size remains for text beside drop-cap.
        let min_text_w = (metrics.body_font_size_px * 2.0).min(metrics.content_width_px * 0.5);
        let max_excl = (metrics.content_width_px - min_text_w).max(0.0);
        let excl = (box_w + dist_px).min(max_excl);
        (metrics.content_x_px, excl)
    };

    let box_rect = RectPx {
        x: box_x,
        y: box_y,
        width: box_w,
        height: box_h,
    };
    let inner_rect = RectPx {
        x: box_x + border_w + pad_l,
        y: box_y + border_w + pad_t,
        width: (box_w - 2.0 * border_w - pad_l - pad_r).max(1.0),
        height: (box_h - 2.0 * border_w - pad_t - pad_b).max(1.0),
    };
    let glyph_origin_x_px = inner_rect.x + ((inner_rect.width - glyph_width_px) * 0.5).max(0.0);

    let line_slots: Vec<DropCapLineSlot> = (0..spanned_lines)
        .map(|line_index| {
            let text_x_px = metrics.content_x_px + exclusion_width_px;
            let available_width_px = (metrics.content_width_px - exclusion_width_px).max(1.0);
            DropCapLineSlot {
                line_index,
                text_x_px,
                available_width_px,
            }
        })
        .collect();

    Some(DropCapLayout {
        mode: spec.mode,
        drop_cap_text,
        remaining_text,
        spanned_lines,
        scaled_font_size_px,
        glyph_width_px,
        glyph_height_px,
        glyph_origin_x_px,
        glyph_baseline_y_px,
        box_rect,
        inner_rect,
        border_width_px: border_w,
        exclusion_width_px,
        line_slots,
    })
}

fn estimate_drop_cap_advance_em(s: &str) -> f64 {
    let mut total = 0.0_f64;
    for ch in s.chars() {
        if is_combining_mark(ch) {
            continue;
        }
        let cp = ch as u32;
        if (0xAC00..=0xD7A3).contains(&cp)
            || (0x4E00..=0x9FFF).contains(&cp)
            || (0x3040..=0x30FF).contains(&cp)
            || (0xFF00..=0xFFEF).contains(&cp)
        {
            total += 1.0;
        } else if ch == 'W' || ch == 'M' {
            total += 0.92;
        } else if ch == 'I' || ch == 'i' || ch == 'l' || ch == '1' {
            total += 0.36;
        } else if ch.is_ascii_uppercase() {
            total += 0.74;
        } else {
            total += 0.60;
        }
    }
    total.max(0.35)
}

const fn is_combining_mark(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
    )
}
