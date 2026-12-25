//! Synthetic Font Metrics & Dual-Axis Decoration Stroke Engine.
//!
//! Provides exact geometric models for typography transformations when true font weights,
//! italics, or vertical metrics are absent or overridden by Hancom `CharShape` attributes:
//! 1. **Synthetic Bold (Faux Bold)**: Multi-pass embolden offsets (2-pass horizontal, 3-pass
//!    triangular, 4-pass diamond), stem weight delta, advance widening, and ink bounding-box
//!    expansion in horizontal and vertical writing modes.
//! 2. **Synthetic Italic / Oblique (Faux Italic)**: Shear matrix clamped to `tan(12°)..=tan(15°)`
//!    (default `14°`), exact top-right overhang (`ascent * tan(θ)`) and bottom-left underhang
//!    (`descent * tan(θ)`) bounding-box expansion, plus vertical-column oblique slant and
//!    90° CW rotation composition.
//! 3. **Hancom `char_ratio` (장평 `50%..=200%`) & `char_spacing` (자간 `-50%..=+50%`)**:
//!    Unified advance, scale, tracking, relative-size, and baseline/cross-axis offset solver
//!    for horizontal and vertical modes with direct [`CharShape`] extraction.
//! 4. **Decoration Strokes (Underline, Strikethrough, Overline, Wave, Double-Wave)**:
//!    Exact stroke coordinates and cubic-Bézier wave rails for horizontal (`HorizontalLrTb`),
//!    right-to-left vertical (`VerticalRlTb`), and left-to-right vertical (`VerticalLrTb`),
//!    plus direct `PaintCommand` emission.

use crate::model::{BorderLineStyle as ModelBorderStyle, CharShape, ScriptGroup};
use crate::paint::{
    BorderLineStyle as PaintBorderStyle, LineCap, LineJoin, PaintColor, PaintCommand, PathVerb,
    StrokeStyle, VectorPath,
};
use crate::units::RectPx;

// ============================================================================
// Constants
// ============================================================================

/// Minimum synthetic oblique angle in degrees (`12°`).
pub const OBLIQUE_MIN_ANGLE_DEG: f64 = 12.0;

/// Default synthetic oblique angle in degrees (`14°`, matching DirectWrite/FreeType/Hancom).
pub const OBLIQUE_DEFAULT_ANGLE_DEG: f64 = 14.0;

/// Maximum synthetic oblique angle in degrees (`15°`).
pub const OBLIQUE_MAX_ANGLE_DEG: f64 = 15.0;

/// Minimum Hancom `char_ratio` (장평) percentage (`50%`).
pub const CHAR_RATIO_MIN_PERCENT: u16 = 50;

/// Default Hancom `char_ratio` (장평) percentage (`100%`).
pub const CHAR_RATIO_DEFAULT_PERCENT: u16 = 100;

/// Maximum Hancom `char_ratio` (장평) percentage (`200%`).
pub const CHAR_RATIO_MAX_PERCENT: u16 = 200;

/// Minimum Hancom `char_spacing` (자간) percentage (`-50%`).
pub const CHAR_SPACING_MIN_PERCENT: i16 = -50;

/// Maximum Hancom `char_spacing` (자간) percentage (`+50%`).
pub const CHAR_SPACING_MAX_PERCENT: i16 = 50;

// ============================================================================
// Synthetic Bold (Multi-Pass Embolden & Advance Widening)
// ============================================================================

/// Strength preset for synthetic faux-bold emboldening.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SyntheticBoldWeight {
    /// Subtle emboldening (`~0.025 em`, suitable for dense small CJK captions).
    Light,
    /// Standard Hancom / DirectWrite emboldening (`~0.040 em`).
    #[default]
    Standard,
    /// Heavy headline emboldening (`~0.058 em`).
    Heavy,
}

impl SyntheticBoldWeight {
    /// Embolden strength ratio relative to `font_size_px`.
    #[inline]
    pub const fn strength_ratio(self) -> f64 {
        match self {
            Self::Light => 0.025,
            Self::Standard => 0.040,
            Self::Heavy => 0.058,
        }
    }
}

/// Multi-pass rasterization / vector-draw pattern used to synthesize bold strokes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SyntheticBoldPassMode {
    /// Classic 2-pass horizontal double-strike `[(0, 0), (dx, 0)]`.
    TwoPassHorizontal,
    /// 3-pass triangular stamp `[(0, 0), (dx, 0), (0.5*dx, dy)]` preserving CJK horizontal strokes.
    #[default]
    ThreePassTriangular,
    /// 4-pass isotropic diamond `[(0, 0), (dx, 0), (0, dy), (dx, dy)]` for vertical & horizontal stems.
    FourPassDiamond,
}

/// Fully computed synthetic bold specification including multi-pass offsets, advance widening,
/// and bounding-box ink expansion.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticBoldSpec {
    pub font_size_px: f64,
    pub weight: SyntheticBoldWeight,
    pub pass_mode: SyntheticBoldPassMode,
    pub is_vertical: bool,
    /// Horizontal emboldening shift (px).
    pub embolden_x_px: f64,
    /// Vertical emboldening shift (px).
    pub embolden_y_px: f64,
    /// Inline advance width/height widening per glyph (px).
    pub advance_widening_px: f64,
    /// Sub-pixel `(dx, dy)` draw offsets for each synthetic bold pass.
    pub pass_offsets_px: Vec<(f64, f64)>,
    /// Leftward ink bounding-box expansion (>= 0, px).
    pub bbox_expand_left_px: f64,
    /// Upward ink bounding-box expansion (>= 0, px).
    pub bbox_expand_top_px: f64,
    /// Rightward ink bounding-box expansion (>= 0, px).
    pub bbox_expand_right_px: f64,
    /// Downward ink bounding-box expansion (>= 0, px).
    pub bbox_expand_bottom_px: f64,
}

impl SyntheticBoldSpec {
    /// Expand an unemboldened glyph or run bounding box to include all synthetic bold ink passes.
    #[inline]
    pub fn expand_bbox(&self, rect: RectPx) -> RectPx {
        RectPx {
            x: rect.x - self.bbox_expand_left_px,
            y: rect.y - self.bbox_expand_top_px,
            width: rect.width + self.bbox_expand_left_px + self.bbox_expand_right_px,
            height: rect.height + self.bbox_expand_top_px + self.bbox_expand_bottom_px,
        }
    }

    /// Return the number of draw passes (`2`, `3`, or `4`).
    #[inline]
    pub fn pass_count(&self) -> usize {
        self.pass_offsets_px.len()
    }
}

/// Compute multi-pass synthetic bold offsets, advance widening, and ink expansion for a glyph.
pub fn compute_synthetic_bold(
    font_size_px: f64,
    weight: SyntheticBoldWeight,
    pass_mode: SyntheticBoldPassMode,
    is_vertical: bool,
) -> SyntheticBoldSpec {
    let fs = font_size_px.max(1.0);
    let base_delta = (fs * weight.strength_ratio()).max(0.35);

    let embolden_x_px = base_delta;
    let embolden_y_px = match pass_mode {
        SyntheticBoldPassMode::TwoPassHorizontal => {
            if is_vertical {
                base_delta * 0.55
            } else {
                0.0
            }
        }
        SyntheticBoldPassMode::ThreePassTriangular => base_delta * 0.60,
        SyntheticBoldPassMode::FourPassDiamond => base_delta * 0.85,
    };

    let pass_offsets_px = match pass_mode {
        SyntheticBoldPassMode::TwoPassHorizontal => {
            if is_vertical {
                vec![(0.0, 0.0), (embolden_x_px, embolden_y_px)]
            } else {
                vec![(0.0, 0.0), (embolden_x_px, 0.0)]
            }
        }
        SyntheticBoldPassMode::ThreePassTriangular => vec![
            (0.0, 0.0),
            (embolden_x_px, 0.0),
            (embolden_x_px * 0.5, embolden_y_px),
        ],
        SyntheticBoldPassMode::FourPassDiamond => vec![
            (0.0, 0.0),
            (embolden_x_px, 0.0),
            (0.0, embolden_y_px),
            (embolden_x_px, embolden_y_px),
        ],
    };

    // Inline advance widens by the inline stem growth plus slight sidebearing compensation
    // so adjacent glyphs do not collide after emboldening.
    let advance_widening_px = if is_vertical {
        embolden_y_px.max(embolden_x_px * 0.50) * 1.10
    } else {
        embolden_x_px * 1.15
    };

    SyntheticBoldSpec {
        font_size_px: fs,
        weight,
        pass_mode,
        is_vertical,
        embolden_x_px,
        embolden_y_px,
        advance_widening_px,
        pass_offsets_px,
        bbox_expand_left_px: 0.0,
        bbox_expand_top_px: 0.0,
        bbox_expand_right_px: embolden_x_px,
        bbox_expand_bottom_px: embolden_y_px,
    }
}

// ============================================================================
// Synthetic Italic / Oblique (Shear Matrix tan(12°)–tan(15°) & Overhang Math)
// ============================================================================

/// 2D affine transform matrix in column-vector convention:
/// `x' = a * x + c * y + tx`
/// `y' = b * x + d * y + ty`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AffineMatrix2D {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub tx: f64,
    pub ty: f64,
}

impl Default for AffineMatrix2D {
    fn default() -> Self {
        Self::identity()
    }
}

impl AffineMatrix2D {
    /// Identity transform `[1, 0, 0, 1, 0, 0]`.
    #[inline]
    pub const fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    /// Translation matrix.
    #[inline]
    pub const fn translate(tx: f64, ty: f64) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx,
            ty,
        }
    }

    /// Horizontal oblique shear matrix in Y-down coordinates:
    /// points above the baseline (`y < 0`) shift right by `shear * (-y)`.
    #[inline]
    pub const fn horizontal_oblique(shear_tan: f64) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: -shear_tan,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    /// Vertical oblique shear matrix in Y-down coordinates:
    /// points to the right of the column centerline (`x > 0`) shift downward by `shear * x`,
    /// giving upright CJK glyphs a natural downward-right forward lean along the column axis.
    #[inline]
    pub const fn vertical_oblique(shear_tan: f64) -> Self {
        Self {
            a: 1.0,
            b: shear_tan,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    /// 90° clockwise rotation matrix in Y-down screen coordinates (`(x, y) -> (-y, x)`).
    #[inline]
    pub const fn rotate_90_cw() -> Self {
        Self {
            a: 0.0,
            b: 1.0,
            c: -1.0,
            d: 0.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    /// Matrix multiplication `self * rhs` (applies `rhs` first, then `self`).
    #[inline]
    pub fn multiply(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            tx: self.a * rhs.tx + self.c * rhs.ty + self.tx,
            ty: self.b * rhs.tx + self.d * rhs.ty + self.ty,
        }
    }

    /// Transform a 2D point `(x, y)`.
    #[inline]
    pub fn transform_point(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.tx,
            self.b * x + self.d * y + self.ty,
        )
    }

    /// Transform all four corners of `rect` and return their tight axis-aligned bounding box.
    pub fn transform_rect(self, rect: RectPx) -> RectPx {
        let corners = [
            self.transform_point(rect.x, rect.y),
            self.transform_point(rect.x + rect.width, rect.y),
            self.transform_point(rect.x, rect.y + rect.height),
            self.transform_point(rect.x + rect.width, rect.y + rect.height),
        ];
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (px, py) in corners {
            min_x = min_x.min(px);
            min_y = min_y.min(py);
            max_x = max_x.max(px);
            max_y = max_y.max(py);
        }
        RectPx {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).max(0.0),
            height: (max_y - min_y).max(0.0),
        }
    }

    /// Format as an SVG `matrix(a b c d tx ty)` attribute string.
    pub fn to_svg_matrix_string(self) -> String {
        format!(
            "matrix({:.6} {:.6} {:.6} {:.6} {:.4} {:.4})",
            self.a, self.b, self.c, self.d, self.tx, self.ty
        )
    }
}

/// Complete synthetic oblique/italic specification with clamped `12°..=15°` shear matrix
/// and exact ink overhang bounding-box expansion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyntheticObliqueSpec {
    /// Clamped slant angle in degrees (`12.0..=15.0`).
    pub angle_deg: f64,
    /// Tangent of `angle_deg` (`tan(12°) ≈ 0.2126` .. `tan(15°) ≈ 0.2679`).
    pub shear_factor: f64,
    /// `true` if computed for upright glyphs in vertical (`tategaki`) mode.
    pub is_vertical: bool,
    /// Ascent distance above baseline (or right half-width in vertical mode) in px.
    pub ascent_px: f64,
    /// Descent distance below baseline (or left half-width in vertical mode) in px.
    pub descent_px: f64,
    /// Rightward ink overhang at the top of the glyph (`ascent_px * shear_factor` in horizontal mode).
    pub right_overhang_px: f64,
    /// Leftward ink underhang at the bottom of the glyph (`descent_px * shear_factor` in horizontal mode).
    pub left_underhang_px: f64,
    /// Downward ink overhang on the right half in vertical mode (`half_w * shear_factor`).
    pub bottom_overhang_px: f64,
    /// Upward ink underhang on the left half in vertical mode (`half_w * shear_factor`).
    pub top_underhang_px: f64,
    /// Local 2D affine shear matrix anchored at the glyph baseline / column centerline.
    pub matrix: AffineMatrix2D,
}

impl SyntheticObliqueSpec {
    /// Compute synthetic oblique spec with `angle_deg` clamped to `[12.0°, 15.0°]`.
    pub fn new(angle_deg: f64, ascent_px: f64, descent_px: f64, is_vertical: bool) -> Self {
        let clamped_deg = angle_deg.clamp(OBLIQUE_MIN_ANGLE_DEG, OBLIQUE_MAX_ANGLE_DEG);
        let shear_factor = clamped_deg.to_radians().tan();
        let asc = ascent_px.max(0.0);
        let desc = descent_px.max(0.0);

        if is_vertical {
            let half_em = ((asc + desc) * 0.5).max(1.0);
            let overhang = half_em * shear_factor;
            Self {
                angle_deg: clamped_deg,
                shear_factor,
                is_vertical: true,
                ascent_px: asc,
                descent_px: desc,
                right_overhang_px: 0.0,
                left_underhang_px: 0.0,
                bottom_overhang_px: overhang,
                top_underhang_px: overhang,
                matrix: AffineMatrix2D::vertical_oblique(shear_factor),
            }
        } else {
            let right_overhang_px = asc * shear_factor;
            let left_underhang_px = desc * shear_factor;
            Self {
                angle_deg: clamped_deg,
                shear_factor,
                is_vertical: false,
                ascent_px: asc,
                descent_px: desc,
                right_overhang_px,
                left_underhang_px,
                bottom_overhang_px: 0.0,
                top_underhang_px: 0.0,
                matrix: AffineMatrix2D::horizontal_oblique(shear_factor),
            }
        }
    }

    /// Standard `14°` synthetic oblique for a given `font_size_px` using typical 88%/12% CJK ascent/descent.
    pub fn standard_for_font_size(font_size_px: f64, is_vertical: bool) -> Self {
        let fs = font_size_px.max(1.0);
        Self::new(OBLIQUE_DEFAULT_ANGLE_DEG, fs * 0.88, fs * 0.12, is_vertical)
    }

    /// Expand an unslanted run bounding box to include oblique overhang and underhang ink.
    #[inline]
    pub fn expand_run_bbox(&self, rect: RectPx) -> RectPx {
        RectPx {
            x: rect.x - self.left_underhang_px,
            y: rect.y - self.top_underhang_px,
            width: rect.width + self.left_underhang_px + self.right_overhang_px,
            height: rect.height + self.top_underhang_px + self.bottom_overhang_px,
        }
    }

    /// Build a matrix anchored at an explicit baseline Y (horizontal) or column centerline X (vertical).
    pub fn anchored_matrix(&self, anchor_x: f64, anchor_y: f64) -> AffineMatrix2D {
        AffineMatrix2D::translate(anchor_x, anchor_y)
            .multiply(self.matrix)
            .multiply(AffineMatrix2D::translate(-anchor_x, -anchor_y))
    }

    /// Compose a horizontal oblique shear with a 90° clockwise rotation (for sideways italic
    /// Latin runs inside vertical columns).
    #[inline]
    pub fn compose_with_90cw_rotation(&self) -> AffineMatrix2D {
        AffineMatrix2D::rotate_90_cw()
            .multiply(AffineMatrix2D::horizontal_oblique(self.shear_factor))
    }
}

// ============================================================================
// Hancom `char_ratio` (장평 50%..200%) & `char_spacing` (자간 -50%..+50%)
// ============================================================================

/// Which geometric axis receives Hancom `char_ratio` (장평) scaling in vertical writing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VerticalRatioAxis {
    /// Scale glyph height along the vertical inline progression axis (Hancom vertical `장평`).
    #[default]
    InlineHeight,
    /// Scale glyph width perpendicular to the vertical column centerline.
    CrossWidth,
}

/// Complete Hancom character metric transform combining `char_ratio` (장평), `char_spacing` (자간),
/// `rel_size` (상대 크기), and `char_offset` (글자 위치).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CharMetricsTransform {
    /// Horizontal/inline glyph scaling percentage (`50..=200`, default `100`).
    pub ratio_percent: u16,
    /// Inter-character tracking percentage (`-50..=50`, default `0`).
    pub spacing_percent: i16,
    /// Relative size percentage (`10..=250`, default `100`).
    pub rel_size_percent: u8,
    /// Baseline/cross-axis shift percentage (`-100..=100`, default `0`).
    pub char_offset_percent: i8,
    /// Axis policy for `ratio_percent` in vertical writing.
    pub vertical_ratio_axis: VerticalRatioAxis,
}

impl Default for CharMetricsTransform {
    fn default() -> Self {
        Self::identity()
    }
}

impl CharMetricsTransform {
    /// Unmodified 100% ratio, 0% spacing, 100% rel-size, 0% offset identity transform.
    pub const fn identity() -> Self {
        Self {
            ratio_percent: CHAR_RATIO_DEFAULT_PERCENT,
            spacing_percent: 0,
            rel_size_percent: 100,
            char_offset_percent: 0,
            vertical_ratio_axis: VerticalRatioAxis::InlineHeight,
        }
    }

    /// Create a transform with clamped `char_ratio` (`50..=200`) and `char_spacing` (`-50..=50`).
    pub const fn new(ratio_percent: u16, spacing_percent: i16) -> Self {
        let r = if ratio_percent < CHAR_RATIO_MIN_PERCENT {
            CHAR_RATIO_MIN_PERCENT
        } else if ratio_percent > CHAR_RATIO_MAX_PERCENT {
            CHAR_RATIO_MAX_PERCENT
        } else {
            ratio_percent
        };
        let s = if spacing_percent < CHAR_SPACING_MIN_PERCENT {
            CHAR_SPACING_MIN_PERCENT
        } else if spacing_percent > CHAR_SPACING_MAX_PERCENT {
            CHAR_SPACING_MAX_PERCENT
        } else {
            spacing_percent
        };
        Self {
            ratio_percent: r,
            spacing_percent: s,
            rel_size_percent: 100,
            char_offset_percent: 0,
            vertical_ratio_axis: VerticalRatioAxis::InlineHeight,
        }
    }

    /// Extract script-specific metrics transform directly from a Hancom [`CharShape`].
    pub fn from_char_shape(cs: &CharShape, script: ScriptGroup) -> Self {
        let slot = (script as usize).min(6);
        let raw_ratio = if cs.ratios[slot] != 100 && cs.ratios[slot] > 0 {
            u16::from(cs.ratios[slot])
        } else if cs.ratio_percent > 0 {
            cs.ratio_percent
        } else {
            100
        };
        let raw_spacing = if cs.spacings[slot] != 0 {
            i16::from(cs.spacings[slot])
        } else {
            cs.spacing_percent
        };
        let rel_size = cs.rel_sizes[slot].clamp(10, 250);
        let offset = cs.char_offsets[slot].clamp(-100, 100);

        let mut tf = Self::new(raw_ratio, raw_spacing);
        tf.rel_size_percent = rel_size;
        tf.char_offset_percent = offset;
        tf
    }

    /// Ratio factor in `[0.50, 2.00]`.
    #[inline]
    pub fn ratio_factor(self) -> f64 {
        f64::from(
            self.ratio_percent
                .clamp(CHAR_RATIO_MIN_PERCENT, CHAR_RATIO_MAX_PERCENT),
        ) / 100.0
    }

    /// Spacing factor in `[-0.50, +0.50]`.
    #[inline]
    pub fn spacing_factor(self) -> f64 {
        f64::from(
            self.spacing_percent
                .clamp(CHAR_SPACING_MIN_PERCENT, CHAR_SPACING_MAX_PERCENT),
        ) / 100.0
    }

    /// Relative size factor in `[0.10, 2.50]`.
    #[inline]
    pub fn rel_size_factor(self) -> f64 {
        f64::from(self.rel_size_percent.clamp(10, 250)) / 100.0
    }

    /// Compute transformed glyph metrics in either horizontal or vertical writing mode.
    pub fn apply_to_glyph(
        self,
        base_font_size_px: f64,
        base_width_px: f64,
        base_height_px: f64,
        is_vertical: bool,
    ) -> TransformedGlyphMetrics {
        let base_fs = base_font_size_px.max(1.0);
        let eff_fs = (base_fs * self.rel_size_factor()).max(1.0);
        let ratio = self.ratio_factor();
        let tracking_delta_px = eff_fs * self.spacing_factor();
        let cross_offset_px = if is_vertical {
            eff_fs * (f64::from(self.char_offset_percent.clamp(-100, 100)) / 100.0)
        } else {
            -eff_fs * (f64::from(self.char_offset_percent.clamp(-100, 100)) / 100.0)
        };

        let scaled_base_w = base_width_px * self.rel_size_factor();
        let scaled_base_h = base_height_px * self.rel_size_factor();

        let (glyph_width_px, glyph_height_px, scale_x, scale_y, raw_inline) = if is_vertical {
            match self.vertical_ratio_axis {
                VerticalRatioAxis::InlineHeight => (
                    scaled_base_w,
                    scaled_base_h * ratio,
                    1.0,
                    ratio,
                    scaled_base_h * ratio,
                ),
                VerticalRatioAxis::CrossWidth => (
                    scaled_base_w * ratio,
                    scaled_base_h,
                    ratio,
                    1.0,
                    scaled_base_h,
                ),
            }
        } else {
            (
                scaled_base_w * ratio,
                scaled_base_h,
                ratio,
                1.0,
                scaled_base_w * ratio,
            )
        };

        let inline_advance_px = (raw_inline + tracking_delta_px).max(eff_fs * 0.10);

        TransformedGlyphMetrics {
            effective_font_size_px: eff_fs,
            glyph_width_px,
            glyph_height_px,
            inline_advance_px,
            tracking_delta_px,
            cross_offset_px,
            scale_x,
            scale_y,
        }
    }

    /// Compute total run inline advance across a slice of base per-glyph advances, applying
    /// `char_ratio`, `char_spacing`, and optional synthetic bold widening.
    pub fn measure_run_advance(
        self,
        base_font_size_px: f64,
        base_advances_px: &[f64],
        is_vertical: bool,
        synthetic_bold: Option<&SyntheticBoldSpec>,
        include_trailing_spacing: bool,
    ) -> f64 {
        if base_advances_px.is_empty() {
            return 0.0;
        }
        let eff_fs = (base_font_size_px.max(1.0) * self.rel_size_factor()).max(1.0);
        let inline_ratio =
            if is_vertical && self.vertical_ratio_axis == VerticalRatioAxis::CrossWidth {
                1.0
            } else {
                self.ratio_factor()
            };
        let bold_extra = synthetic_bold.map_or(0.0, |b| b.advance_widening_px);
        let tracking = eff_fs * self.spacing_factor();
        let n = base_advances_px.len();

        let mut total = 0.0;
        for (idx, &adv) in base_advances_px.iter().enumerate() {
            let scaled = adv * self.rel_size_factor() * inline_ratio + bold_extra;
            let track = if include_trailing_spacing || idx + 1 < n {
                tracking
            } else {
                0.0
            };
            total += (scaled + track).max(eff_fs * 0.10);
        }
        total
    }
}

/// Output metrics of applying [`CharMetricsTransform`] to a single glyph.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransformedGlyphMetrics {
    pub effective_font_size_px: f64,
    pub glyph_width_px: f64,
    pub glyph_height_px: f64,
    pub inline_advance_px: f64,
    pub tracking_delta_px: f64,
    pub cross_offset_px: f64,
    pub scale_x: f64,
    pub scale_y: f64,
}

// ============================================================================
// Decoration Stroke Positioning (Underline, Strikethrough, Overline, Wave, Double-Wave)
// ============================================================================

/// Kind of linear text decoration stroke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecorationLineKind {
    Underline,
    Strikethrough,
    Overline,
}

/// Stroke pattern for text decorations in both horizontal and vertical modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DecorationStrokeStyle {
    #[default]
    None,
    Solid,
    Double,
    Dashed,
    Dotted,
    DashDot,
    DashDotDot,
    Thick,
    Wave,
    DoubleWave,
}

impl From<ModelBorderStyle> for DecorationStrokeStyle {
    fn from(style: ModelBorderStyle) -> Self {
        match style {
            ModelBorderStyle::None => Self::None,
            ModelBorderStyle::Solid => Self::Solid,
            ModelBorderStyle::Dash | ModelBorderStyle::LongDash => Self::Dashed,
            ModelBorderStyle::Dot | ModelBorderStyle::CircleDot => Self::Dotted,
            ModelBorderStyle::DashDot => Self::DashDot,
            ModelBorderStyle::DashDotDot => Self::DashDotDot,
            ModelBorderStyle::DoubleSlim
            | ModelBorderStyle::SlimThick
            | ModelBorderStyle::ThickSlim
            | ModelBorderStyle::SlimThickSlim => Self::Double,
            ModelBorderStyle::Wave => Self::Wave,
            ModelBorderStyle::DoubleWave => Self::DoubleWave,
            ModelBorderStyle::Thick3D
            | ModelBorderStyle::Thick3DReverse
            | ModelBorderStyle::Slim3D
            | ModelBorderStyle::Slim3DReverse => Self::Thick,
        }
    }
}

impl DecorationStrokeStyle {
    /// Convert to Paint IR [`PaintBorderStyle`] for `PaintCommand::StrokeLine`.
    pub const fn to_paint_border_style(self) -> PaintBorderStyle {
        match self {
            Self::None => PaintBorderStyle::None,
            Self::Solid | Self::Thick => PaintBorderStyle::Solid,
            Self::Double => PaintBorderStyle::DoubleSlim,
            Self::Dashed => PaintBorderStyle::Dash,
            Self::Dotted => PaintBorderStyle::Dot,
            Self::DashDot => PaintBorderStyle::DashDot,
            Self::DashDotDot => PaintBorderStyle::DashDotDot,
            Self::Wave => PaintBorderStyle::Wave,
            Self::DoubleWave => PaintBorderStyle::DoubleWave,
        }
    }
}

/// Writing mode axis governing decoration line placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DecorationLayoutMode {
    /// Standard horizontal left-to-right (`Underline` bottom, `Overline` top, `Strikethrough` middle).
    #[default]
    HorizontalLrTb,
    /// Traditional vertical right-to-left (`Underline` right flank, `Overline` left flank, `Strikethrough` center).
    VerticalRlTb,
    /// Vertical left-to-right (`Underline` left flank, `Overline` right flank, `Strikethrough` center).
    VerticalLrTb,
}

impl DecorationLayoutMode {
    #[inline]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::VerticalRlTb | Self::VerticalLrTb)
    }
}

/// Geometry input describing the inline span over which a decoration stroke is computed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunStrokeBounds {
    /// Start coordinate along the inline axis (`x1` in horizontal, `y1` in vertical).
    pub start_inline_px: f64,
    /// End coordinate along the inline axis (`x2` in horizontal, `y2` in vertical).
    pub end_inline_px: f64,
    /// Line baseline Y (horizontal) or column centerline X (vertical).
    pub axis_anchor_px: f64,
    /// Effective font size (px).
    pub font_size_px: f64,
    /// Glyph ascent above baseline (horizontal) or half-em width (vertical) in px.
    pub ascent_px: f64,
    /// Glyph descent below baseline (horizontal) or half-em width (vertical) in px.
    pub descent_px: f64,
    /// Optional line-level underline anchor override (keeps Hancom `Bottom` underline level
    /// across superscript/subscript `char_offset` shifts).
    pub line_baseline_override_px: Option<f64>,
}

/// Single straight line segment (part of solid, dashed, or double decoration strokes).
#[derive(Debug, Clone, PartialEq)]
pub struct StrokeLineSegment {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub thickness_px: f64,
    pub dash_array: Vec<f64>,
}

/// A single continuous wavy stroke rail (1 rail for `Wave`, 2 parallel phase-locked rails for `DoubleWave`).
#[derive(Debug, Clone, PartialEq)]
pub struct WaveStrokeRail {
    /// Sampled crest/trough/zero-crossing vertices `(x, y)` along the wave rail.
    pub points: Vec<(f64, f64)>,
    /// Smooth quadratic Bézier path verbs ready for `PaintCommand::StrokePath`.
    pub verbs: Vec<PathVerb>,
    pub thickness_px: f64,
    pub wavelength_px: f64,
    pub amplitude_px: f64,
    /// Cross-axis coordinate of this wave rail's centerline (`y` in horizontal, `x` in vertical).
    pub rail_center_coord_px: f64,
}

/// Complete planned geometry for a single text decoration (`Underline`, `Strikethrough`, or `Overline`).
#[derive(Debug, Clone, PartialEq)]
pub struct DecorationStrokePlan {
    pub kind: DecorationLineKind,
    pub style: DecorationStrokeStyle,
    pub mode: DecorationLayoutMode,
    /// Primary cross-axis coordinate (`y` in horizontal mode, `x` in vertical mode).
    pub primary_axis_coord_px: f64,
    /// Base stroke thickness (px).
    pub thickness_px: f64,
    /// Straight stroke segments (1 for solid/dashed/dotted/thick, 2 for double).
    pub segments: Vec<StrokeLineSegment>,
    /// Wavy stroke rails (1 for `Wave`, 2 parallel rails for `DoubleWave`).
    pub wave_rails: Vec<WaveStrokeRail>,
}

impl DecorationStrokePlan {
    /// Returns `true` if the decoration produces no visible geometry (`style == None` or zero span).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty() && self.wave_rails.is_empty()
    }

    /// Lower this stroke plan into concrete backend-agnostic [`PaintCommand`] primitives.
    pub fn to_paint_commands(&self, color: PaintColor) -> Vec<PaintCommand> {
        let mut cmds = Vec::with_capacity(self.segments.len() + self.wave_rails.len());
        let paint_border = self.style.to_paint_border_style();

        for seg in &self.segments {
            let stroke = if seg.dash_array.is_empty() {
                StrokeStyle::solid(seg.thickness_px)
            } else {
                StrokeStyle::dashed(seg.thickness_px, seg.dash_array.clone())
            };
            cmds.push(PaintCommand::StrokeLine {
                x1: seg.x1,
                y1: seg.y1,
                x2: seg.x2,
                y2: seg.y2,
                stroke,
                color,
                border_style: paint_border,
            });
        }

        for rail in &self.wave_rails {
            if rail.verbs.is_empty() {
                continue;
            }
            let stroke = StrokeStyle {
                width: rail.thickness_px,
                dash_array: Vec::new(),
                dash_offset: 0.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            };
            cmds.push(PaintCommand::StrokePath {
                path: VectorPath::from_verbs(rail.verbs.clone()),
                stroke,
                color,
            });
        }

        cmds
    }
}

/// Build a single continuous wave rail advancing from `start_inline` to `end_inline`
/// centered along `rail_center_coord`, oscillating perpendicularly in either horizontal or vertical mode.
pub fn generate_wave_rail(
    start_inline: f64,
    end_inline: f64,
    rail_center_coord: f64,
    thickness_px: f64,
    wavelength_px: f64,
    amplitude_px: f64,
    is_vertical: bool,
) -> WaveStrokeRail {
    let span = (end_inline - start_inline).max(0.0);
    let wl = wavelength_px.max(2.0);
    let half_wl = wl * 0.5;
    let amp = amplitude_px.max(0.4);

    if span <= 1e-4 {
        return WaveStrokeRail {
            points: Vec::new(),
            verbs: Vec::new(),
            thickness_px,
            wavelength_px: wl,
            amplitude_px: amp,
            rail_center_coord_px: rail_center_coord,
        };
    }

    let half_cycles = ((span / half_wl).ceil() as usize).max(1);
    let step = span / (half_cycles as f64);

    let to_xy = |inline_pos: f64, cross_offset: f64| -> (f64, f64) {
        if is_vertical {
            (rail_center_coord + cross_offset, inline_pos)
        } else {
            (inline_pos, rail_center_coord + cross_offset)
        }
    };

    let mut points = Vec::with_capacity(half_cycles * 2 + 1);
    let mut verbs = Vec::with_capacity(half_cycles + 1);

    let (sx, sy) = to_xy(start_inline, 0.0);
    points.push((sx, sy));
    verbs.push(PathVerb::MoveTo { x: sx, y: sy });

    for c in 0..half_cycles {
        let seg_start = start_inline + (c as f64) * step;
        let seg_mid = seg_start + step * 0.5;
        let seg_end = (seg_start + step).min(end_inline);
        let sign = if c.is_multiple_of(2) { -1.0 } else { 1.0 };

        let (cx, cy) = to_xy(seg_mid, sign * amp * 2.0);
        let (px, py) = to_xy(seg_mid, sign * amp);
        let (ex, ey) = to_xy(seg_end, 0.0);

        points.push((px, py));
        points.push((ex, ey));
        verbs.push(PathVerb::QuadTo {
            x1: cx,
            y1: cy,
            x: ex,
            y: ey,
        });
    }

    WaveStrokeRail {
        points,
        verbs,
        thickness_px,
        wavelength_px: wl,
        amplitude_px: amp,
        rail_center_coord_px: rail_center_coord,
    }
}

/// Compute exact underline, strikethrough, overline, wave, or double-wave stroke coordinates
/// for either horizontal (`HorizontalLrTb`) or vertical (`VerticalRlTb` / `VerticalLrTb`) modes.
pub fn compute_decoration_stroke_plan(
    bounds: &RunStrokeBounds,
    kind: DecorationLineKind,
    style: DecorationStrokeStyle,
    mode: DecorationLayoutMode,
) -> DecorationStrokePlan {
    let fs = bounds.font_size_px.max(1.0);
    let base_thickness = (fs * 0.065).clamp(0.75, 4.0);
    let thickness_px = match style {
        DecorationStrokeStyle::Thick => base_thickness * 1.85,
        DecorationStrokeStyle::Double | DecorationStrokeStyle::DoubleWave => {
            (base_thickness * 0.78).max(0.6)
        }
        _ => base_thickness,
    };

    let is_vertical = mode.is_vertical();
    let start_i = bounds.start_inline_px.min(bounds.end_inline_px);
    let end_i = bounds.start_inline_px.max(bounds.end_inline_px);

    let primary_axis_coord_px = match mode {
        DecorationLayoutMode::HorizontalLrTb => match kind {
            DecorationLineKind::Underline => {
                bounds
                    .line_baseline_override_px
                    .unwrap_or(bounds.axis_anchor_px)
                    + (bounds.descent_px * 0.55).max(fs * 0.12)
            }
            DecorationLineKind::Strikethrough => bounds.axis_anchor_px - bounds.ascent_px * 0.34,
            DecorationLineKind::Overline => bounds.axis_anchor_px - bounds.ascent_px - fs * 0.08,
        },
        DecorationLayoutMode::VerticalRlTb => {
            let half_em = (fs * 0.5).max(bounds.ascent_px.min(fs * 0.6));
            let flank_gap = fs * 0.09;
            match kind {
                DecorationLineKind::Underline => bounds.axis_anchor_px + half_em + flank_gap,
                DecorationLineKind::Strikethrough => bounds.axis_anchor_px,
                DecorationLineKind::Overline => bounds.axis_anchor_px - half_em - flank_gap,
            }
        }
        DecorationLayoutMode::VerticalLrTb => {
            let half_em = (fs * 0.5).max(bounds.ascent_px.min(fs * 0.6));
            let flank_gap = fs * 0.09;
            match kind {
                DecorationLineKind::Underline => bounds.axis_anchor_px - half_em - flank_gap,
                DecorationLineKind::Strikethrough => bounds.axis_anchor_px,
                DecorationLineKind::Overline => bounds.axis_anchor_px + half_em + flank_gap,
            }
        }
    };

    if style == DecorationStrokeStyle::None || (end_i - start_i) <= 1e-4 {
        return DecorationStrokePlan {
            kind,
            style,
            mode,
            primary_axis_coord_px,
            thickness_px,
            segments: Vec::new(),
            wave_rails: Vec::new(),
        };
    }

    let make_segment = |cross_coord: f64, dash_array: Vec<f64>| -> StrokeLineSegment {
        if is_vertical {
            StrokeLineSegment {
                x1: cross_coord,
                y1: start_i,
                x2: cross_coord,
                y2: end_i,
                thickness_px,
                dash_array,
            }
        } else {
            StrokeLineSegment {
                x1: start_i,
                y1: cross_coord,
                x2: end_i,
                y2: cross_coord,
                thickness_px,
                dash_array,
            }
        }
    };

    let mut segments = Vec::new();
    let mut wave_rails = Vec::new();

    match style {
        DecorationStrokeStyle::None => {}
        DecorationStrokeStyle::Solid | DecorationStrokeStyle::Thick => {
            segments.push(make_segment(primary_axis_coord_px, Vec::new()));
        }
        DecorationStrokeStyle::Double => {
            let sep = (thickness_px * 2.2).max(fs * 0.11);
            let half_sep = sep * 0.5;
            segments.push(make_segment(primary_axis_coord_px - half_sep, Vec::new()));
            segments.push(make_segment(primary_axis_coord_px + half_sep, Vec::new()));
        }
        DecorationStrokeStyle::Dashed => {
            segments.push(make_segment(
                primary_axis_coord_px,
                vec![thickness_px * 4.0, thickness_px * 2.2],
            ));
        }
        DecorationStrokeStyle::Dotted => {
            segments.push(make_segment(
                primary_axis_coord_px,
                vec![thickness_px * 1.1, thickness_px * 2.0],
            ));
        }
        DecorationStrokeStyle::DashDot => {
            segments.push(make_segment(
                primary_axis_coord_px,
                vec![
                    thickness_px * 4.0,
                    thickness_px * 2.0,
                    thickness_px * 1.1,
                    thickness_px * 2.0,
                ],
            ));
        }
        DecorationStrokeStyle::DashDotDot => {
            segments.push(make_segment(
                primary_axis_coord_px,
                vec![
                    thickness_px * 4.0,
                    thickness_px * 1.8,
                    thickness_px * 1.1,
                    thickness_px * 1.6,
                    thickness_px * 1.1,
                    thickness_px * 1.8,
                ],
            ));
        }
        DecorationStrokeStyle::Wave => {
            let wavelength = (fs * 0.36).max(3.5);
            let amplitude = (fs * 0.08).clamp(0.8, 3.0);
            wave_rails.push(generate_wave_rail(
                start_i,
                end_i,
                primary_axis_coord_px,
                thickness_px,
                wavelength,
                amplitude,
                is_vertical,
            ));
        }
        DecorationStrokeStyle::DoubleWave => {
            let wavelength = (fs * 0.34).max(3.2);
            let amplitude = (fs * 0.065).clamp(0.7, 2.4);
            let rail_sep = (amplitude * 2.2 + thickness_px * 1.2).max(2.0);
            let half_sep = rail_sep * 0.5;
            wave_rails.push(generate_wave_rail(
                start_i,
                end_i,
                primary_axis_coord_px - half_sep,
                thickness_px,
                wavelength,
                amplitude,
                is_vertical,
            ));
            wave_rails.push(generate_wave_rail(
                start_i,
                end_i,
                primary_axis_coord_px + half_sep,
                thickness_px,
                wavelength,
                amplitude,
                is_vertical,
            ));
        }
    }

    DecorationStrokePlan {
        kind,
        style,
        mode,
        primary_axis_coord_px,
        thickness_px,
        segments,
        wave_rails,
    }
}
