//! CJK / Korean Vertical Typesetting (`세로쓰기` / `Tategaki`) & Synthetic Font Metrics Engine (Wave 18).
//!
//! Modular architecture:
//! - [`uax50_orient`]: Pure-Rust UAX #50 Vertical Orientation Property (`U`, `R`, `Tu`, `Tr`) via
//!   bit-packed 2-bit-per-codepoint compact slabs for BMP + CJK Ext B–I ranges, plus OpenType
//!   `vert`/`vrt2` glyph substitution mappings and vertical yakumono kinsoku helpers.
//! - [`tate_chu_yoko`]: Tate-Chu-Yoko (`가로 중 세로`) 1–4 digit & short-Latin compositor with
//!   `0.5×`–`1.0×` horizontal compression and vertical optical centering, plus two-column vertical
//!   Warichu (`할주`) and Bouten (`방점`) emphasis rail placement.
//! - [`jamo_compose`]: Canonical Hangul NFC precomposition fast-path (`SBase`/`LBase`/`VBase`/`TBase`)
//!   and Old Hangul (`옛한글`) L+V+T optical anchor-box fallback composer when fonts lack
//!   `ccmp`/`ljmo`/`vjmo`/`tjmo` GSUB lookups.
//! - [`synthetic_metrics`]: Synthetic bold (multi-pass emboldening + advance widening), synthetic
//!   italic/oblique (`tan(12°)`–`tan(15°)` shear matrix + right overhang bbox expansion),
//!   Hancom `char_ratio` (장평 `50%`–`200%`) / `char_spacing` (자간 `-50%..+50%`), and
//!   horizontal/vertical underline, strikethrough, overline, and double-wave stroke geometry.

pub mod jamo_compose;
pub mod synthetic_metrics;
pub mod tate_chu_yoko;
pub mod uax50_orient;

#[cfg(test)]
mod tests;

pub use jamo_compose::{
    BANGJEOM_DOUBLE_DOT, BANGJEOM_SINGLE_DOT, BangjeomAnchor, BangjeomFlank, ClusterRenderStrategy,
    ComposedHangulCluster, FontGsubCapabilities, HANGUL_CHOSEONG_FILLER, HANGUL_JUNGSEONG_ARAEA,
    HANGUL_JUNGSEONG_FILLER, HangulBoxPattern, JamoComponentBox, JamoRole, L_BASE, L_COUNT,
    N_COUNT, NormalizedBox, OpticalAnchor, S_BASE, S_COUNT, T_BASE, T_COUNT, V_BASE, V_COUNT,
    VowelGeometryClass, attach_modern_t_to_lv, classify_jamo_role, classify_vowel_geometry,
    compat_jamo_to_choseong, compat_jamo_to_jungseong, compose_modern_lv, compose_modern_lvt,
    compute_bangjeom_anchor, compute_old_hangul_anchor_boxes, contains_old_hangul_jamo,
    decompose_modern_syllable, is_any_choseong, is_any_jongseong, is_any_jungseong,
    is_bangjeom_tone, is_modern_l, is_modern_t, is_modern_v, is_precomposed_syllable,
    nfc_compose_hangul_str, nfd_decompose_hangul_str, segment_and_compose_jamo_clusters,
};
pub use synthetic_metrics::{
    AffineMatrix2D, CHAR_RATIO_DEFAULT_PERCENT, CHAR_RATIO_MAX_PERCENT, CHAR_RATIO_MIN_PERCENT,
    CHAR_SPACING_MAX_PERCENT, CHAR_SPACING_MIN_PERCENT, CharMetricsTransform, DecorationLayoutMode,
    DecorationLineKind, DecorationStrokePlan, DecorationStrokeStyle, OBLIQUE_DEFAULT_ANGLE_DEG,
    OBLIQUE_MAX_ANGLE_DEG, OBLIQUE_MIN_ANGLE_DEG, RunStrokeBounds, StrokeLineSegment,
    SyntheticBoldPassMode, SyntheticBoldSpec, SyntheticBoldWeight, SyntheticObliqueSpec,
    TransformedGlyphMetrics, VerticalRatioAxis, WaveStrokeRail, compute_decoration_stroke_plan,
    compute_synthetic_bold, generate_wave_rail,
};
pub use tate_chu_yoko::{
    BoutenConfig, BoutenGlyphCell, BoutenPlacement, BoutenRailSide, BoutenSkipPolicy, BoutenStyle,
    TCY_DEFAULT_MAX_DIGITS, TCY_HARD_MAX_DIGITS, TCY_MAX_SCALE_X, TCY_MIN_SCALE_X, TcyCandidate,
    TcyCluster, TcyComposeConfig, TcyDetectionPolicy, TcyGlyphPlacement, TcyKind,
    VerticalWarichuAlign, VerticalWarichuColumnOrder, VerticalWarichuConfig, VerticalWarichuGlyph,
    VerticalWarichuLayout, VerticalWarichuSubColumn, compose_tcy_cluster,
    compute_bouten_placements, detect_and_compose_tcy, detect_tcy_candidates,
    find_balanced_vertical_warichu_split, layout_vertical_warichu,
    split_vertical_warichu_across_columns,
};
pub use uax50_orient::{
    BMP_CUSTOM_SLABS, BMP_PAGE_INDEX, OrientationRun, OrientationRunBucket, OrientationSummary,
    ResolvedVerticalGlyph, SLAB_BYTES, SLAB_CODEPOINTS, TextOrientationPolicy,
    UAX50_TABLE_FOOTPRINT_BYTES, VERT_SUBSTITUTION_TABLE, VertFeatureTag, VertFontSupport,
    VertSubstitutionEntry, VertSubstitutionKind, VerticalOrientation, VerticalPunctuationClass,
    classify_vertical_punctuation, is_cjk_ideograph, is_hangul_char, is_small_kana,
    is_vertical_line_end_prohibited, is_vertical_line_start_prohibited,
    lookup_supplementary_orientation, lookup_vert_substitution, pack_slab_entry,
    resolve_vertical_glyph, segment_orientation_runs, summarize_orientations, unpack_slab_entry,
    vertical_orientation, vertical_orientation_u32, vertical_presentation_form,
    vertical_yakumono_pair_squeeze_em,
};

use crate::model::{CharShape, ScriptGroup, UnderlineKind, VerticalTextMode};
use crate::paint::{PaintColor, PaintCommand, RotatedText, TextDecorations};
use crate::renderer::font_env::FontCategory;
use crate::renderer::font_metrics::measure_glyph_advance_for_category_px;
use crate::units::RectPx;

// ============================================================================
// Core Writing Direction & Layout Configuration
// ============================================================================

/// Primary block/inline writing direction supported by [`VerticalTypesetter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WritingDirection {
    /// Horizontal left-to-right lines progressing top-to-bottom (`가로쓰기`).
    #[default]
    HorizontalLrTb,
    /// Vertical top-to-bottom columns progressing right-to-left (`세로쓰기` / traditional `Tategaki`).
    VerticalRlTb,
    /// Vertical top-to-bottom columns progressing left-to-right (Mongolian / modern LR vertical).
    VerticalLrTb,
}

impl WritingDirection {
    /// Returns `true` for either vertical writing direction (`VerticalRlTb` or `VerticalLrTb`).
    #[inline]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::VerticalRlTb | Self::VerticalLrTb)
    }

    /// Sign of horizontal column progression (`-1.0` for RL-TB, `+1.0` for LR-TB, `0.0` horizontal).
    #[inline]
    pub const fn column_advance_sign(self) -> f64 {
        match self {
            Self::HorizontalLrTb => 0.0,
            Self::VerticalRlTb => -1.0,
            Self::VerticalLrTb => 1.0,
        }
    }

    /// Convert Hancom's [`VerticalTextMode`] into a [`WritingDirection`].
    #[inline]
    pub const fn from_vertical_text_mode(mode: VerticalTextMode) -> Self {
        match mode {
            VerticalTextMode::Horizontal => Self::HorizontalLrTb,
            VerticalTextMode::VerticalRotateLatin | VerticalTextMode::VerticalUprightLatin => {
                Self::VerticalRlTb
            }
        }
    }

    /// Default Bouten emphasis rail side for this writing direction.
    #[inline]
    pub const fn default_bouten_rail(self) -> BoutenRailSide {
        match self {
            Self::HorizontalLrTb => BoutenRailSide::Top,
            Self::VerticalRlTb => BoutenRailSide::Right,
            Self::VerticalLrTb => BoutenRailSide::Left,
        }
    }

    /// Default Warichu sub-column reading order for this writing direction.
    #[inline]
    pub const fn default_warichu_order(self) -> VerticalWarichuColumnOrder {
        match self {
            Self::HorizontalLrTb | Self::VerticalRlTb => VerticalWarichuColumnOrder::RightThenLeft,
            Self::VerticalLrTb => VerticalWarichuColumnOrder::LeftThenRight,
        }
    }

    /// Convert to [`DecorationLayoutMode`] for underline/strikethrough/overline placement.
    #[inline]
    pub const fn to_decoration_mode(self) -> DecorationLayoutMode {
        match self {
            Self::HorizontalLrTb => DecorationLayoutMode::HorizontalLrTb,
            Self::VerticalRlTb => DecorationLayoutMode::VerticalRlTb,
            Self::VerticalLrTb => DecorationLayoutMode::VerticalLrTb,
        }
    }
}

/// Complete configuration for [`VerticalTypesetter`].
#[derive(Debug, Clone, PartialEq)]
pub struct VerticalTypesetterConfig {
    pub direction: WritingDirection,
    /// Bounding box of the text frame in CSS px.
    pub box_rect: RectPx,
    /// Base font size in CSS px.
    pub font_size_px: f64,
    /// Line/column pitch multiplier relative to `font_size_px` (typically `1.5..=1.8`).
    pub line_pitch_ratio: f64,
    pub text_orientation: TextOrientationPolicy,
    pub vert_font_support: VertFontSupport,
    pub tcy_policy: TcyDetectionPolicy,
    pub gsub_caps: FontGsubCapabilities,
    pub metrics_transform: CharMetricsTransform,
    pub synthetic_bold: Option<SyntheticBoldSpec>,
    pub synthetic_oblique: Option<SyntheticObliqueSpec>,
    pub bouten_config: Option<BoutenConfig>,
    pub underline: DecorationStrokeStyle,
    pub strikethrough: DecorationStrokeStyle,
    pub overline: DecorationStrokeStyle,
    pub enable_kinsoku: bool,
    pub enable_yakumono_squeeze: bool,
    pub justify_columns: bool,
    pub font_category: FontCategory,
    pub bold: bool,
    pub italic: bool,
}

impl VerticalTypesetterConfig {
    /// Standard Korean/CJK traditional vertical (`VerticalRlTb`) typesetting preset.
    pub fn vertical_rl_tb(box_rect: RectPx, font_size_px: f64) -> Self {
        Self {
            direction: WritingDirection::VerticalRlTb,
            box_rect,
            font_size_px: font_size_px.max(1.0),
            line_pitch_ratio: 1.6,
            text_orientation: TextOrientationPolicy::Mixed,
            vert_font_support: VertFontSupport::VertFormsAvailable,
            tcy_policy: TcyDetectionPolicy::hancom_digits_2(),
            gsub_caps: FontGsubCapabilities::none(),
            metrics_transform: CharMetricsTransform::identity(),
            synthetic_bold: None,
            synthetic_oblique: None,
            bouten_config: None,
            underline: DecorationStrokeStyle::None,
            strikethrough: DecorationStrokeStyle::None,
            overline: DecorationStrokeStyle::None,
            enable_kinsoku: true,
            enable_yakumono_squeeze: true,
            justify_columns: false,
            font_category: FontCategory::CjkSerif,
            bold: false,
            italic: false,
        }
    }

    /// Left-to-right vertical (`VerticalLrTb`) typesetting preset.
    pub fn vertical_lr_tb(box_rect: RectPx, font_size_px: f64) -> Self {
        Self {
            direction: WritingDirection::VerticalLrTb,
            ..Self::vertical_rl_tb(box_rect, font_size_px)
        }
    }

    /// Horizontal (`HorizontalLrTb`) typesetting preset sharing the same metrics & decoration stack.
    pub fn horizontal(box_rect: RectPx, font_size_px: f64) -> Self {
        Self {
            direction: WritingDirection::HorizontalLrTb,
            tcy_policy: TcyDetectionPolicy::disabled(),
            ..Self::vertical_rl_tb(box_rect, font_size_px)
        }
    }

    /// Populate metrics transform, synthetic bold/oblique, Bouten, and decoration strokes from a
    /// Hancom [`CharShape`] for `script`.
    pub fn apply_char_shape(&mut self, cs: &CharShape, script: ScriptGroup) {
        let base_fs = cs.base_size.to_px().max(1.0);
        self.font_size_px = base_fs;
        self.metrics_transform = CharMetricsTransform::from_char_shape(cs, script);
        let eff_fs = base_fs * self.metrics_transform.rel_size_factor();
        let is_vert = self.direction.is_vertical();

        self.bold = cs.bold;
        self.italic = cs.italic;
        self.synthetic_bold = if cs.bold {
            Some(compute_synthetic_bold(
                eff_fs,
                SyntheticBoldWeight::Standard,
                SyntheticBoldPassMode::ThreePassTriangular,
                is_vert,
            ))
        } else {
            None
        };
        self.synthetic_oblique = if cs.italic {
            Some(SyntheticObliqueSpec::standard_for_font_size(
                eff_fs, is_vert,
            ))
        } else {
            None
        };

        self.bouten_config = BoutenStyle::from_sym_mark(cs.sym_mark).map(|style| BoutenConfig {
            style,
            rail_side: self.direction.default_bouten_rail(),
            mark_size_ratio: 0.32,
            rail_gap_ratio: 0.12,
            ruby_clearance_px: 0.0,
            skip_policy: BoutenSkipPolicy::klreq_standard(),
        });

        self.underline = match cs.underline {
            UnderlineKind::None => DecorationStrokeStyle::None,
            UnderlineKind::Bottom | UnderlineKind::Center => {
                let mapped = DecorationStrokeStyle::from(cs.underline_shape);
                if mapped == DecorationStrokeStyle::None {
                    DecorationStrokeStyle::Solid
                } else {
                    mapped
                }
            }
            UnderlineKind::Top => DecorationStrokeStyle::None,
        };
        self.overline = if cs.underline == UnderlineKind::Top {
            let mapped = DecorationStrokeStyle::from(cs.overline_shape);
            if mapped == DecorationStrokeStyle::None {
                DecorationStrokeStyle::Solid
            } else {
                mapped
            }
        } else {
            DecorationStrokeStyle::from(cs.overline_shape)
        };
        self.strikethrough = if cs.strikeout {
            let mapped = DecorationStrokeStyle::from(cs.strikeout_shape);
            if mapped == DecorationStrokeStyle::None {
                DecorationStrokeStyle::Solid
            } else {
                mapped
            }
        } else {
            DecorationStrokeStyle::None
        };
    }

    /// Effective column/line pitch in pixels.
    #[inline]
    pub fn pitch_px(&self) -> f64 {
        let eff_fs = self.font_size_px.max(1.0) * self.metrics_transform.rel_size_factor();
        (eff_fs * self.line_pitch_ratio.max(1.05)).max(eff_fs + 1.0)
    }
}

/// Input span stream fed into [`VerticalTypesetter::layout_spans`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerticalInputSpan<'a> {
    /// Regular text (undergoes UAX #50 orientation, auto-TCY, and Old Hangul Jamo composition).
    Text(&'a str),
    /// Explicit Tate-Chu-Yoko horizontal-in-vertical span.
    TateChuYoko(&'a str),
    /// Inline dual-column vertical Warichu (`할주`) commentary span.
    Warichu(&'a str),
}

// ============================================================================
// Output Layout Data Structures
// ============================================================================

/// A single positioned glyph inside a [`VerticalRun`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionedVerticalGlyph {
    pub char_index: usize,
    pub source_char: char,
    pub display_char: char,
    /// Concrete draw origin X (px).
    pub x: f64,
    /// Concrete draw baseline/origin Y (px).
    pub y: f64,
    /// Center X of the glyph's em-cell (px).
    pub cell_center_x: f64,
    /// Center Y of the glyph's em-cell (px).
    pub cell_center_y: f64,
    pub width_px: f64,
    pub height_px: f64,
    pub inline_advance_px: f64,
    pub rotation_deg: f64,
    pub optical_dx_px: f64,
    pub optical_dy_px: f64,
    pub orientation: VerticalOrientation,
    pub scale_x: f64,
    pub scale_y: f64,
}

/// Semantic kind of a [`VerticalRun`].
#[derive(Debug, Clone, PartialEq)]
pub enum VerticalRunKind {
    /// Upright CJK, Hangul, Kana, or substituted `vert` punctuation glyphs (`0°`).
    Upright,
    /// Sideways Latin/numeric/symbol run rotated 90° clockwise.
    RotatedSideways,
    /// Pre-rotated `vrt2` sideways run (`0°` paint transform).
    Vrt2Sideways,
    /// Composed horizontal-in-vertical (`가로 중 세로`) cluster.
    TateChuYoko(TcyCluster),
    /// Dual-column vertical Warichu (`할주`) annotation.
    Warichu(VerticalWarichuLayout),
    /// Non-NFC Old Hangul (`옛한글`) syllable rendered via fallback L+V+T optical anchor boxes.
    OldHangulFallback(ComposedHangulCluster),
    /// Whitespace advance run.
    Whitespace,
}

/// Coherent typographic run placed inside a [`VerticalLine`].
#[derive(Debug, Clone, PartialEq)]
pub struct VerticalRun {
    pub run_id: usize,
    pub line_index: usize,
    pub logical_char_start: usize,
    pub logical_char_end: usize,
    pub kind: VerticalRunKind,
    pub source_text: String,
    pub display_text: String,
    /// Primary visual origin X (px).
    pub origin_x: f64,
    /// Primary visual origin Y (px).
    pub origin_y: f64,
    /// Advance consumed along the inline axis (vertical height in vertical mode, width in horizontal).
    pub inline_advance_px: f64,
    /// Extent perpendicular to the inline axis (column width in vertical mode, em height in horizontal).
    pub cross_extent_px: f64,
    pub rotation_deg: f64,
    pub font_size_px: f64,
    pub metrics_transform: CharMetricsTransform,
    pub synthetic_bold: Option<SyntheticBoldSpec>,
    pub synthetic_oblique: Option<SyntheticObliqueSpec>,
    pub glyphs: Vec<PositionedVerticalGlyph>,
    pub bouten: Vec<BoutenPlacement>,
    pub decorations: Vec<DecorationStrokePlan>,
}

impl VerticalRun {
    /// Compute the visual ink bounding box of this run, expanded by synthetic bold and oblique overhangs.
    pub fn ink_bounds(&self, direction: WritingDirection) -> RectPx {
        let base = if direction.is_vertical() {
            RectPx {
                x: self.origin_x - self.cross_extent_px * 0.5,
                y: self.origin_y,
                width: self.cross_extent_px,
                height: self.inline_advance_px,
            }
        } else {
            RectPx {
                x: self.origin_x,
                y: self.origin_y - self.cross_extent_px * 0.85,
                width: self.inline_advance_px,
                height: self.cross_extent_px,
            }
        };

        let after_bold = match &self.synthetic_bold {
            Some(b) => b.expand_bbox(base),
            None => base,
        };
        match &self.synthetic_oblique {
            Some(o) => o.expand_run_bbox(after_bold),
            None => after_bold,
        }
    }
}

/// A single vertical column (in `VerticalRlTb` / `VerticalLrTb`) or horizontal line (`HorizontalLrTb`).
#[derive(Debug, Clone, PartialEq)]
pub struct VerticalLine {
    pub line_index: usize,
    pub direction: WritingDirection,
    /// Column centerline X (vertical modes) or line baseline Y (horizontal mode).
    pub axis_coord_px: f64,
    /// Inline starting coordinate (`box_rect.y` in vertical modes, `box_rect.x` in horizontal).
    pub start_inline_px: f64,
    /// Inline length consumed by all runs in this column/line (px).
    pub used_inline_px: f64,
    /// Maximum inline budget available in this column/line (px).
    pub available_inline_px: f64,
    /// Pitch to the next column/line (px).
    pub pitch_px: f64,
    pub font_size_px: f64,
    /// `true` if ended by an explicit newline (`\n`).
    pub hard_break: bool,
    /// Total justification slack distributed across inter-run/inter-glyph gaps (px).
    pub justified_extra_px: f64,
    pub runs: Vec<VerticalRun>,
}

impl VerticalLine {
    /// Total count of positioned glyphs across all runs on this line/column.
    pub fn glyph_count(&self) -> usize {
        self.runs.iter().map(|r| r.glyphs.len()).sum()
    }

    /// Logical character index range `(start, end)` covered by this line/column, if non-empty.
    pub fn logical_char_range(&self) -> Option<(usize, usize)> {
        let first = self.runs.first()?;
        let last = self.runs.last()?;
        Some((first.logical_char_start, last.logical_char_end))
    }

    /// Axis-aligned bounding rectangle of this column or line.
    pub fn bounds(&self) -> RectPx {
        if self.direction.is_vertical() {
            RectPx {
                x: self.axis_coord_px - self.pitch_px * 0.5,
                y: self.start_inline_px,
                width: self.pitch_px,
                height: self.used_inline_px.max(self.font_size_px),
            }
        } else {
            RectPx {
                x: self.start_inline_px,
                y: self.axis_coord_px - self.font_size_px * 0.85,
                width: self.used_inline_px,
                height: self.pitch_px,
            }
        }
    }
}

/// Aggregate layout statistics for a [`VerticalBlockLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VerticalLayoutStats {
    pub line_count: usize,
    pub run_count: usize,
    pub glyph_count: usize,
    pub tcy_cluster_count: usize,
    pub warichu_count: usize,
    pub old_hangul_fallback_count: usize,
    pub rotated_run_count: usize,
    pub bouten_mark_count: usize,
}

/// 2D hit-test result mapping a pointer coordinate `(x, y)` back to a logical character and glyph.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VerticalHitResult {
    pub line_index: usize,
    pub run_index: usize,
    pub logical_char_index: usize,
    pub distance_px: f64,
}

/// Complete block-level layout produced by [`VerticalTypesetter`].
#[derive(Debug, Clone, PartialEq)]
pub struct VerticalBlockLayout {
    pub direction: WritingDirection,
    pub box_rect: RectPx,
    pub lines: Vec<VerticalLine>,
    pub column_pitch_px: f64,
    /// Total extent along the block-progression axis (width across columns in vertical, height in horizontal).
    pub total_block_extent_px: f64,
    /// Maximum extent along the inline axis across all columns/lines.
    pub max_inline_extent_px: f64,
    /// `true` if columns/lines extended beyond `box_rect`'s block dimension.
    pub overflowed: bool,
    pub stats: VerticalLayoutStats,
}

impl VerticalBlockLayout {
    /// Perform 2D hit-testing to locate the nearest column/line and logical character to `(x, y)`.
    pub fn hit_test(&self, x: f64, y: f64) -> Option<VerticalHitResult> {
        if self.lines.is_empty() {
            return None;
        }

        // 1. Find the closest column/line along the block-progression axis.
        let mut best_line_idx = 0usize;
        let mut best_block_dist = f64::INFINITY;
        for (idx, line) in self.lines.iter().enumerate() {
            let block_dist = if self.direction.is_vertical() {
                (x - line.axis_coord_px).abs()
            } else {
                (y - (line.axis_coord_px - line.font_size_px * 0.35)).abs()
            };
            if block_dist < best_block_dist {
                best_block_dist = block_dist;
                best_line_idx = idx;
            }
        }

        let line = &self.lines[best_line_idx];
        let mut best_run_idx = 0usize;
        let mut best_char_idx = 0usize;
        let mut best_dist = f64::INFINITY;

        for (r_idx, run) in line.runs.iter().enumerate() {
            if run.glyphs.is_empty() {
                let d = ((x - run.origin_x).powi(2) + (y - run.origin_y).powi(2)).sqrt();
                if d < best_dist {
                    best_dist = d;
                    best_run_idx = r_idx;
                    best_char_idx = run.logical_char_start;
                }
            } else {
                for g in &run.glyphs {
                    let d = ((x - g.cell_center_x).powi(2) + (y - g.cell_center_y).powi(2)).sqrt();
                    if d < best_dist {
                        best_dist = d;
                        best_run_idx = r_idx;
                        best_char_idx = g.char_index;
                    }
                }
            }
        }

        if best_dist.is_finite() {
            Some(VerticalHitResult {
                line_index: best_line_idx,
                run_index: best_run_idx,
                logical_char_index: best_char_idx,
                distance_px: best_dist,
            })
        } else {
            None
        }
    }

    /// Compute the tight union ink bounding box across every run in this block layout.
    pub fn ink_bounding_box(&self) -> RectPx {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        for line in &self.lines {
            for run in &line.runs {
                let b = run.ink_bounds(self.direction);
                min_x = min_x.min(b.x);
                min_y = min_y.min(b.y);
                max_x = max_x.max(b.x + b.width);
                max_y = max_y.max(b.y + b.height);
            }
        }

        if !min_x.is_finite() {
            return RectPx {
                x: self.box_rect.x,
                y: self.box_rect.y,
                width: 0.0,
                height: 0.0,
            };
        }

        RectPx {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).max(0.0),
            height: (max_y - min_y).max(0.0),
        }
    }

    /// Emit backend-agnostic [`PaintCommand`]s for all runs, TCY clusters, Warichu sub-columns,
    /// Old Hangul fallback boxes, Bouten marks, and decoration strokes in this layout.
    pub fn emit_paint_commands(
        &self,
        font_family: &str,
        color: PaintColor,
        bold: bool,
        italic: bool,
    ) -> Vec<PaintCommand> {
        let mut cmds = Vec::new();

        for line in &self.lines {
            for run in &line.runs {
                // 1. Decorations (underline / strikethrough / overline / wave / double-wave)
                for dec_plan in &run.decorations {
                    cmds.extend(dec_plan.to_paint_commands(color));
                }

                // 2. Primary run text / specialized composite rendering
                match &run.kind {
                    VerticalRunKind::Whitespace => {}
                    VerticalRunKind::TateChuYoko(tcy) => {
                        let ratio_pct = (tcy.scale_x * 100.0).round().clamp(50.0, 100.0) as u16;
                        cmds.push(PaintCommand::DrawText {
                            x: run.origin_x + tcy.rel_left_x,
                            y: run.origin_y + tcy.baseline_y_offset_px,
                            text: tcy.text.clone(),
                            font_family: font_family.to_string(),
                            font_resource_id: None,
                            font_size_px: tcy.effective_font_size_px,
                            bold,
                            italic,
                            color,
                            width_px: tcy.compressed_width_px,
                            ratio_percent: ratio_pct,
                            spacing_percent: 0,
                            decorations: Box::new(TextDecorations::default()),
                            source_id: None,
                            editor_only: false,
                        });
                    }
                    VerticalRunKind::Warichu(warichu) => {
                        let emit_wglyph =
                            |cmds: &mut Vec<PaintCommand>, wg: &VerticalWarichuGlyph| {
                                let mut dec = TextDecorations::default();
                                let gx = run.origin_x + wg.rel_center_x;
                                let gy = run.origin_y + wg.rel_top_y + wg.font_size_px * 0.85;
                                if wg.rotation_deg.abs() > 1e-6 {
                                    dec.rotated = Some(RotatedText {
                                        angle_deg: wg.rotation_deg,
                                        pivot_x: gx,
                                        pivot_y: run.origin_y + wg.rel_top_y,
                                    });
                                }
                                cmds.push(PaintCommand::DrawText {
                                    x: gx - wg.font_size_px * 0.5,
                                    y: gy,
                                    text: wg.display_char.to_string(),
                                    font_family: font_family.to_string(),
                                    font_resource_id: None,
                                    font_size_px: wg.font_size_px,
                                    bold,
                                    italic,
                                    color,
                                    width_px: wg.font_size_px,
                                    ratio_percent: 100,
                                    spacing_percent: 0,
                                    decorations: Box::new(dec),
                                    source_id: None,
                                    editor_only: false,
                                });
                            };
                        if let Some(ref ob) = warichu.open_bracket {
                            emit_wglyph(&mut cmds, ob);
                        }
                        for wg in &warichu.first_column.glyphs {
                            emit_wglyph(&mut cmds, wg);
                        }
                        for wg in &warichu.second_column.glyphs {
                            emit_wglyph(&mut cmds, wg);
                        }
                        if let Some(ref cb) = warichu.close_bracket {
                            emit_wglyph(&mut cmds, cb);
                        }
                    }
                    VerticalRunKind::OldHangulFallback(cluster) => {
                        let cell_left = run.origin_x - cluster.em_width_px * 0.5;
                        let cell_top = run.origin_y;
                        for comp in &cluster.components {
                            let rect = comp.normalized_box.to_rect_px(
                                cell_left,
                                cell_top,
                                cluster.em_width_px,
                                cluster.em_height_px,
                            );
                            let comp_text: String = comp.chars.iter().collect();
                            cmds.push(PaintCommand::DrawText {
                                x: rect.x,
                                y: cell_top + comp.anchor.baseline_y_em * cluster.em_height_px,
                                text: comp_text,
                                font_family: font_family.to_string(),
                                font_resource_id: None,
                                font_size_px: rect.height.max(1.0),
                                bold,
                                italic,
                                color,
                                width_px: rect.width,
                                ratio_percent: (comp.scale_x * 100.0).round().clamp(50.0, 200.0)
                                    as u16,
                                spacing_percent: 0,
                                decorations: Box::new(TextDecorations::default()),
                                source_id: None,
                                editor_only: false,
                            });
                        }
                        if let Some(b_rect) = cluster.bangjeom_rect_px(cell_left, cell_top)
                            && let Some(bj) = cluster.bangjeom
                        {
                            cmds.push(PaintCommand::DrawText {
                                x: b_rect.x,
                                y: b_rect.y + b_rect.height * 0.85,
                                text: bj.tone_char.to_string(),
                                font_family: font_family.to_string(),
                                font_resource_id: None,
                                font_size_px: b_rect.height.max(2.0),
                                bold: false,
                                italic: false,
                                color,
                                width_px: b_rect.width,
                                ratio_percent: 100,
                                spacing_percent: 0,
                                decorations: Box::new(TextDecorations::default()),
                                source_id: None,
                                editor_only: false,
                            });
                        }
                    }
                    VerticalRunKind::RotatedSideways => {
                        let dec = TextDecorations {
                            rotated: Some(RotatedText {
                                angle_deg: 90.0,
                                pivot_x: run.origin_x,
                                pivot_y: run.origin_y,
                            }),
                            ..TextDecorations::default()
                        };
                        cmds.push(PaintCommand::DrawText {
                            x: run.origin_x,
                            y: run.origin_y,
                            text: run.display_text.clone(),
                            font_family: font_family.to_string(),
                            font_resource_id: None,
                            font_size_px: run.font_size_px,
                            bold,
                            italic,
                            color,
                            width_px: run.inline_advance_px,
                            ratio_percent: run.metrics_transform.ratio_percent,
                            spacing_percent: run.metrics_transform.spacing_percent,
                            decorations: Box::new(dec),
                            source_id: None,
                            editor_only: false,
                        });
                    }
                    VerticalRunKind::Upright | VerticalRunKind::Vrt2Sideways => {
                        for g in &run.glyphs {
                            cmds.push(PaintCommand::DrawText {
                                x: g.x + g.optical_dx_px,
                                y: g.y + g.optical_dy_px,
                                text: g.display_char.to_string(),
                                font_family: font_family.to_string(),
                                font_resource_id: None,
                                font_size_px: run.font_size_px,
                                bold,
                                italic,
                                color,
                                width_px: g.width_px,
                                ratio_percent: run.metrics_transform.ratio_percent,
                                spacing_percent: run.metrics_transform.spacing_percent,
                                decorations: Box::new(TextDecorations::default()),
                                source_id: None,
                                editor_only: false,
                            });
                        }
                    }
                }

                // 3. Bouten emphasis marks along right/left/top/bottom rail
                for bm in &run.bouten {
                    let mut dec = TextDecorations::default();
                    if bm.rotation_deg.abs() > 1e-6 {
                        dec.rotated = Some(RotatedText {
                            angle_deg: bm.rotation_deg,
                            pivot_x: bm.x,
                            pivot_y: bm.y,
                        });
                    }
                    cmds.push(PaintCommand::DrawText {
                        x: bm.x - bm.size_px * 0.5,
                        y: bm.y + bm.size_px * 0.35,
                        text: bm.mark_char.to_string(),
                        font_family: font_family.to_string(),
                        font_resource_id: None,
                        font_size_px: bm.size_px,
                        bold: false,
                        italic: false,
                        color,
                        width_px: bm.size_px,
                        ratio_percent: 100,
                        spacing_percent: 0,
                        decorations: Box::new(dec),
                        source_id: None,
                        editor_only: false,
                    });
                }
            }
        }

        cmds
    }
}

// ============================================================================
// Internal Atomic Stream Builder & VerticalTypesetter Engine
// ============================================================================

/// Atomic layout unit consumed by the column/line breaker.
#[derive(Debug, Clone)]
enum LayoutAtom {
    HardBreak,
    UprightGlyph {
        char_index: usize,
        resolved: ResolvedVerticalGlyph,
        inline_advance_px: f64,
        width_px: f64,
        height_px: f64,
        is_whitespace: bool,
    },
    SidewaysRun {
        char_start: usize,
        char_end: usize,
        source_text: String,
        display_text: String,
        glyphs: Vec<(usize, ResolvedVerticalGlyph, f64)>,
        inline_advance_px: f64,
        is_vrt2: bool,
    },
    Tcy {
        char_start: usize,
        char_end: usize,
        cluster: TcyCluster,
    },
    Warichu {
        char_start: usize,
        char_end: usize,
        layout: VerticalWarichuLayout,
    },
    OldHangul {
        char_start: usize,
        char_end: usize,
        cluster: ComposedHangulCluster,
        inline_advance_px: f64,
    },
}

impl LayoutAtom {
    fn inline_advance_px(&self) -> f64 {
        match self {
            Self::HardBreak => 0.0,
            Self::UprightGlyph {
                inline_advance_px, ..
            }
            | Self::SidewaysRun {
                inline_advance_px, ..
            }
            | Self::OldHangul {
                inline_advance_px, ..
            } => *inline_advance_px,
            Self::Tcy { cluster, .. } => cluster.em_size_px,
            Self::Warichu { layout, .. } => layout.total_vertical_advance_px,
        }
    }

    fn first_char(&self) -> Option<char> {
        match self {
            Self::HardBreak => None,
            Self::UprightGlyph { resolved, .. } => Some(resolved.source),
            Self::SidewaysRun { source_text, .. } => source_text.chars().next(),
            Self::Tcy { cluster, .. } => cluster.text.chars().next(),
            Self::Warichu { layout, .. } => layout.source_text.chars().next(),
            Self::OldHangul { cluster, .. } => cluster.source_text.chars().next(),
        }
    }

    fn last_char(&self) -> Option<char> {
        match self {
            Self::HardBreak => None,
            Self::UprightGlyph { resolved, .. } => Some(resolved.source),
            Self::SidewaysRun { source_text, .. } => source_text.chars().last(),
            Self::Tcy { cluster, .. } => cluster.text.chars().last(),
            Self::Warichu { layout, .. } => layout.source_text.chars().last(),
            Self::OldHangul { cluster, .. } => cluster.source_text.chars().last(),
        }
    }
}

/// Complete CJK/Korean vertical & synthetic-metrics typesetting engine.
#[derive(Debug, Clone)]
pub struct VerticalTypesetter {
    pub config: VerticalTypesetterConfig,
}

impl VerticalTypesetter {
    /// Create a new [`VerticalTypesetter`] with the supplied configuration.
    pub fn new(config: VerticalTypesetterConfig) -> Self {
        Self { config }
    }

    /// Builder helper to override the writing direction.
    pub fn with_direction(mut self, direction: WritingDirection) -> Self {
        self.config.direction = direction;
        self
    }

    /// Lay out a plain text string under the active configuration.
    pub fn layout_text(&self, text: &str) -> VerticalBlockLayout {
        self.layout_spans(&[VerticalInputSpan::Text(text)])
    }

    /// Lay out a string using metrics, synthetic styles, Bouten, and decorations derived
    /// directly from a Hancom [`CharShape`].
    pub fn layout_with_char_shape(
        &self,
        text: &str,
        cs: &CharShape,
        script: ScriptGroup,
    ) -> VerticalBlockLayout {
        let mut cfg = self.config.clone();
        cfg.apply_char_shape(cs, script);
        Self::new(cfg).layout_text(text)
    }

    /// Lay out a mixed sequence of [`VerticalInputSpan`]s (text, explicit TCY, and vertical Warichu).
    pub fn layout_spans(&self, spans: &[VerticalInputSpan<'_>]) -> VerticalBlockLayout {
        let atoms = self.build_atoms(spans);
        let is_vert = self.config.direction.is_vertical();
        let eff_fs = (self.config.font_size_px.max(1.0)
            * self.config.metrics_transform.rel_size_factor())
        .max(1.0);
        let pitch_px = self.config.pitch_px();
        let avail_inline = if is_vert {
            self.config.box_rect.height.max(eff_fs)
        } else {
            self.config.box_rect.width.max(eff_fs)
        };

        // Partition atoms into columns / lines with CJK kinsoku prohibition.
        let broken_lines = self.break_atoms_into_lines(&atoms, avail_inline);

        let mut lines = Vec::with_capacity(broken_lines.len());
        let mut stats = VerticalLayoutStats::default();
        let mut next_run_id = 0usize;
        let mut max_inline_extent_px = 0.0f64;

        for (line_idx, (line_atoms, hard_break)) in broken_lines.into_iter().enumerate() {
            let axis_coord_px = match self.config.direction {
                WritingDirection::VerticalRlTb => {
                    (self.config.box_rect.x + self.config.box_rect.width)
                        - (line_idx as f64) * pitch_px
                        - pitch_px * 0.5
                }
                WritingDirection::VerticalLrTb => {
                    self.config.box_rect.x + (line_idx as f64) * pitch_px + pitch_px * 0.5
                }
                WritingDirection::HorizontalLrTb => {
                    self.config.box_rect.y + (line_idx as f64) * pitch_px + eff_fs * 0.85
                }
            };
            let start_inline_px = if is_vert {
                self.config.box_rect.y
            } else {
                self.config.box_rect.x
            };

            let line = self.materialize_line(
                line_idx,
                &line_atoms,
                axis_coord_px,
                start_inline_px,
                avail_inline,
                hard_break,
                &mut next_run_id,
                &mut stats,
            );
            max_inline_extent_px = max_inline_extent_px.max(line.used_inline_px);
            lines.push(line);
        }

        stats.line_count = lines.len();
        let total_block_extent_px = (lines.len() as f64) * pitch_px;
        let block_limit = if is_vert {
            self.config.box_rect.width
        } else {
            self.config.box_rect.height
        };
        let overflowed = total_block_extent_px > block_limit + 1e-6;

        VerticalBlockLayout {
            direction: self.config.direction,
            box_rect: self.config.box_rect,
            lines,
            column_pitch_px: pitch_px,
            total_block_extent_px,
            max_inline_extent_px,
            overflowed,
            stats,
        }
    }

    /// Tokenize input spans into atomic layout units (UAX #50 runs, auto-TCY, Old Hangul, Warichu).
    fn build_atoms(&self, spans: &[VerticalInputSpan<'_>]) -> Vec<LayoutAtom> {
        let is_vert = self.config.direction.is_vertical();
        let eff_fs = (self.config.font_size_px.max(1.0)
            * self.config.metrics_transform.rel_size_factor())
        .max(1.0);
        let tcy_cfg =
            TcyComposeConfig::standard(eff_fs, self.config.font_category, self.config.bold);
        let warichu_cfg = VerticalWarichuConfig {
            column_order: self.config.direction.default_warichu_order(),
            font_support: self.config.vert_font_support,
            category: self.config.font_category,
            bold: self.config.bold,
            enable_kinsoku: self.config.enable_kinsoku,
            ..VerticalWarichuConfig::standard_rl_tb(eff_fs)
        };

        let mut atoms: Vec<LayoutAtom> = Vec::new();
        let mut char_cursor = 0usize;

        for span in spans {
            match *span {
                VerticalInputSpan::TateChuYoko(tcy_str) => {
                    let clen = tcy_str.chars().count();
                    if clen > 0 {
                        let cluster = compose_tcy_cluster(
                            tcy_str,
                            TcyKind::Explicit,
                            (0, tcy_str.len()),
                            (char_cursor, char_cursor + clen),
                            &tcy_cfg,
                        );
                        atoms.push(LayoutAtom::Tcy {
                            char_start: char_cursor,
                            char_end: char_cursor + clen,
                            cluster,
                        });
                        char_cursor += clen;
                    }
                }
                VerticalInputSpan::Warichu(w_str) => {
                    let clen = w_str.chars().count();
                    if clen > 0 {
                        let layout = layout_vertical_warichu(w_str, &warichu_cfg);
                        atoms.push(LayoutAtom::Warichu {
                            char_start: char_cursor,
                            char_end: char_cursor + clen,
                            layout,
                        });
                        char_cursor += clen;
                    }
                }
                VerticalInputSpan::Text(text) => {
                    self.tokenize_text_span(text, &tcy_cfg, is_vert, &mut char_cursor, &mut atoms);
                }
            }
        }

        // Apply vertical yakumono squeeze between consecutive upright punctuation atoms.
        if is_vert && self.config.enable_yakumono_squeeze && atoms.len() >= 2 {
            for i in 1..atoms.len() {
                if let (Some(prev_ch), Some(next_ch)) =
                    (atoms[i - 1].last_char(), atoms[i].first_char())
                {
                    let squeeze_em = vertical_yakumono_pair_squeeze_em(prev_ch, next_ch);
                    if squeeze_em < 0.0
                        && let LayoutAtom::UprightGlyph {
                            inline_advance_px, ..
                        } = &mut atoms[i - 1]
                    {
                        *inline_advance_px =
                            (*inline_advance_px + squeeze_em * eff_fs).max(eff_fs * 0.45);
                    }
                }
            }
        }

        atoms
    }

    /// Tokenize a `VerticalInputSpan::Text` slice, respecting newlines, auto-TCY, Old Hangul
    /// fallback clusters, and UAX #50 upright vs sideways runs.
    fn tokenize_text_span(
        &self,
        text: &str,
        tcy_cfg: &TcyComposeConfig,
        is_vert: bool,
        char_cursor: &mut usize,
        atoms: &mut Vec<LayoutAtom>,
    ) {
        let base_fs = self.config.font_size_px.max(1.0);
        let eff_fs = (base_fs * self.config.metrics_transform.rel_size_factor()).max(1.0);
        let bold_extra = self
            .config
            .synthetic_bold
            .as_ref()
            .map_or(0.0, |b| b.advance_widening_px);

        let tcy_cands = if is_vert {
            detect_tcy_candidates(text, self.config.tcy_policy)
        } else {
            Vec::new()
        };
        let jamo_clusters = if contains_old_hangul_jamo(text) {
            segment_and_compose_jamo_clusters(text, self.config.gsub_caps, is_vert, eff_fs)
        } else {
            Vec::new()
        };

        let entries: Vec<(usize, char)> = text.char_indices().collect();
        let n = entries.len();
        let mut i = 0usize;

        while i < n {
            let (byte_pos, ch) = entries[i];
            if ch == '\r' {
                i += 1;
                *char_cursor += 1;
                continue;
            }
            if ch == '\n' {
                atoms.push(LayoutAtom::HardBreak);
                i += 1;
                *char_cursor += 1;
                continue;
            }

            // 1. Auto-TCY candidate starting at `i`
            if let Some(cand) = tcy_cands.iter().find(|c| c.char_start == i) {
                let clen = cand.char_end - cand.char_start;
                let cluster = compose_tcy_cluster(
                    &cand.text,
                    cand.kind,
                    (cand.byte_start, cand.byte_end),
                    (*char_cursor, *char_cursor + clen),
                    tcy_cfg,
                );
                atoms.push(LayoutAtom::Tcy {
                    char_start: *char_cursor,
                    char_end: *char_cursor + clen,
                    cluster,
                });
                i = cand.char_end;
                *char_cursor += clen;
                continue;
            }

            // 2. Old Hangul fallback cluster starting at `byte_pos`
            if let Some(jc) = jamo_clusters.iter().find(|c| {
                c.byte_start == byte_pos
                    && c.strategy == ClusterRenderStrategy::FallbackGeometricBoxes
            }) {
                let clen = jc.char_end - jc.char_start;
                let transformed = self
                    .config
                    .metrics_transform
                    .apply_to_glyph(base_fs, base_fs, base_fs, is_vert);
                atoms.push(LayoutAtom::OldHangul {
                    char_start: *char_cursor,
                    char_end: *char_cursor + clen,
                    cluster: jc.clone(),
                    inline_advance_px: transformed.inline_advance_px + bold_extra,
                });
                i = jc.char_end;
                *char_cursor += clen;
                continue;
            }

            // 3. In vertical mode, check if `ch` starts a sideways Latin/symbol run
            if is_vert {
                let resolved = resolve_vertical_glyph(
                    ch,
                    self.config.text_orientation,
                    self.config.vert_font_support,
                );
                let is_sideways = matches!(
                    resolved.kind,
                    VertSubstitutionKind::Rotate90Cw | VertSubstitutionKind::Vrt2PreRotated
                );
                if is_sideways {
                    let is_vrt2 = resolved.kind == VertSubstitutionKind::Vrt2PreRotated;
                    let run_start_i = i;
                    let run_char_start = *char_cursor;
                    let mut source_text = String::new();
                    let mut display_text = String::new();
                    let mut glyphs = Vec::new();
                    let mut total_adv = 0.0;

                    while i < n {
                        let c = entries[i].1;
                        if c == '\n' || c == '\r' {
                            break;
                        }
                        if tcy_cands.iter().any(|cand| cand.char_start == i) {
                            break;
                        }
                        let g_res = resolve_vertical_glyph(
                            c,
                            self.config.text_orientation,
                            self.config.vert_font_support,
                        );
                        let g_sideways = matches!(
                            g_res.kind,
                            VertSubstitutionKind::Rotate90Cw | VertSubstitutionKind::Vrt2PreRotated
                        );
                        let space_bridge = c == ' '
                            && i + 1 < n
                            && matches!(
                                resolve_vertical_glyph(
                                    entries[i + 1].1,
                                    self.config.text_orientation,
                                    self.config.vert_font_support,
                                )
                                .kind,
                                VertSubstitutionKind::Rotate90Cw
                                    | VertSubstitutionKind::Vrt2PreRotated
                            );
                        if !g_sideways && !space_bridge {
                            break;
                        }
                        let nat_w = measure_glyph_advance_for_category_px(
                            c,
                            self.config.font_category,
                            base_fs,
                            self.config.bold,
                        )
                        .max(base_fs * 0.35);
                        let tm = self
                            .config
                            .metrics_transform
                            .apply_to_glyph(base_fs, nat_w, base_fs, false);
                        let adv = tm.inline_advance_px + bold_extra;
                        source_text.push(c);
                        display_text.push(g_res.display_char);
                        glyphs.push((*char_cursor, g_res, adv));
                        total_adv += adv;
                        i += 1;
                        *char_cursor += 1;
                    }

                    if i > run_start_i {
                        atoms.push(LayoutAtom::SidewaysRun {
                            char_start: run_char_start,
                            char_end: *char_cursor,
                            source_text,
                            display_text,
                            glyphs,
                            inline_advance_px: total_adv,
                            is_vrt2,
                        });
                        continue;
                    }
                }

                // Single upright glyph in vertical mode
                let base_w = measure_glyph_advance_for_category_px(
                    resolved.display_char,
                    self.config.font_category,
                    base_fs,
                    self.config.bold,
                )
                .max(base_fs * 0.45);
                let base_h = if ch == ' ' { base_fs * 0.5 } else { base_fs };
                let tm = self
                    .config
                    .metrics_transform
                    .apply_to_glyph(base_fs, base_w, base_h, true);
                atoms.push(LayoutAtom::UprightGlyph {
                    char_index: *char_cursor,
                    resolved,
                    inline_advance_px: tm.inline_advance_px + bold_extra,
                    width_px: tm.glyph_width_px,
                    height_px: tm.glyph_height_px,
                    is_whitespace: ch.is_whitespace(),
                });
                i += 1;
                *char_cursor += 1;
            } else {
                // Horizontal mode: upright glyph advancing left-to-right
                let base_w = measure_glyph_advance_for_category_px(
                    ch,
                    self.config.font_category,
                    base_fs,
                    self.config.bold,
                )
                .max(if ch == ' ' {
                    base_fs * 0.33
                } else {
                    base_fs * 0.45
                });
                let tm = self
                    .config
                    .metrics_transform
                    .apply_to_glyph(base_fs, base_w, base_fs, false);
                let resolved = ResolvedVerticalGlyph {
                    source: ch,
                    display_char: ch,
                    orientation: vertical_orientation(ch),
                    kind: VertSubstitutionKind::Identity,
                    feature_tag: VertFeatureTag::None,
                    rotation_deg: 0.0,
                    optical_dx_em: 0.0,
                    optical_dy_em: 0.0,
                };
                atoms.push(LayoutAtom::UprightGlyph {
                    char_index: *char_cursor,
                    resolved,
                    inline_advance_px: tm.inline_advance_px + bold_extra,
                    width_px: tm.glyph_width_px,
                    height_px: tm.glyph_height_px,
                    is_whitespace: ch.is_whitespace(),
                });
                i += 1;
                *char_cursor += 1;
            }
        }
    }

    /// Break the atom stream into columns/lines respecting `avail_inline` and CJK kinsoku rules.
    fn break_atoms_into_lines(
        &self,
        atoms: &[LayoutAtom],
        avail_inline: f64,
    ) -> Vec<(Vec<LayoutAtom>, bool)> {
        let mut lines: Vec<(Vec<LayoutAtom>, bool)> = Vec::new();
        let mut cur: Vec<LayoutAtom> = Vec::new();
        let mut cur_len = 0.0;

        for atom in atoms {
            if matches!(atom, LayoutAtom::HardBreak) {
                lines.push((std::mem::take(&mut cur), true));
                cur_len = 0.0;
                continue;
            }

            let adv = atom.inline_advance_px();
            let would_overflow = !cur.is_empty() && (cur_len + adv > avail_inline + 1e-6);

            if would_overflow {
                if self.config.enable_kinsoku {
                    // Case A: Next atom is prohibited at column start (e.g., `。`, `、`, `」`):
                    // allow slight hanging tolerance or push previous char to next column.
                    if atom
                        .first_char()
                        .is_some_and(is_vertical_line_start_prohibited)
                    {
                        if cur_len + adv <= avail_inline + self.config.font_size_px * 0.65 {
                            cur.push(atom.clone());
                            lines.push((std::mem::take(&mut cur), false));
                            cur_len = 0.0;
                            continue;
                        } else if cur.len() > 1
                            && let Some(prev) = cur.pop()
                        {
                            let prev_adv = prev.inline_advance_px();
                            lines.push((std::mem::take(&mut cur), false));
                            cur.push(prev);
                            cur.push(atom.clone());
                            cur_len = prev_adv + adv;
                            continue;
                        }
                    }

                    // Case B: Previous last atom is prohibited at column end (e.g., `「`, `（`):
                    // carry it over to start the next column with `atom`.
                    if cur.len() > 1
                        && cur
                            .last()
                            .and_then(LayoutAtom::last_char)
                            .is_some_and(is_vertical_line_end_prohibited)
                        && let Some(opener) = cur.pop()
                    {
                        let opener_adv = opener.inline_advance_px();
                        lines.push((std::mem::take(&mut cur), false));
                        cur.push(opener);
                        cur.push(atom.clone());
                        cur_len = opener_adv + adv;
                        continue;
                    }
                }

                lines.push((std::mem::take(&mut cur), false));
                cur.push(atom.clone());
                cur_len = adv;
            } else {
                cur.push(atom.clone());
                cur_len += adv;
            }
        }

        if !cur.is_empty() || lines.is_empty() {
            lines.push((cur, false));
        }

        lines
    }

    /// Materialize positioned [`VerticalRun`]s, Bouten rails, and decoration strokes for one line/column.
    #[allow(clippy::too_many_arguments)]
    fn materialize_line(
        &self,
        line_index: usize,
        atoms: &[LayoutAtom],
        axis_coord_px: f64,
        start_inline_px: f64,
        avail_inline_px: f64,
        hard_break: bool,
        next_run_id: &mut usize,
        stats: &mut VerticalLayoutStats,
    ) -> VerticalLine {
        let is_vert = self.config.direction.is_vertical();
        let eff_fs = (self.config.font_size_px.max(1.0)
            * self.config.metrics_transform.rel_size_factor())
        .max(1.0);
        let pitch_px = self.config.pitch_px();

        let natural_used: f64 = atoms.iter().map(LayoutAtom::inline_advance_px).sum();
        let justify_slack = if self.config.justify_columns
            && !hard_break
            && atoms.len() > 1
            && avail_inline_px > natural_used + 1e-6
        {
            avail_inline_px - natural_used
        } else {
            0.0
        };
        let extra_per_gap = if atoms.len() > 1 {
            justify_slack / ((atoms.len() - 1) as f64)
        } else {
            0.0
        };

        let mut runs: Vec<VerticalRun> = Vec::new();
        let mut cursor_inline = start_inline_px;
        let mut idx = 0usize;

        while idx < atoms.len() {
            match &atoms[idx] {
                LayoutAtom::HardBreak => {
                    idx += 1;
                }
                LayoutAtom::UprightGlyph { .. } => {
                    let run_start_inline = cursor_inline;
                    let mut source_text = String::new();
                    let mut display_text = String::new();
                    let mut glyphs = Vec::new();
                    let mut bouten_cells = Vec::new();
                    let mut logical_start = usize::MAX;
                    let mut logical_end = 0usize;
                    let mut all_ws = true;

                    while idx < atoms.len()
                        && let LayoutAtom::UprightGlyph {
                            char_index,
                            resolved,
                            inline_advance_px,
                            width_px,
                            height_px,
                            is_whitespace,
                        } = &atoms[idx]
                    {
                        if logical_start == usize::MAX {
                            logical_start = *char_index;
                        }
                        logical_end = *char_index + 1;
                        if !*is_whitespace {
                            all_ws = false;
                        }

                        let opt_dx = resolved.optical_dx_em * eff_fs;
                        let opt_dy = resolved.optical_dy_em * eff_fs;
                        let (gx, gy, cx, cy) = if is_vert {
                            (
                                axis_coord_px - width_px * 0.5,
                                cursor_inline + height_px * 0.85,
                                axis_coord_px,
                                cursor_inline + *inline_advance_px * 0.5,
                            )
                        } else {
                            (
                                cursor_inline,
                                axis_coord_px,
                                cursor_inline + *inline_advance_px * 0.5,
                                axis_coord_px - eff_fs * 0.35,
                            )
                        };

                        glyphs.push(PositionedVerticalGlyph {
                            char_index: *char_index,
                            source_char: resolved.source,
                            display_char: resolved.display_char,
                            x: gx,
                            y: gy,
                            cell_center_x: cx,
                            cell_center_y: cy,
                            width_px: *width_px,
                            height_px: *height_px,
                            inline_advance_px: *inline_advance_px,
                            rotation_deg: resolved.rotation_deg,
                            optical_dx_px: opt_dx,
                            optical_dy_px: opt_dy,
                            orientation: resolved.orientation,
                            scale_x: self.config.metrics_transform.ratio_factor(),
                            scale_y: 1.0,
                        });
                        bouten_cells.push(BoutenGlyphCell {
                            char_index: *char_index,
                            ch: resolved.source,
                            cell_center_x: cx,
                            cell_center_y: cy,
                            cell_width_px: *width_px,
                            cell_height_px: *height_px,
                        });
                        source_text.push(resolved.source);
                        display_text.push(resolved.display_char);

                        cursor_inline += *inline_advance_px;
                        if idx + 1 < atoms.len() {
                            cursor_inline += extra_per_gap;
                        }
                        idx += 1;
                    }

                    let run_adv = (cursor_inline - run_start_inline).max(0.0);
                    let bouten = self.compute_run_bouten(&bouten_cells, eff_fs);
                    let decorations = if all_ws {
                        Vec::new()
                    } else {
                        self.compute_run_decorations(
                            run_start_inline,
                            run_start_inline + run_adv,
                            axis_coord_px,
                            eff_fs,
                        )
                    };
                    let (origin_x, origin_y) = if is_vert {
                        (axis_coord_px, run_start_inline)
                    } else {
                        (run_start_inline, axis_coord_px)
                    };

                    stats.glyph_count += glyphs.len();
                    stats.bouten_mark_count += bouten.len();
                    stats.run_count += 1;

                    let run_id = *next_run_id;
                    *next_run_id += 1;
                    runs.push(VerticalRun {
                        run_id,
                        line_index,
                        logical_char_start: if logical_start == usize::MAX {
                            0
                        } else {
                            logical_start
                        },
                        logical_char_end: logical_end,
                        kind: if all_ws {
                            VerticalRunKind::Whitespace
                        } else {
                            VerticalRunKind::Upright
                        },
                        source_text,
                        display_text,
                        origin_x,
                        origin_y,
                        inline_advance_px: run_adv,
                        cross_extent_px: eff_fs,
                        rotation_deg: 0.0,
                        font_size_px: eff_fs,
                        metrics_transform: self.config.metrics_transform,
                        synthetic_bold: self.config.synthetic_bold.clone(),
                        synthetic_oblique: self.config.synthetic_oblique,
                        glyphs,
                        bouten,
                        decorations,
                    });
                }
                LayoutAtom::SidewaysRun {
                    char_start,
                    char_end,
                    source_text,
                    display_text,
                    glyphs: raw_glyphs,
                    inline_advance_px,
                    is_vrt2,
                } => {
                    let run_start = cursor_inline;
                    let mut pos_glyphs = Vec::with_capacity(raw_glyphs.len());
                    let mut bouten_cells = Vec::with_capacity(raw_glyphs.len());
                    let mut sub_y = run_start;
                    for &(ci, g_res, adv) in raw_glyphs {
                        pos_glyphs.push(PositionedVerticalGlyph {
                            char_index: ci,
                            source_char: g_res.source,
                            display_char: g_res.display_char,
                            x: axis_coord_px,
                            y: sub_y,
                            cell_center_x: axis_coord_px,
                            cell_center_y: sub_y + adv * 0.5,
                            width_px: eff_fs,
                            height_px: adv,
                            inline_advance_px: adv,
                            rotation_deg: if *is_vrt2 { 0.0 } else { 90.0 },
                            optical_dx_px: 0.0,
                            optical_dy_px: 0.0,
                            orientation: g_res.orientation,
                            scale_x: self.config.metrics_transform.ratio_factor(),
                            scale_y: 1.0,
                        });
                        bouten_cells.push(BoutenGlyphCell {
                            char_index: ci,
                            ch: g_res.source,
                            cell_center_x: axis_coord_px,
                            cell_center_y: sub_y + adv * 0.5,
                            cell_width_px: eff_fs,
                            cell_height_px: adv,
                        });
                        sub_y += adv;
                    }
                    let bouten = self.compute_run_bouten(&bouten_cells, eff_fs);
                    let decorations = self.compute_run_decorations(
                        run_start,
                        run_start + *inline_advance_px,
                        axis_coord_px,
                        eff_fs,
                    );

                    stats.glyph_count += pos_glyphs.len();
                    stats.rotated_run_count += 1;
                    stats.bouten_mark_count += bouten.len();
                    stats.run_count += 1;

                    let run_id = *next_run_id;
                    *next_run_id += 1;
                    runs.push(VerticalRun {
                        run_id,
                        line_index,
                        logical_char_start: *char_start,
                        logical_char_end: *char_end,
                        kind: if *is_vrt2 {
                            VerticalRunKind::Vrt2Sideways
                        } else {
                            VerticalRunKind::RotatedSideways
                        },
                        source_text: source_text.clone(),
                        display_text: display_text.clone(),
                        origin_x: axis_coord_px,
                        origin_y: run_start,
                        inline_advance_px: *inline_advance_px,
                        cross_extent_px: eff_fs,
                        rotation_deg: if *is_vrt2 { 0.0 } else { 90.0 },
                        font_size_px: eff_fs,
                        metrics_transform: self.config.metrics_transform,
                        synthetic_bold: self.config.synthetic_bold.clone(),
                        synthetic_oblique: self.config.synthetic_oblique,
                        glyphs: pos_glyphs,
                        bouten,
                        decorations,
                    });

                    cursor_inline += *inline_advance_px;
                    if idx + 1 < atoms.len() {
                        cursor_inline += extra_per_gap;
                    }
                    idx += 1;
                }
                LayoutAtom::Tcy {
                    char_start,
                    char_end,
                    cluster,
                } => {
                    let run_start = cursor_inline;
                    let cell = BoutenGlyphCell {
                        char_index: *char_start,
                        ch: cluster.text.chars().next().unwrap_or('0'),
                        cell_center_x: axis_coord_px,
                        cell_center_y: run_start + cluster.em_size_px * 0.5,
                        cell_width_px: cluster.em_size_px,
                        cell_height_px: cluster.em_size_px,
                    };
                    let bouten = self.compute_run_bouten(&[cell], eff_fs);
                    let decorations = self.compute_run_decorations(
                        run_start,
                        run_start + cluster.em_size_px,
                        axis_coord_px,
                        eff_fs,
                    );

                    let pos_glyphs: Vec<PositionedVerticalGlyph> = cluster
                        .glyphs
                        .iter()
                        .enumerate()
                        .map(|(k, g)| PositionedVerticalGlyph {
                            char_index: *char_start + k,
                            source_char: g.ch,
                            display_char: g.ch,
                            x: axis_coord_px + cluster.rel_left_x + g.rel_x,
                            y: run_start + g.rel_baseline_y,
                            cell_center_x: axis_coord_px
                                + cluster.rel_left_x
                                + g.rel_x
                                + g.compressed_advance_px * 0.5,
                            cell_center_y: run_start + cluster.em_size_px * 0.5,
                            width_px: g.compressed_advance_px,
                            height_px: cluster.em_size_px,
                            inline_advance_px: cluster.em_size_px,
                            rotation_deg: 0.0,
                            optical_dx_px: 0.0,
                            optical_dy_px: cluster.optical_center_shift_px,
                            orientation: VerticalOrientation::U,
                            scale_x: g.scale_x,
                            scale_y: 1.0,
                        })
                        .collect();

                    stats.glyph_count += pos_glyphs.len();
                    stats.tcy_cluster_count += 1;
                    stats.bouten_mark_count += bouten.len();
                    stats.run_count += 1;

                    let run_id = *next_run_id;
                    *next_run_id += 1;
                    runs.push(VerticalRun {
                        run_id,
                        line_index,
                        logical_char_start: *char_start,
                        logical_char_end: *char_end,
                        kind: VerticalRunKind::TateChuYoko(cluster.clone()),
                        source_text: cluster.text.clone(),
                        display_text: cluster.text.clone(),
                        origin_x: axis_coord_px,
                        origin_y: run_start,
                        inline_advance_px: cluster.em_size_px,
                        cross_extent_px: cluster.compressed_width_px.max(cluster.em_size_px),
                        rotation_deg: 0.0,
                        font_size_px: cluster.effective_font_size_px,
                        metrics_transform: self.config.metrics_transform,
                        synthetic_bold: self.config.synthetic_bold.clone(),
                        synthetic_oblique: self.config.synthetic_oblique,
                        glyphs: pos_glyphs,
                        bouten,
                        decorations,
                    });

                    cursor_inline += cluster.em_size_px;
                    if idx + 1 < atoms.len() {
                        cursor_inline += extra_per_gap;
                    }
                    idx += 1;
                }
                LayoutAtom::Warichu {
                    char_start,
                    char_end,
                    layout,
                } => {
                    let run_start = cursor_inline;
                    let decorations = self.compute_run_decorations(
                        run_start,
                        run_start + layout.total_vertical_advance_px,
                        axis_coord_px,
                        eff_fs,
                    );
                    stats.warichu_count += 1;
                    stats.glyph_count +=
                        layout.first_column.glyphs.len() + layout.second_column.glyphs.len();
                    stats.run_count += 1;

                    let run_id = *next_run_id;
                    *next_run_id += 1;
                    runs.push(VerticalRun {
                        run_id,
                        line_index,
                        logical_char_start: *char_start,
                        logical_char_end: *char_end,
                        kind: VerticalRunKind::Warichu(layout.clone()),
                        source_text: layout.source_text.clone(),
                        display_text: layout.source_text.clone(),
                        origin_x: axis_coord_px,
                        origin_y: run_start,
                        inline_advance_px: layout.total_vertical_advance_px,
                        cross_extent_px: layout.total_width_px,
                        rotation_deg: 0.0,
                        font_size_px: layout.warichu_font_size_px,
                        metrics_transform: self.config.metrics_transform,
                        synthetic_bold: self.config.synthetic_bold.clone(),
                        synthetic_oblique: self.config.synthetic_oblique,
                        glyphs: Vec::new(),
                        bouten: Vec::new(),
                        decorations,
                    });

                    cursor_inline += layout.total_vertical_advance_px;
                    if idx + 1 < atoms.len() {
                        cursor_inline += extra_per_gap;
                    }
                    idx += 1;
                }
                LayoutAtom::OldHangul {
                    char_start,
                    char_end,
                    cluster,
                    inline_advance_px,
                } => {
                    let run_start = cursor_inline;
                    let (origin_x, origin_y, cx, cy) = if is_vert {
                        (
                            axis_coord_px,
                            run_start,
                            axis_coord_px,
                            run_start + *inline_advance_px * 0.5,
                        )
                    } else {
                        (
                            run_start,
                            axis_coord_px,
                            run_start + *inline_advance_px * 0.5,
                            axis_coord_px - eff_fs * 0.35,
                        )
                    };
                    let bouten_cell = BoutenGlyphCell {
                        char_index: *char_start,
                        ch: cluster.source_text.chars().next().unwrap_or('\u{1100}'),
                        cell_center_x: cx,
                        cell_center_y: cy,
                        cell_width_px: cluster.em_width_px,
                        cell_height_px: cluster.em_height_px,
                    };
                    let bouten = self.compute_run_bouten(&[bouten_cell], eff_fs);
                    let decorations = self.compute_run_decorations(
                        run_start,
                        run_start + *inline_advance_px,
                        axis_coord_px,
                        eff_fs,
                    );

                    stats.old_hangul_fallback_count += 1;
                    stats.glyph_count += 1;
                    stats.bouten_mark_count += bouten.len();
                    stats.run_count += 1;

                    let run_id = *next_run_id;
                    *next_run_id += 1;
                    runs.push(VerticalRun {
                        run_id,
                        line_index,
                        logical_char_start: *char_start,
                        logical_char_end: *char_end,
                        kind: VerticalRunKind::OldHangulFallback(cluster.clone()),
                        source_text: cluster.source_text.clone(),
                        display_text: cluster.source_text.clone(),
                        origin_x,
                        origin_y,
                        inline_advance_px: *inline_advance_px,
                        cross_extent_px: cluster.em_width_px,
                        rotation_deg: 0.0,
                        font_size_px: eff_fs,
                        metrics_transform: self.config.metrics_transform,
                        synthetic_bold: self.config.synthetic_bold.clone(),
                        synthetic_oblique: self.config.synthetic_oblique,
                        glyphs: vec![PositionedVerticalGlyph {
                            char_index: *char_start,
                            source_char: cluster.source_text.chars().next().unwrap_or('\u{1100}'),
                            display_char: cluster.source_text.chars().next().unwrap_or('\u{1100}'),
                            x: origin_x - cluster.em_width_px * 0.5,
                            y: origin_y + cluster.em_height_px * 0.85,
                            cell_center_x: cx,
                            cell_center_y: cy,
                            width_px: cluster.em_width_px,
                            height_px: cluster.em_height_px,
                            inline_advance_px: *inline_advance_px,
                            rotation_deg: 0.0,
                            optical_dx_px: 0.0,
                            optical_dy_px: 0.0,
                            orientation: VerticalOrientation::U,
                            scale_x: 1.0,
                            scale_y: 1.0,
                        }],
                        bouten,
                        decorations,
                    });

                    cursor_inline += *inline_advance_px;
                    if idx + 1 < atoms.len() {
                        cursor_inline += extra_per_gap;
                    }
                    idx += 1;
                }
            }
        }

        VerticalLine {
            line_index,
            direction: self.config.direction,
            axis_coord_px,
            start_inline_px,
            used_inline_px: (cursor_inline - start_inline_px).max(0.0),
            available_inline_px: avail_inline_px,
            pitch_px,
            font_size_px: eff_fs,
            hard_break,
            justified_extra_px: justify_slack,
            runs,
        }
    }

    fn compute_run_bouten(&self, cells: &[BoutenGlyphCell], eff_fs: f64) -> Vec<BoutenPlacement> {
        match &self.config.bouten_config {
            Some(cfg) => compute_bouten_placements(cells, eff_fs, cfg),
            None => Vec::new(),
        }
    }

    fn compute_run_decorations(
        &self,
        start_inline_px: f64,
        end_inline_px: f64,
        axis_coord_px: f64,
        eff_fs: f64,
    ) -> Vec<DecorationStrokePlan> {
        let mut out = Vec::new();
        let mode = self.config.direction.to_decoration_mode();
        let bounds = RunStrokeBounds {
            start_inline_px,
            end_inline_px,
            axis_anchor_px: axis_coord_px,
            font_size_px: eff_fs,
            ascent_px: eff_fs * 0.85,
            descent_px: eff_fs * 0.15,
            line_baseline_override_px: None,
        };

        if self.config.underline != DecorationStrokeStyle::None {
            out.push(compute_decoration_stroke_plan(
                &bounds,
                DecorationLineKind::Underline,
                self.config.underline,
                mode,
            ));
        }
        if self.config.strikethrough != DecorationStrokeStyle::None {
            out.push(compute_decoration_stroke_plan(
                &bounds,
                DecorationLineKind::Strikethrough,
                self.config.strikethrough,
                mode,
            ));
        }
        if self.config.overline != DecorationStrokeStyle::None {
            out.push(compute_decoration_stroke_plan(
                &bounds,
                DecorationLineKind::Overline,
                self.config.overline,
                mode,
            ));
        }

        out
    }
}
