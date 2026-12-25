//! Full `tategaki` vertical-text table cell & 90°/270° rotated column layout with
//! intrinsic height↔width transposition and fixed-point row-height convergence when
//! floating objects exist inside cells.

use crate::model::section::VerticalTextMode;
use crate::model::table::{CellRotation, TextWrapMode, VerticalAlign};
use crate::paint::commands::{PaintColor, PaintCommand, RotatedText, TextDecorations};
use crate::paint::tree::Transform2D;
use crate::renderer::table_layout::grid::{CellPadding, TableGrid};
use crate::renderer::table_layout::sizing::{
    CellTextBox, RowHeightDistribution, compute_cell_text_box, compute_vertical_offset,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

const LAYOUT_EPS: f64 = 1e-6;

/// Unified writing orientation of a table cell combining Hancom `VerticalTextMode`
/// (`tategaki`) and `CellRotation` (`90°`/`270°`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CellWritingOrientation {
    /// Standard left-to-right horizontal lines stacked top-to-bottom.
    #[default]
    Horizontal,
    /// True CJK vertical writing (`세로쓰기` / `tategaki`): glyphs stack top-to-bottom,
    /// columns flow right-to-left.
    Tategaki {
        mode: VerticalTextMode,
        /// Enable `tate-chu-yoko` (`세로중가로`): 2-digit numbers render upright side-by-side.
        tate_chu_yoko: bool,
    },
    /// Whole cell text box rotated 90° clockwise (local +X runs downward, +Y runs leftward).
    Rotated90Cw,
    /// Whole cell text box rotated 270° clockwise / 90° CCW (local +X runs upward, +Y runs rightward).
    Rotated270Cw,
}

impl CellWritingOrientation {
    /// Derive orientation from Hancom `RichTableCell` fields.
    pub const fn from_rich_cell(text_direction: VerticalTextMode, rotation: CellRotation) -> Self {
        match text_direction {
            VerticalTextMode::VerticalRotateLatin => Self::Tategaki {
                mode: VerticalTextMode::VerticalRotateLatin,
                tate_chu_yoko: true,
            },
            VerticalTextMode::VerticalUprightLatin => Self::Tategaki {
                mode: VerticalTextMode::VerticalUprightLatin,
                tate_chu_yoko: true,
            },
            VerticalTextMode::Horizontal => match rotation {
                CellRotation::Deg90 => Self::Rotated90Cw,
                CellRotation::Deg270 => Self::Rotated270Cw,
                CellRotation::Deg0 | CellRotation::Custom(_) => Self::Horizontal,
            },
        }
    }

    /// `true` when inline progression runs vertically (transposing width ↔ height).
    pub const fn is_transposed(self) -> bool {
        !matches!(self, Self::Horizontal)
    }

    /// Corresponding [`CellRotation`] for [`compute_cell_text_box`].
    pub const fn cell_rotation(self) -> CellRotation {
        match self {
            Self::Horizontal | Self::Tategaki { .. } => CellRotation::Deg0,
            Self::Rotated90Cw => CellRotation::Deg90,
            Self::Rotated270Cw => CellRotation::Deg270,
        }
    }
}

/// A floating object (image, chart, or shape) anchored inside a table cell.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CellFloatObject {
    /// Horizontal offset relative to the cell's inner content origin (`>= 0`).
    pub x_offset_px: f64,
    /// Vertical offset relative to the cell's inner content origin (`>= 0`).
    pub y_offset_px: f64,
    pub width_px: f64,
    pub height_px: f64,
    pub wrap_mode: TextWrapMode,
    /// Clear margin around the float rectangle in pixels.
    pub margin_px: f64,
}

impl CellFloatObject {
    pub const fn new(
        x_offset_px: f64,
        y_offset_px: f64,
        width_px: f64,
        height_px: f64,
        wrap_mode: TextWrapMode,
    ) -> Self {
        Self {
            x_offset_px,
            y_offset_px,
            width_px,
            height_px,
            wrap_mode,
            margin_px: 2.0,
        }
    }

    /// Whether this float displaces surrounding text inside the cell.
    pub const fn displaces_text(&self) -> bool {
        matches!(
            self.wrap_mode,
            TextWrapMode::Square | TextWrapMode::Tight | TextWrapMode::TopAndBottom
        )
    }

    /// Whether this float contributes to the cell's minimum physical height clearance.
    pub const fn contributes_to_cell_height(&self) -> bool {
        !matches!(
            self.wrap_mode,
            TextWrapMode::BehindText | TextWrapMode::InFrontOfText
        )
    }

    /// Exclusion rectangle inflated by `margin_px` in cell-local inner content coordinates.
    pub fn exclusion_rect(&self) -> RectPx {
        let m = self.margin_px.max(0.0);
        RectPx {
            x: (self.x_offset_px - m).max(0.0),
            y: (self.y_offset_px - m).max(0.0),
            width: self.width_px.max(0.0) + 2.0 * m,
            height: self.height_px.max(0.0) + 2.0 * m,
        }
    }

    /// Bottom extent inside the cell's inner content box.
    pub fn bottom_extent(&self) -> f64 {
        self.y_offset_px.max(0.0) + self.height_px.max(0.0) + self.margin_px.max(0.0)
    }

    /// Right extent inside the cell's inner content box.
    pub fn right_extent(&self) -> f64 {
        self.x_offset_px.max(0.0) + self.width_px.max(0.0) + self.margin_px.max(0.0)
    }
}

/// Intrinsic width & height bounds after height↔width transposition for vertical/rotated cells.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TransposedIntrinsicMetrics {
    pub orientation: CellWritingOrientation,
    /// Minimum physical outer width in pixels.
    pub min_width_px: f64,
    /// Preferred/unwrapped physical outer width in pixels.
    pub max_width_px: f64,
    /// Minimum physical outer height in pixels.
    pub min_height_px: f64,
    /// Preferred/unwrapped physical outer height in pixels.
    pub max_height_px: f64,
    /// Logical inline-axis total advance before wrapping.
    pub total_inline_advance_px: f64,
    /// Line/column pitch along the stacking axis.
    pub line_pitch_px: f64,
}

/// Single positioned glyph or cluster inside a vertical / rotated cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PositionedVerticalGlyph {
    pub text: String,
    pub column_index: usize,
    /// Position in cell-outer (or local rotated) coordinates.
    pub x: f64,
    pub y: f64,
    pub advance_px: f64,
    pub font_size_px: f64,
    /// `true` when this glyph itself is rotated 90° CW inside a `Tategaki` column (Latin run).
    pub rotated_90_cw: bool,
    /// `true` when rendered as horizontal `tate-chu-yoko` (`세로중가로`) inside a vertical column.
    pub is_tate_chu_yoko: bool,
}

/// Column strip metadata for a laid-out vertical/rotated cell.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VerticalColumnBox {
    pub column_index: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub glyph_count: usize,
}

/// Complete layout output for a vertical (`tategaki`) or `90°`/`270°` rotated cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerticalCellLayout {
    pub orientation: CellWritingOrientation,
    pub cell_rect: RectPx,
    pub text_box: CellTextBox,
    pub columns: Vec<VerticalColumnBox>,
    pub glyphs: Vec<PositionedVerticalGlyph>,
    pub required_width_px: f64,
    pub required_height_px: f64,
    /// Number of line/column wraps forced by floating objects inside the cell.
    pub float_affected_bands: usize,
}

/// Per-cell content descriptor passed to the row-height convergence solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerticalCellInput {
    pub text: String,
    pub orientation: CellWritingOrientation,
    pub font_size_px: f64,
    pub line_height_ratio: f64,
    pub floats: Vec<CellFloatObject>,
}

impl Default for VerticalCellInput {
    fn default() -> Self {
        Self {
            text: String::new(),
            orientation: CellWritingOrientation::Horizontal,
            font_size_px: 12.0,
            line_height_ratio: 1.35,
            floats: Vec::new(),
        }
    }
}

/// Convergence solver parameters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ConvergenceConfig {
    pub max_iterations: usize,
    pub epsilon_px: f64,
}

impl Default for ConvergenceConfig {
    fn default() -> Self {
        Self {
            max_iterations: 16,
            epsilon_px: 0.05,
        }
    }
}

/// Output of fixed-point row-height convergence across vertical/rotated cells & floats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowHeightConvergenceResult {
    pub row_heights: Vec<f64>,
    pub cell_required_heights: Vec<f64>,
    pub iterations: usize,
    pub converged: bool,
    pub max_final_delta: f64,
}

#[derive(Debug, Clone)]
struct VerticalAtom {
    text: String,
    inline_advance: f64,
    rotated_90_cw: bool,
    is_tate_chu_yoko: bool,
    hard_break: bool,
}

fn is_cjk_upright(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1100..=0x11FF
            | 0x2E80..=0x2FFF
            | 0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3130..=0x318F
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF01..=0xFF60
    )
}

fn char_advance_horizontal(ch: char, font_size_px: f64) -> f64 {
    if ch.is_whitespace() {
        font_size_px * 0.30
    } else if is_cjk_upright(ch) {
        font_size_px
    } else {
        font_size_px * 0.56
    }
}

/// Tokenize text into atomic vertical layout units honoring `VerticalRotateLatin`,
/// `VerticalUprightLatin`, and 2-digit `tate-chu-yoko` (`세로중가로`).
fn tokenize_vertical_atoms(
    text: &str,
    mode: VerticalTextMode,
    tate_chu_yoko: bool,
    font_size_px: f64,
) -> Vec<VerticalAtom> {
    let chars: Vec<char> = text.chars().collect();
    let mut atoms = Vec::with_capacity(chars.len());
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '\n' {
            atoms.push(VerticalAtom {
                text: String::new(),
                inline_advance: 0.0,
                rotated_90_cw: false,
                is_tate_chu_yoko: false,
                hard_break: true,
            });
            i += 1;
            continue;
        }

        // Detect exact 2-digit ASCII number run for `tate-chu-yoko` (e.g., "24" in "2024" -> no,
        // isolated 2-digit numbers like "12월" -> yes).
        if tate_chu_yoko && ch.is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let run_len = i - start;
            if run_len == 2 {
                let s: String = chars[start..i].iter().collect();
                atoms.push(VerticalAtom {
                    text: s,
                    inline_advance: font_size_px,
                    rotated_90_cw: false,
                    is_tate_chu_yoko: true,
                    hard_break: false,
                });
                continue;
            }
            // Otherwise emit digits according to VerticalTextMode.
            for &d in &chars[start..i] {
                let rot = matches!(mode, VerticalTextMode::VerticalRotateLatin);
                atoms.push(VerticalAtom {
                    text: d.to_string(),
                    inline_advance: if rot {
                        font_size_px * 0.56
                    } else {
                        font_size_px
                    },
                    rotated_90_cw: rot,
                    is_tate_chu_yoko: false,
                    hard_break: false,
                });
            }
            continue;
        }

        if is_cjk_upright(ch) {
            atoms.push(VerticalAtom {
                text: ch.to_string(),
                inline_advance: font_size_px,
                rotated_90_cw: false,
                is_tate_chu_yoko: false,
                hard_break: false,
            });
            i += 1;
        } else if matches!(mode, VerticalTextMode::VerticalRotateLatin) && !ch.is_whitespace() {
            // Group contiguous ASCII/Latin characters into a rotated word run.
            let start = i;
            while i < chars.len()
                && !chars[i].is_whitespace()
                && chars[i] != '\n'
                && !is_cjk_upright(chars[i])
                && !(tate_chu_yoko && chars[i].is_ascii_digit())
            {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            let adv: f64 = s
                .chars()
                .map(|c| char_advance_horizontal(c, font_size_px))
                .sum();
            atoms.push(VerticalAtom {
                text: s,
                inline_advance: adv.max(font_size_px * 0.5),
                rotated_90_cw: true,
                is_tate_chu_yoko: false,
                hard_break: false,
            });
        } else {
            let adv = if ch.is_whitespace() {
                font_size_px * 0.35
            } else {
                font_size_px
            };
            atoms.push(VerticalAtom {
                text: ch.to_string(),
                inline_advance: adv,
                rotated_90_cw: false,
                is_tate_chu_yoko: false,
                hard_break: false,
            });
            i += 1;
        }
    }

    atoms
}

/// Compute intrinsic width & height bounds with full height↔width transposition for
/// `Tategaki`, `Rotated90Cw`, and `Rotated270Cw` cells.
pub fn compute_transposed_intrinsic(
    text: &str,
    orientation: CellWritingOrientation,
    font_size_px: f64,
    line_height_ratio: f64,
    padding: CellPadding,
    target_cross_axis_px: Option<f64>,
    floats: &[CellFloatObject],
) -> TransposedIntrinsicMetrics {
    let fs = font_size_px.max(1.0);
    let pitch = (fs * line_height_ratio.max(1.0)).max(fs);

    let float_min_w = floats
        .iter()
        .filter(|f| f.contributes_to_cell_height())
        .map(CellFloatObject::right_extent)
        .fold(0.0_f64, f64::max);
    let float_min_h = floats
        .iter()
        .filter(|f| f.contributes_to_cell_height())
        .map(CellFloatObject::bottom_extent)
        .fold(0.0_f64, f64::max);

    match orientation {
        CellWritingOrientation::Horizontal => {
            let lines: Vec<&str> = if text.is_empty() {
                vec![""]
            } else {
                text.split('\n').collect()
            };
            let mut max_line_w = 0.0_f64;
            let mut min_atom_w = 0.0_f64;
            let mut total_inline = 0.0_f64;
            for line in &lines {
                let lw: f64 = line.chars().map(|c| char_advance_horizontal(c, fs)).sum();
                max_line_w = max_line_w.max(lw);
                total_inline += lw;
                for word in line.split_whitespace() {
                    let ww: f64 = word.chars().map(|c| char_advance_horizontal(c, fs)).sum();
                    min_atom_w = min_atom_w.max(ww);
                }
            }
            if min_atom_w <= LAYOUT_EPS && !text.is_empty() {
                min_atom_w = fs;
            }
            let min_w = min_atom_w.max(float_min_w) + padding.horiz();
            let max_w = max_line_w.max(float_min_w) + padding.horiz();
            let natural_h = (lines.len().max(1) as f64 * pitch).max(float_min_h) + padding.vert();
            TransposedIntrinsicMetrics {
                orientation,
                min_width_px: min_w,
                max_width_px: max_w.max(min_w),
                min_height_px: natural_h,
                max_height_px: natural_h,
                total_inline_advance_px: total_inline,
                line_pitch_px: pitch,
            }
        }
        CellWritingOrientation::Tategaki {
            mode,
            tate_chu_yoko,
        } => {
            let atoms = tokenize_vertical_atoms(text, mode, tate_chu_yoko, fs);
            let mut para_extents: Vec<f64> = vec![0.0];
            let mut max_atom = 0.0_f64;
            let mut total_inline = 0.0_f64;
            for a in &atoms {
                if a.hard_break {
                    para_extents.push(0.0);
                } else {
                    if let Some(last) = para_extents.last_mut() {
                        *last += a.inline_advance;
                    }
                    max_atom = max_atom.max(a.inline_advance);
                    total_inline += a.inline_advance;
                }
            }
            let unwrapped_col_h = para_extents.iter().copied().fold(0.0_f64, f64::max);
            let min_inner_h = max_atom.max(fs);
            // Height↔Width transposition:
            // - Logical inline extent -> physical height
            // - Logical column stacking -> physical width
            let cols_at_target = if let Some(target_h) = target_cross_axis_px {
                let avail_h = (target_h - padding.vert()).max(min_inner_h);
                para_extents
                    .iter()
                    .map(|&ext| (ext / avail_h).ceil().max(1.0) as usize)
                    .sum::<usize>()
                    .max(1)
            } else {
                para_extents.len().max(1)
            };

            let min_width_px =
                (pitch * (para_extents.len().max(1) as f64)).max(float_min_w) + padding.horiz();
            let max_width_px = (pitch * (cols_at_target as f64)).max(float_min_w) + padding.horiz();
            let min_height_px = min_inner_h.max(float_min_h) + padding.vert();
            let max_height_px = unwrapped_col_h.max(min_inner_h).max(float_min_h) + padding.vert();

            TransposedIntrinsicMetrics {
                orientation,
                min_width_px,
                max_width_px: max_width_px.max(min_width_px),
                min_height_px,
                max_height_px: max_height_px.max(min_height_px),
                total_inline_advance_px: total_inline,
                line_pitch_px: pitch,
            }
        }
        CellWritingOrientation::Rotated90Cw | CellWritingOrientation::Rotated270Cw => {
            // Identical axis transposition to vertical text:
            // inline advance runs vertically (cell height), line stacking runs horizontally (cell width).
            let lines: Vec<&str> = if text.is_empty() {
                vec![""]
            } else {
                text.split('\n').collect()
            };
            let mut max_line_inline = 0.0_f64;
            let mut max_word_inline = 0.0_f64;
            let mut total_inline = 0.0_f64;
            let mut para_extents = Vec::with_capacity(lines.len());
            for line in &lines {
                let lw: f64 = line.chars().map(|c| char_advance_horizontal(c, fs)).sum();
                para_extents.push(lw);
                max_line_inline = max_line_inline.max(lw);
                total_inline += lw;
                for word in line.split_whitespace() {
                    let ww: f64 = word.chars().map(|c| char_advance_horizontal(c, fs)).sum();
                    max_word_inline = max_word_inline.max(ww);
                }
            }
            let min_inner_h = max_word_inline.max(if text.is_empty() { 0.0 } else { fs });
            let cols_at_target = if let Some(target_h) = target_cross_axis_px {
                let avail_h = (target_h - padding.vert()).max(min_inner_h.max(fs));
                para_extents
                    .iter()
                    .map(|&ext| (ext / avail_h).ceil().max(1.0) as usize)
                    .sum::<usize>()
                    .max(1)
            } else {
                lines.len().max(1)
            };

            let min_width_px =
                (lines.len().max(1) as f64 * pitch).max(float_min_w) + padding.horiz();
            let max_width_px = (cols_at_target as f64 * pitch).max(float_min_w) + padding.horiz();
            let min_height_px = min_inner_h.max(float_min_h) + padding.vert();
            let max_height_px = max_line_inline.max(min_inner_h).max(float_min_h) + padding.vert();

            TransposedIntrinsicMetrics {
                orientation,
                min_width_px,
                max_width_px: max_width_px.max(min_width_px),
                min_height_px,
                max_height_px: max_height_px.max(min_height_px),
                total_inline_advance_px: total_inline,
                line_pitch_px: pitch,
            }
        }
    }
}

/// Measure the required outer cell height when horizontal text wraps around floating objects
/// inside `inner_width`. Returns `(required_outer_height, float_affected_bands)`.
fn measure_horizontal_height_with_floats(
    text: &str,
    font_size_px: f64,
    line_pitch: f64,
    inner_width: f64,
    padding: CellPadding,
    floats: &[CellFloatObject],
) -> (f64, usize) {
    let eff_w = inner_width.max(font_size_px);
    let mut y = 0.0_f64;
    let mut float_bands = 0usize;

    let paragraphs: Vec<&str> = if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').collect()
    };

    for para in paragraphs {
        if para.is_empty() {
            y += line_pitch;
            continue;
        }
        let chars: Vec<char> = para.chars().collect();
        let mut idx = 0usize;
        while idx < chars.len() {
            // Skip past any `TopAndBottom` floats intersecting `[y, y + line_pitch)`.
            let mut jumped = true;
            let mut guard = 0usize;
            while jumped && guard < 32 {
                jumped = false;
                guard += 1;
                for fl in floats {
                    if fl.wrap_mode == TextWrapMode::TopAndBottom {
                        let r = fl.exclusion_rect();
                        if y < r.y + r.height && y + line_pitch > r.y {
                            y = r.y + r.height;
                            float_bands += 1;
                            jumped = true;
                        }
                    }
                }
            }

            // Compute available line width subtracting overlapping `Square`/`Tight` floats.
            let mut stolen_w = 0.0_f64;
            for fl in floats {
                if matches!(fl.wrap_mode, TextWrapMode::Square | TextWrapMode::Tight) {
                    let r = fl.exclusion_rect();
                    if y < r.y + r.height && y + line_pitch > r.y {
                        stolen_w += r.width;
                    }
                }
            }
            if stolen_w > LAYOUT_EPS {
                float_bands += 1;
            }
            let avail_w = (eff_w - stolen_w).max(font_size_px);

            let mut line_w = 0.0_f64;
            let start = idx;
            while idx < chars.len() {
                let cw = char_advance_horizontal(chars[idx], font_size_px);
                if idx > start && line_w + cw > avail_w + LAYOUT_EPS {
                    break;
                }
                line_w += cw;
                idx += 1;
            }
            y += line_pitch;
        }
    }

    let float_bottom = floats
        .iter()
        .filter(|f| f.contributes_to_cell_height())
        .map(CellFloatObject::bottom_extent)
        .fold(0.0_f64, f64::max);

    let req_inner_h = y.max(float_bottom);
    (req_inner_h + padding.vert(), float_bands)
}

/// Lay out a `Tategaki`, `Rotated90Cw`, or `Rotated270Cw` (or `Horizontal`) cell into exact
/// column strips, positioned glyphs, transposed required dimensions, and float avoidance.
#[allow(clippy::too_many_arguments)]
pub fn layout_vertical_cell(
    cell_rect: RectPx,
    padding: CellPadding,
    text: &str,
    orientation: CellWritingOrientation,
    font_size_px: f64,
    line_height_ratio: f64,
    vertical_align: VerticalAlign,
    floats: &[CellFloatObject],
) -> VerticalCellLayout {
    let fs = font_size_px.max(1.0);
    let pitch = (fs * line_height_ratio.max(1.0)).max(fs);
    let text_box = compute_cell_text_box(cell_rect, padding, orientation.cell_rotation());
    let inner_w = text_box.content_rect.width.max(0.0);
    let inner_h = text_box.content_rect.height.max(0.0);

    match orientation {
        CellWritingOrientation::Horizontal => {
            let (req_h, float_bands) =
                measure_horizontal_height_with_floats(text, fs, pitch, inner_w, padding, floats);
            let intrinsic = compute_transposed_intrinsic(
                text,
                orientation,
                fs,
                line_height_ratio,
                padding,
                None,
                floats,
            );
            let mut glyphs = Vec::new();
            let mut columns = Vec::new();
            let lines: Vec<&str> = if text.is_empty() {
                Vec::new()
            } else {
                text.split('\n').collect()
            };
            let content_h = (lines.len() as f64) * pitch;
            let v_off = compute_vertical_offset(inner_h, content_h, vertical_align);
            for (li, line) in lines.iter().enumerate() {
                let ly = text_box.content_rect.y + v_off + (li as f64) * pitch;
                let lw: f64 = line.chars().map(|c| char_advance_horizontal(c, fs)).sum();
                columns.push(VerticalColumnBox {
                    column_index: li,
                    x: text_box.content_rect.x,
                    y: ly,
                    width: lw,
                    height: pitch,
                    glyph_count: line.chars().count(),
                });
                glyphs.push(PositionedVerticalGlyph {
                    text: (*line).to_string(),
                    column_index: li,
                    x: text_box.content_rect.x,
                    y: ly + fs * 0.82,
                    advance_px: lw,
                    font_size_px: fs,
                    rotated_90_cw: false,
                    is_tate_chu_yoko: false,
                });
            }
            VerticalCellLayout {
                orientation,
                cell_rect,
                text_box,
                columns,
                glyphs,
                required_width_px: intrinsic.min_width_px,
                required_height_px: req_h,
                float_affected_bands: float_bands,
            }
        }
        CellWritingOrientation::Tategaki {
            mode,
            tate_chu_yoko,
        } => {
            let atoms = tokenize_vertical_atoms(text, mode, tate_chu_yoko, fs);
            // Determine maximum physical columns fitting in `inner_w`.
            let max_cols = ((inner_w / pitch).floor() as usize).max(1);
            // Compute minimum column height needed so all atoms fit within `max_cols` columns,
            // while respecting `inner_h` when cell height is already taller.
            let total_adv: f64 = atoms.iter().map(|a| a.inline_advance).sum();
            let max_atom: f64 = atoms.iter().map(|a| a.inline_advance).fold(fs, f64::max);
            let float_bottom = floats
                .iter()
                .filter(|f| f.contributes_to_cell_height())
                .map(CellFloatObject::bottom_extent)
                .fold(0.0_f64, f64::max);

            // Height needed when wrapping across at most `max_cols` columns (plus float height loss).
            let mut float_blocked_col_h = 0.0_f64;
            for fl in floats {
                if fl.displaces_text() {
                    let r = fl.exclusion_rect();
                    float_blocked_col_h += r.height;
                }
            }
            let min_h_for_width =
                ((total_adv + float_blocked_col_h) / (max_cols as f64)).max(max_atom);
            let col_limit_h = inner_h.max(min_h_for_width);

            let mut columns: Vec<VerticalColumnBox> = Vec::new();
            let mut glyphs: Vec<PositionedVerticalGlyph> = Vec::new();
            let mut col_idx = 0usize;
            let mut cursor_y = 0.0_f64;
            let mut max_used_col_h = 0.0_f64;
            let mut col_glyph_count = 0usize;
            let mut float_bands = 0usize;

            let col_x_for = |ci: usize| -> f64 {
                // Right-to-left column progression inside content_rect!
                text_box.content_rect.x + inner_w - ((ci + 1) as f64) * pitch
            };

            for atom in &atoms {
                if atom.hard_break {
                    columns.push(VerticalColumnBox {
                        column_index: col_idx,
                        x: col_x_for(col_idx),
                        y: text_box.content_rect.y,
                        width: pitch,
                        height: cursor_y,
                        glyph_count: col_glyph_count,
                    });
                    max_used_col_h = max_used_col_h.max(cursor_y);
                    col_idx += 1;
                    cursor_y = 0.0;
                    col_glyph_count = 0;
                    continue;
                }

                // Skip over any floating object overlapping this vertical column strip.
                let cx_local = (inner_w - ((col_idx + 1) as f64) * pitch).max(0.0);
                for fl in floats {
                    if fl.displaces_text() {
                        let r = fl.exclusion_rect();
                        let x_overlap = cx_local < r.x + r.width && cx_local + pitch > r.x;
                        let y_overlap =
                            cursor_y < r.y + r.height && cursor_y + atom.inline_advance > r.y;
                        if x_overlap && y_overlap {
                            cursor_y = r.y + r.height;
                            float_bands += 1;
                        }
                    }
                }

                if col_glyph_count > 0 && cursor_y + atom.inline_advance > col_limit_h + LAYOUT_EPS
                {
                    columns.push(VerticalColumnBox {
                        column_index: col_idx,
                        x: col_x_for(col_idx),
                        y: text_box.content_rect.y,
                        width: pitch,
                        height: cursor_y,
                        glyph_count: col_glyph_count,
                    });
                    max_used_col_h = max_used_col_h.max(cursor_y);
                    col_idx += 1;
                    cursor_y = 0.0;
                    col_glyph_count = 0;
                }

                let gx = col_x_for(col_idx) + (pitch - fs) * 0.5;
                let gy = text_box.content_rect.y + cursor_y + fs * 0.85;
                glyphs.push(PositionedVerticalGlyph {
                    text: atom.text.clone(),
                    column_index: col_idx,
                    x: gx,
                    y: gy,
                    advance_px: atom.inline_advance,
                    font_size_px: if atom.is_tate_chu_yoko { fs * 0.85 } else { fs },
                    rotated_90_cw: atom.rotated_90_cw,
                    is_tate_chu_yoko: atom.is_tate_chu_yoko,
                });
                cursor_y += atom.inline_advance;
                col_glyph_count += 1;
            }

            if col_glyph_count > 0 || columns.is_empty() {
                columns.push(VerticalColumnBox {
                    column_index: col_idx,
                    x: col_x_for(col_idx),
                    y: text_box.content_rect.y,
                    width: pitch,
                    height: cursor_y,
                    glyph_count: col_glyph_count,
                });
                max_used_col_h = max_used_col_h.max(cursor_y);
            }

            let req_w = (columns.len() as f64 * pitch).max(
                floats
                    .iter()
                    .filter(|f| f.contributes_to_cell_height())
                    .map(CellFloatObject::right_extent)
                    .fold(0.0_f64, f64::max),
            ) + padding.horiz();
            let req_h = max_used_col_h.max(float_bottom) + padding.vert();

            VerticalCellLayout {
                orientation,
                cell_rect,
                text_box,
                columns,
                glyphs,
                required_width_px: req_w,
                required_height_px: req_h,
                float_affected_bands: float_bands,
            }
        }
        CellWritingOrientation::Rotated90Cw | CellWritingOrientation::Rotated270Cw => {
            // In 90°/270° rotated cells, local +X spans physical cell height (`measure_width = inner_h`)
            // and local +Y stacks across physical cell width (`measure_height = inner_w`).
            let max_lines = ((inner_w / pitch).floor() as usize).max(1);
            let total_adv: f64 = text
                .chars()
                .filter(|&c| c != '\n')
                .map(|c| char_advance_horizontal(c, fs))
                .sum();
            let max_word: f64 = text
                .split_whitespace()
                .map(|w| {
                    w.chars()
                        .map(|c| char_advance_horizontal(c, fs))
                        .sum::<f64>()
                })
                .fold(0.0_f64, f64::max);
            let float_bottom = floats
                .iter()
                .filter(|f| f.contributes_to_cell_height())
                .map(CellFloatObject::bottom_extent)
                .fold(0.0_f64, f64::max);
            let float_extra_h: f64 = floats
                .iter()
                .filter(|f| f.displaces_text())
                .map(|f| f.exclusion_rect().height)
                .sum();
            let float_bands = floats.iter().filter(|f| f.displaces_text()).count();

            let needed_measure_w = ((total_adv + float_extra_h) / (max_lines as f64)).max(max_word);
            let eff_measure_w = text_box.measure_width.max(needed_measure_w).max(fs);

            let mut columns = Vec::new();
            let mut glyphs = Vec::new();
            let mut line_idx = 0usize;
            let mut max_line_len = 0.0_f64;

            for para in text.split('\n') {
                let chars: Vec<char> = para.chars().collect();
                if chars.is_empty() {
                    columns.push(VerticalColumnBox {
                        column_index: line_idx,
                        x: 0.0,
                        y: (line_idx as f64) * pitch,
                        width: 0.0,
                        height: pitch,
                        glyph_count: 0,
                    });
                    line_idx += 1;
                    continue;
                }
                let mut i = 0usize;
                while i < chars.len() {
                    let start = i;
                    let mut lw = 0.0_f64;
                    while i < chars.len() {
                        let cw = char_advance_horizontal(chars[i], fs);
                        if i > start && lw + cw > eff_measure_w + LAYOUT_EPS {
                            break;
                        }
                        lw += cw;
                        i += 1;
                    }
                    let slice: String = chars[start..i].iter().collect();
                    let ly = (line_idx as f64) * pitch;
                    max_line_len = max_line_len.max(lw);
                    columns.push(VerticalColumnBox {
                        column_index: line_idx,
                        x: 0.0,
                        y: ly,
                        width: lw,
                        height: pitch,
                        glyph_count: slice.chars().count(),
                    });
                    glyphs.push(PositionedVerticalGlyph {
                        text: slice,
                        column_index: line_idx,
                        x: 0.0,
                        y: ly + fs * 0.82,
                        advance_px: lw,
                        font_size_px: fs,
                        rotated_90_cw: matches!(orientation, CellWritingOrientation::Rotated90Cw),
                        is_tate_chu_yoko: false,
                    });
                    line_idx += 1;
                }
            }

            let req_w = (columns.len().max(1) as f64 * pitch) + padding.horiz();
            let req_h = max_line_len.max(float_bottom) + padding.vert();

            VerticalCellLayout {
                orientation,
                cell_rect,
                text_box,
                columns,
                glyphs,
                required_width_px: req_w,
                required_height_px: req_h,
                float_affected_bands: float_bands,
            }
        }
    }
}

/// Emit Paint IR v2 commands for a laid-out vertical (`tategaki`) or `90°`/`270°` rotated cell.
pub fn emit_vertical_cell_commands(
    layout: &VerticalCellLayout,
    font_family: &str,
    bold: bool,
    color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    if layout.glyphs.is_empty() {
        return;
    }

    match layout.orientation {
        CellWritingOrientation::Rotated90Cw | CellWritingOrientation::Rotated270Cw => {
            out.push(PaintCommand::Save);
            out.push(PaintCommand::ConcatTransform(
                layout.text_box.rotation_transform,
            ));
            for g in &layout.glyphs {
                out.push(PaintCommand::DrawText {
                    x: g.x,
                    y: g.y,
                    text: g.text.clone(),
                    font_family: font_family.to_string(),
                    font_resource_id: None,
                    font_size_px: g.font_size_px,
                    bold,
                    italic: false,
                    color,
                    width_px: g.advance_px,
                    ratio_percent: 100,
                    spacing_percent: 0,
                    decorations: Box::new(TextDecorations::default()),
                    source_id: None,
                    editor_only: false,
                });
            }
            out.push(PaintCommand::Restore);
        }
        CellWritingOrientation::Tategaki { .. } | CellWritingOrientation::Horizontal => {
            for g in &layout.glyphs {
                let mut deco = TextDecorations::default();
                if g.rotated_90_cw {
                    deco.rotated = Some(RotatedText {
                        angle_deg: 90.0,
                        pivot_x: g.x + g.font_size_px * 0.5,
                        pivot_y: g.y - g.font_size_px * 0.35,
                    });
                }
                out.push(PaintCommand::DrawText {
                    x: g.x,
                    y: g.y,
                    text: g.text.clone(),
                    font_family: font_family.to_string(),
                    font_resource_id: None,
                    font_size_px: g.font_size_px,
                    bold,
                    italic: false,
                    color,
                    width_px: g.advance_px,
                    ratio_percent: 100,
                    spacing_percent: 0,
                    decorations: Box::new(deco),
                    source_id: None,
                    editor_only: false,
                });
            }
        }
    }
}

/// Converge table row heights to a stable fixed point when cells contain `tategaki` vertical
/// text, `90°`/`270°` rotated columns, and/or floating objects (`Square`/`Tight`/`TopAndBottom`).
///
/// Uses monotone non-decreasing relaxation so fixed-point convergence is guaranteed finite
/// and oscillation-free even under coupled `row_span` + float exclusion constraints.
pub fn converge_table_row_heights_with_floats(
    grid: &TableGrid,
    col_widths: &[f64],
    cell_inputs: &[VerticalCellInput],
    cell_spacing: f64,
    distribution: RowHeightDistribution,
    config: ConvergenceConfig,
) -> RowHeightConvergenceResult {
    let nrows = grid.row_count.max(1);
    let cs = cell_spacing.max(0.0);
    let max_iter = config.max_iterations.max(1);
    let eps = config.epsilon_px.max(1e-6);

    let mut row_heights = vec![0.0_f64; nrows];
    // Seed initial row heights from single-row declared heights.
    for cell in &grid.cells {
        if cell.row_span == 1 && cell.origin_row < nrows {
            row_heights[cell.origin_row] =
                row_heights[cell.origin_row].max(cell.declared_height.max(0.0));
        }
    }

    let mut cell_required_heights = vec![0.0_f64; grid.cells.len()];
    let mut converged = false;
    let mut iterations = 0usize;
    let mut max_final_delta = 0.0_f64;

    let mut spanned_indices: Vec<usize> = grid
        .cells
        .iter()
        .enumerate()
        .filter(|(_, c)| c.row_span > 1)
        .map(|(i, _)| i)
        .collect();
    spanned_indices.sort_by_key(|&i| {
        let c = &grid.cells[i];
        (c.row_span, c.origin_row, c.origin_col)
    });

    for iter in 0..max_iter {
        iterations = iter + 1;
        let prev = row_heights.clone();

        // 1. Evaluate every cell's required outer height given its physical width & current spanned height.
        for (idx, cell) in grid.cells.iter().enumerate() {
            let c0 = cell.origin_col;
            let c1 = cell.end_col().min(col_widths.len());
            let w = if c0 < c1 {
                let s: f64 = col_widths[c0..c1].iter().sum();
                s + 2.0 * cs * ((c1 - c0).saturating_sub(1) as f64)
            } else {
                cell.declared_width.max(20.0)
            };

            let r0 = cell.origin_row;
            let r1 = cell.end_row().min(nrows);
            let cur_h = if r0 < r1 {
                let s: f64 = row_heights[r0..r1].iter().sum();
                s + 2.0 * cs * ((r1 - r0).saturating_sub(1) as f64)
            } else {
                cell.declared_height.max(0.0)
            };

            let req_h = if let Some(input) = cell_inputs.get(cell.cell_index) {
                let layout = layout_vertical_cell(
                    RectPx {
                        x: 0.0,
                        y: 0.0,
                        width: w,
                        height: cur_h.max(cell.declared_height.max(0.0)),
                    },
                    cell.padding,
                    &input.text,
                    input.orientation,
                    input.font_size_px,
                    input.line_height_ratio,
                    cell.vertical_align,
                    &input.floats,
                );
                cell.declared_height.max(layout.required_height_px).max(0.0)
            } else {
                cell.declared_height.max(0.0)
            };

            cell_required_heights[idx] = req_h;
        }

        // 2. Single-row constraints (monotone update).
        for (idx, cell) in grid.cells.iter().enumerate() {
            if cell.row_span == 1 && cell.origin_row < nrows {
                row_heights[cell.origin_row] =
                    row_heights[cell.origin_row].max(cell_required_heights[idx]);
            }
        }

        // 3. Multi-row `row_span` deficit distribution.
        for &idx in &spanned_indices {
            let cell = &grid.cells[idx];
            let start = cell.origin_row;
            let end = cell.end_row().min(nrows);
            if start >= end {
                continue;
            }
            let span_n = end - start;
            let internal_spacing = 2.0 * cs * (span_n.saturating_sub(1) as f64);
            let cur_sum: f64 = row_heights[start..end].iter().sum();
            let cur_total = cur_sum + internal_spacing;
            let req = cell_required_heights[idx];

            if req > cur_total + LAYOUT_EPS {
                let deficit = req - cur_total;
                match distribution {
                    RowHeightDistribution::LastSpannedRow => {
                        row_heights[end - 1] += deficit;
                    }
                    RowHeightDistribution::Proportional => {
                        if cur_sum > LAYOUT_EPS {
                            for h in &mut row_heights[start..end] {
                                *h += deficit * (*h / cur_sum);
                            }
                        } else {
                            let share = deficit / (span_n as f64);
                            for h in &mut row_heights[start..end] {
                                *h += share;
                            }
                        }
                    }
                }
            }
        }

        // 4. Check convergence delta.
        let mut max_delta = 0.0_f64;
        for (a, b) in prev.iter().zip(row_heights.iter()) {
            max_delta = max_delta.max((b - a).abs());
        }
        max_final_delta = max_delta;
        if max_delta <= eps {
            converged = true;
            break;
        }
    }

    RowHeightConvergenceResult {
        row_heights,
        cell_required_heights,
        iterations,
        converged,
        max_final_delta,
    }
}

/// Expose the affine transform helper for rotated vertical cells (`90°`/`270°`).
pub fn rotated_cell_transform(
    cell_rect: RectPx,
    padding: CellPadding,
    orientation: CellWritingOrientation,
) -> Transform2D {
    compute_cell_text_box(cell_rect, padding, orientation.cell_rotation()).rotation_transform
}
