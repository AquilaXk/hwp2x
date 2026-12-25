//! Pure-Vector Mathematical Construct Synthesizer for fonts without OpenType `MATH` glyphs.
//!
//! Synthesizes publication-grade optical vector curves emitted as Paint IR v2 [`VectorPath`],
//! [`PaintCommand`], and validated [`SceneLayerTree`] graphs:
//! - Optical calligraphic radical surd (`√`) with degree nest placement (`∛`, `ⁿ√`),
//!   exact vinculum overbar thickness, and optional textbook end-hook
//! - Wide stretchy accents: `\widehat`, `\widetilde`, `\widecheck`, `\overrightarrow`,
//!   `\overleftarrow`, `\overleftrightarrow`, `\overbrace`, `\underbrace`, `\overline`,
//!   `\underline`, and `\overparen`
//! - Scalable big operators: `∫`, `∬`, `∭`, `∮`, `∯`, `∑`, `∏`, `∐`, `⋃`, `⋂`, `⨁`, `⨂`
//!   with optical calligraphic strokes, italic correction, and upper/lower limit anchors.
//!
//! 100% pure Rust Edition 2024, zero `unsafe`, zero `std::time` (fully `wasm32`-safe).

use std::f64::consts::PI;

use crate::paint::{
    BlendMode, BorderLineStyle, FillRule, GroupMetadata, LayerNode, LineCap, LineJoin, PaintBrush,
    PaintColor, PaintCommand, PaintPlane, PathVerb, SceneLayerTree, SemanticRole, StrokeStyle,
    Transform2D, VectorPath,
};
use crate::units::RectPx;

use super::opentype_math_table::{OpenTypeMathTable, ScaledMathConstants};

/// Minimum safe scene dimension in CSS pixels so emitted scene trees are always valid.
const MIN_DIM_PX: f64 = 1.0;

/// Minimum optical stroke thickness floor in CSS pixels.
const MIN_RULE_PX: f64 = 0.65;

/// Sanitize a coordinate to a finite number (`0.0` if non-finite).
#[inline]
fn clean_coord(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// Sanitize a non-negative dimension (`0.0` if negative or non-finite).
#[inline]
fn clean_dim(v: f64) -> f64 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// Optical typographic metrics driving pure-vector math construct synthesis.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorConstructMetrics {
    pub font_size_px: f64,
    pub axis_height_px: f64,
    pub rule_thickness_px: f64,
    pub overbar_rule_px: f64,
    pub overbar_gap_px: f64,
    pub overbar_extra_ascender_px: f64,
    pub underbar_rule_px: f64,
    pub underbar_gap_px: f64,
    pub underbar_extra_descender_px: f64,
    pub radical_rule_px: f64,
    pub radical_gap_px: f64,
    pub radical_display_gap_px: f64,
    pub radical_extra_ascender_px: f64,
    pub radical_kern_before_degree_px: f64,
    pub radical_kern_after_degree_px: f64,
    pub radical_degree_bottom_raise_ratio: f64,
    pub display_operator_min_height_px: f64,
    pub upper_limit_gap_px: f64,
    pub lower_limit_gap_px: f64,
}

impl VectorConstructMetrics {
    /// Derive construct synthesis metrics from pre-scaled OpenType `MATH` constants.
    pub fn from_scaled(sc: &ScaledMathConstants) -> Self {
        let fs = clean_dim(sc.font_size_px).clamp(6.0, 240.0);
        let default_rule = (fs * 0.055).max(MIN_RULE_PX);
        Self {
            font_size_px: fs,
            axis_height_px: clean_dim(sc.axis_height).max(fs * 0.18),
            rule_thickness_px: clean_dim(sc.fraction_rule_thickness).max(MIN_RULE_PX),
            overbar_rule_px: clean_dim(sc.overbar_rule_thickness).max(default_rule * 0.85),
            overbar_gap_px: clean_dim(sc.overbar_vertical_gap).max(fs * 0.09),
            overbar_extra_ascender_px: clean_dim(sc.overbar_extra_ascender).max(MIN_RULE_PX),
            underbar_rule_px: clean_dim(sc.underbar_rule_thickness).max(default_rule * 0.85),
            underbar_gap_px: clean_dim(sc.underbar_vertical_gap).max(fs * 0.09),
            underbar_extra_descender_px: clean_dim(sc.underbar_extra_descender).max(MIN_RULE_PX),
            radical_rule_px: clean_dim(sc.radical_rule_thickness).max(default_rule * 0.85),
            radical_gap_px: clean_dim(sc.radical_vertical_gap).max(fs * 0.06),
            radical_display_gap_px: clean_dim(sc.radical_display_style_vertical_gap).max(fs * 0.11),
            radical_extra_ascender_px: clean_dim(sc.radical_extra_ascender).max(MIN_RULE_PX),
            radical_kern_before_degree_px: clean_coord(sc.radical_kern_before_degree),
            radical_kern_after_degree_px: clean_coord(sc.radical_kern_after_degree),
            radical_degree_bottom_raise_ratio: sc
                .radical_degree_bottom_raise_ratio
                .clamp(0.25, 0.85),
            display_operator_min_height_px: clean_dim(sc.display_operator_min_height)
                .max(fs * 1.45),
            upper_limit_gap_px: clean_dim(sc.upper_limit_gap_min).max(fs * 0.12),
            lower_limit_gap_px: clean_dim(sc.lower_limit_gap_min).max(fs * 0.12),
        }
    }

    /// Derive construct synthesis metrics from an [`OpenTypeMathTable`] at `font_size_px`.
    pub fn from_math_table(table: &OpenTypeMathTable, font_size_px: f64) -> Self {
        let safe_fs = if font_size_px.is_finite() {
            font_size_px.clamp(6.0, 240.0)
        } else {
            16.0
        };
        let scaled = table.scaled_constants(safe_fs);
        Self::from_scaled(&scaled)
    }

    /// Default Hancom-calibrated construct metrics at `font_size_px`.
    pub fn default_for_font_size(font_size_px: f64) -> Self {
        let table = OpenTypeMathTable::hancom_default();
        Self::from_math_table(&table, font_size_px)
    }
}

impl Default for VectorConstructMetrics {
    fn default() -> Self {
        Self::default_for_font_size(16.0)
    }
}

// ---------------------------------------------------------------------------
// 1. Optical Calligraphic Radical Surd (√) Synthesizer
// ---------------------------------------------------------------------------

/// Input specification for synthesizing a pure-vector optical radical (`√` / `ⁿ√`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadicalSpec {
    /// Width of the radicand content box in CSS pixels.
    pub radicand_width_px: f64,
    /// Ascent of the radicand above its baseline in CSS pixels.
    pub radicand_ascent_px: f64,
    /// Descent of the radicand below its baseline in CSS pixels.
    pub radicand_descent_px: f64,
    /// Optional nth-root degree dimensions `(width_px, height_px)`.
    pub degree_size_px: Option<(f64, f64)>,
    /// Display-style mode uses `radicalDisplayStyleVerticalGap` per OpenType `MATH` spec.
    pub display_style: bool,
    /// Optional downward serif tick at the right end of the vinculum bar.
    pub right_end_hook: bool,
    /// Foreground ink color.
    pub color: PaintColor,
}

impl RadicalSpec {
    /// Convenience constructor for a simple square root (`√x`) without degree.
    pub fn square_root(
        radicand_width_px: f64,
        radicand_ascent_px: f64,
        radicand_descent_px: f64,
    ) -> Self {
        Self {
            radicand_width_px,
            radicand_ascent_px,
            radicand_descent_px,
            degree_size_px: None,
            display_style: true,
            right_end_hook: false,
            color: PaintColor::BLACK,
        }
    }

    /// Attach a degree box `(width_px, height_px)` to form an nth root (`∛`, `ⁿ√`).
    pub fn with_degree(mut self, width_px: f64, height_px: f64) -> Self {
        self.degree_size_px = Some((clean_dim(width_px), clean_dim(height_px)));
        self
    }

    /// Override foreground ink color.
    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = color;
        self
    }

    /// Enable or disable the downward textbook serif tick at the right end of the overbar.
    pub fn with_right_end_hook(mut self, enabled: bool) -> Self {
        self.right_end_hook = enabled;
        self
    }
}

/// Synthesized optical radical geometry, placement anchors, and Paint IR v2 commands.
#[derive(Debug, Clone)]
pub struct RadicalGeometry {
    /// Closed filled calligraphic surd outline (`√` hook + heavy downstroke + thin upstroke).
    pub surd_outline: VectorPath,
    /// Filled horizontal overbar (vinculum) rectangle + optional right end-hook.
    pub vinculum_path: VectorPath,
    /// Ready-to-emit Paint IR v2 commands for the radical sign and vinculum.
    pub commands: Vec<PaintCommand>,
    /// Total outer width including degree overhang, surd, radicand, and right margin.
    pub width_px: f64,
    /// Total outer height from top of extra ascender to bottom of surd nadir.
    pub height_px: f64,
    /// Primary math baseline measured downward from `y = 0`.
    pub baseline_y_px: f64,
    /// Horizontal width of the surd stem (excluding degree overhang).
    pub surd_width_px: f64,
    /// Top y-coordinate of the horizontal vinculum bar.
    pub vinculum_y_px: f64,
    /// Exact stroke thickness of the horizontal vinculum bar (`radicalRuleThickness`).
    pub vinculum_thickness_px: f64,
    /// Top-left `(x, y)` origin where the radicand box should be placed.
    pub radicand_origin: (f64, f64),
    /// Optional top-left `(x, y)` origin where the degree box should be nested.
    pub degree_origin: Option<(f64, f64)>,
}

impl RadicalGeometry {
    /// Wrap the synthesized radical commands in a semantic [`LayerNode`].
    pub fn to_layer_node(&self) -> LayerNode {
        LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Equation),
                id: None,
                label: Some("vector-radical".to_string()),
                z_order: 0,
                editor_only: false,
            }),
            children: vec![LayerNode::leaf(self.commands.clone())],
        }
    }

    /// Build a standalone validated Paint IR v2 [`SceneLayerTree`] for this radical construct.
    pub fn to_scene_tree(&self, padding_px: f64) -> SceneLayerTree {
        wrap_commands_to_scene_tree(
            "vector-radical",
            self.width_px,
            self.height_px,
            padding_px,
            self.commands.clone(),
        )
    }
}

/// Synthesize a publication-grade pure-vector optical radical surd (`√` / `ⁿ√`) following
/// OpenType `MATH` radical constants (`radicalVerticalGap`, `radicalRuleThickness`,
/// `radicalExtraAscender`, `radicalKernBeforeDegree`, `radicalKernAfterDegree`,
/// `radicalDegreeBottomRaisePercent`).
pub fn synthesize_radical(spec: &RadicalSpec, metrics: &VectorConstructMetrics) -> RadicalGeometry {
    let em = metrics.font_size_px;
    let rad_w = clean_dim(spec.radicand_width_px).max(em * 0.25);
    let rad_asc = clean_dim(spec.radicand_ascent_px).max(em * 0.55);
    let rad_desc = clean_dim(spec.radicand_descent_px);
    let rad_h = rad_asc + rad_desc;

    let rule_t = metrics.radical_rule_px.max(MIN_RULE_PX);
    let base_gap = if spec.display_style {
        metrics.radical_display_gap_px
    } else {
        metrics.radical_gap_px
    };
    // OpenType / TeX Rule 11: add extra clearance = rule_t * 0.25 (or 0.5 in display).
    let clearance = base_gap + rule_t * if spec.display_style { 0.45 } else { 0.25 };
    let extra_asc = metrics.radical_extra_ascender_px.max(rule_t * 0.75);

    // Surd span from top of vinculum to bottom nadir (slight optical drop below radicand descent).
    let nadir_drop = (rule_t * 1.4).max(em * 0.08);
    let surd_h = (rule_t + clearance + rad_h + nadir_drop).max(em * 1.15);

    // Optical surd width grows sub-linearly with height so tall radicals remain crisp and steep.
    let surd_w = (em * 0.62 + (surd_h - em).max(0.0) * 0.16).clamp(em * 0.55, em * 1.35);

    // Optional degree nest placement per OpenType MATH spec.
    let (degree_shift_x, degree_top_extra, degree_origin) =
        if let Some((deg_w, deg_h)) = spec.degree_size_px {
            let kern_before = metrics.radical_kern_before_degree_px.max(0.0);
            let kern_after = metrics.radical_kern_after_degree_px; // typically negative!
            // Surd starts at x = max(0, kern_before + deg_w + kern_after)
            let surd_x = (kern_before + deg_w + kern_after).max(0.0);
            let deg_x = (surd_x - kern_after - deg_w).max(0.0);
            // Raise degree bottom by `radical_degree_bottom_raise_ratio` of total surd height
            // measured upward from the nadir.
            let raise = surd_h * metrics.radical_degree_bottom_raise_ratio;
            let raw_nadir_y = extra_asc + surd_h;
            let deg_bottom_y = raw_nadir_y - raise;
            let deg_top_y = deg_bottom_y - deg_h;
            let top_extra = if deg_top_y < 0.0 { -deg_top_y } else { 0.0 };
            (surd_x, top_extra, Some((deg_x, deg_top_y + top_extra)))
        } else {
            (0.0, 0.0, None)
        };

    let vinc_y = degree_top_extra + extra_asc;
    let nadir_y = vinc_y + surd_h;
    let radicand_x = degree_shift_x + surd_w + (em * 0.06);
    let radicand_top_y = vinc_y + rule_t + clearance;
    let baseline_y = radicand_top_y + rad_asc;
    let right_pad = (em * 0.10).max(rule_t * 1.5);
    let end_hook_drop = if spec.right_end_hook {
        (em * 0.22).min(surd_h * 0.30)
    } else {
        0.0
    };
    let vinc_end_x = radicand_x + rad_w + right_pad;

    // Build closed calligraphic surd outline.
    // Key anatomical landmarks (left-to-right):
    // 1. Entry serif hook on left at ~56% down the surd
    // 2. Shoulder vertex where the heavy descending stroke begins
    // 3. Sharp bottom nadir vertex at `(nadir_x, nadir_y)`
    // 4. Thin ascending diagonal stroke meeting the left edge of the vinculum seamlessly!
    let sx = degree_shift_x;
    let heavy_w = (rule_t * 2.15).clamp(1.2, em * 0.16);
    let thin_w = (rule_t * 0.92).max(MIN_RULE_PX);

    let shoulder_x = sx + surd_w * 0.24;
    let shoulder_y = vinc_y + surd_h * 0.56;
    let hook_x = sx + surd_w * 0.03;
    let hook_y = shoulder_y + surd_h * 0.085;
    let nadir_x = sx + surd_w * 0.50;
    let top_join_x = sx + surd_w;

    // Slope normal helper for consistent calligraphic thickness along diagonals.
    let (up_dx, up_dy) = (top_join_x - nadir_x, vinc_y - nadir_y);
    let up_len = up_dx.hypot(up_dy).max(1e-6);
    let up_nx = -up_dy / up_len; // points left-upward
    let up_ny = up_dx / up_len;

    let mut surd = VectorPath::with_capacity(14);
    // Start at outer top-left corner where ascending diagonal meets vinculum top.
    surd.move_to(top_join_x - thin_w * 0.65, vinc_y)
        // Outer right edge of vinculum join down to bottom of bar
        .line_to(top_join_x + rule_t * 0.35, vinc_y)
        .line_to(top_join_x + rule_t * 0.35, vinc_y + rule_t)
        // Right (outer) edge of ascending diagonal down to nadir
        .line_to(nadir_x + thin_w * 0.42, nadir_y)
        // Crisp nadir point (slight flat optical bevel so it never spikes past nadir_y)
        .line_to(nadir_x - heavy_w * 0.38, nadir_y)
        // Outer-left edge of heavy descending stroke up to shoulder
        .line_to(shoulder_x - heavy_w * 0.55, shoulder_y + rule_t * 0.65)
        // Lower edge of left entry serif hook
        .line_to(hook_x + thin_w * 0.35, hook_y + thin_w * 0.85)
        .line_to(hook_x, hook_y)
        // Upper edge of left entry serif hook to sharp shoulder crest
        .line_to(shoulder_x + heavy_w * 0.25, shoulder_y - rule_t * 0.35)
        // Inner-right edge of heavy descending stroke into the V-crotch
        .line_to(
            nadir_x + up_nx * thin_w * 0.45,
            nadir_y - heavy_w * 1.15 + up_ny * thin_w * 0.25,
        )
        // Inner-left edge of ascending diagonal up to vinculum top
        .close();

    // Build filled vinculum bar (+ optional downward right end-hook).
    let mut vinc = VectorPath::with_capacity(8);
    if spec.right_end_hook {
        vinc.move_to(top_join_x, vinc_y)
            .line_to(vinc_end_x, vinc_y)
            .line_to(vinc_end_x, vinc_y + rule_t + end_hook_drop)
            .line_to(vinc_end_x - rule_t, vinc_y + rule_t + end_hook_drop)
            .line_to(vinc_end_x - rule_t, vinc_y + rule_t)
            .line_to(top_join_x, vinc_y + rule_t)
            .close();
    } else {
        vinc = VectorPath::from_rect(top_join_x, vinc_y, vinc_end_x - top_join_x, rule_t);
    }

    let brush = PaintBrush::Solid(spec.color);
    let commands = vec![
        PaintCommand::FillPath {
            path: surd.clone(),
            fill_rule: FillRule::NonZero,
            brush: brush.clone(),
        },
        PaintCommand::FillPath {
            path: vinc.clone(),
            fill_rule: FillRule::NonZero,
            brush,
        },
    ];

    RadicalGeometry {
        surd_outline: surd,
        vinculum_path: vinc,
        commands,
        width_px: vinc_end_x.max(MIN_DIM_PX),
        height_px: (nadir_y + rule_t * 0.35).max(MIN_DIM_PX),
        baseline_y_px: baseline_y,
        surd_width_px: surd_w,
        vinculum_y_px: vinc_y,
        vinculum_thickness_px: rule_t,
        radicand_origin: (radicand_x, radicand_top_y),
        degree_origin,
    }
}

// ---------------------------------------------------------------------------
// 2. Wide Stretchy Accent Synthesizer
// ---------------------------------------------------------------------------

/// All supported pure-vector wide stretchy math accents & horizontal enclosures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WideAccentKind {
    /// Wide circumflex chevron (`\widehat`).
    WideHat,
    /// Wide calligraphic S-wave (`\widetilde`).
    WideTilde,
    /// Wide inverted chevron (`\widecheck`).
    WideCheck,
    /// Wide right-pointing vector arrow (`\overrightarrow`).
    OverRightArrow,
    /// Wide left-pointing vector arrow (`\overleftarrow`).
    OverLeftArrow,
    /// Wide double-headed horizontal arrow (`\overleftrightarrow`).
    OverLeftRightArrow,
    /// Calligraphic curly overbrace (`\overbrace`).
    OverBrace,
    /// Calligraphic curly underbrace (`\underbrace`).
    UnderBrace,
    /// Horizontal overbar (`\overline`).
    OverLine,
    /// Horizontal underbar (`\underline`).
    UnderLine,
    /// Smooth upward parenthetical arch (`\overparen` / `\arch`).
    OverArch,
}

impl WideAccentKind {
    /// All 11 wide stretchy accent kinds.
    pub const ALL: [Self; 11] = [
        Self::WideHat,
        Self::WideTilde,
        Self::WideCheck,
        Self::OverRightArrow,
        Self::OverLeftArrow,
        Self::OverLeftRightArrow,
        Self::OverBrace,
        Self::UnderBrace,
        Self::OverLine,
        Self::UnderLine,
        Self::OverArch,
    ];

    /// Returns `true` if this construct sits below its base expression rather than above.
    #[inline]
    pub const fn is_under(self) -> bool {
        matches!(self, Self::UnderBrace | Self::UnderLine)
    }

    /// Canonical LaTeX macro name.
    pub const fn latex_name(self) -> &'static str {
        match self {
            Self::WideHat => "\\widehat",
            Self::WideTilde => "\\widetilde",
            Self::WideCheck => "\\widecheck",
            Self::OverRightArrow => "\\overrightarrow",
            Self::OverLeftArrow => "\\overleftarrow",
            Self::OverLeftRightArrow => "\\overleftrightarrow",
            Self::OverBrace => "\\overbrace",
            Self::UnderBrace => "\\underbrace",
            Self::OverLine => "\\overline",
            Self::UnderLine => "\\underline",
            Self::OverArch => "\\overparen",
        }
    }
}

/// Input specification for synthesizing a wide stretchy accent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WideAccentSpec {
    pub kind: WideAccentKind,
    /// Target horizontal span of the accented base expression in CSS pixels.
    pub span_width_px: f64,
    pub color: PaintColor,
}

impl WideAccentSpec {
    pub fn new(kind: WideAccentKind, span_width_px: f64) -> Self {
        Self {
            kind,
            span_width_px,
            color: PaintColor::BLACK,
        }
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = color;
        self
    }
}

/// Synthesized wide stretchy accent geometry and Paint IR v2 commands.
#[derive(Debug, Clone)]
pub struct WideAccentGeometry {
    pub kind: WideAccentKind,
    pub paths: Vec<VectorPath>,
    pub commands: Vec<PaintCommand>,
    pub width_px: f64,
    pub height_px: f64,
    /// Recommended vertical gap between this accent and its base expression.
    pub vertical_gap_px: f64,
    /// Anchor `(x, y)` for attaching optional superscript/subscript annotations (e.g., on braces).
    pub annotation_anchor: (f64, f64),
}

impl WideAccentGeometry {
    pub fn to_layer_node(&self) -> LayerNode {
        LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Equation),
                id: None,
                label: Some(format!("vector-accent-{}", self.kind.latex_name())),
                z_order: 0,
                editor_only: false,
            }),
            children: vec![LayerNode::leaf(self.commands.clone())],
        }
    }

    pub fn to_scene_tree(&self, padding_px: f64) -> SceneLayerTree {
        wrap_commands_to_scene_tree(
            "vector-accent",
            self.width_px,
            self.height_px,
            padding_px,
            self.commands.clone(),
        )
    }
}

/// Synthesize a crisp, width-adaptive pure-vector wide stretchy accent.
pub fn synthesize_wide_accent(
    spec: &WideAccentSpec,
    metrics: &VectorConstructMetrics,
) -> WideAccentGeometry {
    let em = metrics.font_size_px;
    let w = clean_dim(spec.span_width_px).max(em * 0.45);
    let rule = metrics.overbar_rule_px.max(MIN_RULE_PX);
    let brush = PaintBrush::Solid(spec.color);

    match spec.kind {
        WideAccentKind::WideHat => {
            // Optical height grows sub-linearly (`sqrt`) so ultra-wide hats stay sleek and graceful.
            let h = (em * 0.16 + (w / em).sqrt() * em * 0.11).clamp(em * 0.22, em * 0.48);
            let apex_t = (rule * 1.65).clamp(1.0, h * 0.48);
            let tip_t = (rule * 0.72).max(MIN_RULE_PX * 0.8);
            let mid_x = w * 0.5;

            let mut p = VectorPath::with_capacity(8);
            p.move_to(0.0, h)
                .line_to(mid_x, 0.0)
                .line_to(w, h)
                .line_to(w - tip_t * 0.55, h + tip_t * 0.35)
                .line_to(mid_x, apex_t)
                .line_to(tip_t * 0.55, h + tip_t * 0.35)
                .close();

            let total_h = h + tip_t * 0.4;
            let cmd = PaintCommand::FillPath {
                path: p.clone(),
                fill_rule: FillRule::NonZero,
                brush,
            };
            WideAccentGeometry {
                kind: spec.kind,
                paths: vec![p],
                commands: vec![cmd],
                width_px: w,
                height_px: total_h,
                vertical_gap_px: metrics.overbar_gap_px * 0.85,
                annotation_anchor: (mid_x, 0.0),
            }
        }

        WideAccentKind::WideCheck => {
            // Vertically mirrored optical chevron (\widecheck).
            let h = (em * 0.16 + (w / em).sqrt() * em * 0.11).clamp(em * 0.22, em * 0.48);
            let apex_t = (rule * 1.65).clamp(1.0, h * 0.48);
            let tip_t = (rule * 0.72).max(MIN_RULE_PX * 0.8);
            let mid_x = w * 0.5;
            let total_h = h + tip_t * 0.4;

            let mut p = VectorPath::with_capacity(8);
            p.move_to(0.0, tip_t * 0.35)
                .line_to(tip_t * 0.55, 0.0)
                .line_to(mid_x, total_h - apex_t)
                .line_to(w - tip_t * 0.55, 0.0)
                .line_to(w, tip_t * 0.35)
                .line_to(mid_x, total_h)
                .close();

            let cmd = PaintCommand::FillPath {
                path: p.clone(),
                fill_rule: FillRule::NonZero,
                brush,
            };
            WideAccentGeometry {
                kind: spec.kind,
                paths: vec![p],
                commands: vec![cmd],
                width_px: w,
                height_px: total_h,
                vertical_gap_px: metrics.overbar_gap_px * 0.85,
                annotation_anchor: (mid_x, 0.0),
            }
        }

        WideAccentKind::WideTilde => {
            // Calligraphic variable-thickness S-wave (thickest at central inflection, tapered tips).
            let amp = (em * 0.14 + (w / em).sqrt() * em * 0.065).clamp(em * 0.17, em * 0.36);
            let thick = (rule * 1.65).clamp(1.0, amp * 0.55);
            let thin = (rule * 0.65).max(0.5);
            let total_h = amp * 2.0 + thick;
            let mid_y = total_h * 0.5;

            let mut p = VectorPath::with_capacity(8);
            // Upper contour left -> right
            p.move_to(0.0, mid_y + amp * 0.55 - thin * 0.5)
                .cubic_to(
                    w * 0.25,
                    mid_y - amp * 1.35 - thick * 0.35,
                    w * 0.42,
                    mid_y - amp * 0.25 - thick * 0.55,
                    w * 0.50,
                    mid_y - thick * 0.50,
                )
                .cubic_to(
                    w * 0.58,
                    mid_y + amp * 0.25 - thick * 0.35,
                    w * 0.75,
                    mid_y + amp * 0.95 - thin * 0.45,
                    w,
                    mid_y - amp * 0.55 - thin * 0.5,
                )
                // Right tip cap
                .line_to(w, mid_y - amp * 0.55 + thin * 0.5)
                // Lower contour right -> left
                .cubic_to(
                    w * 0.75,
                    mid_y + amp * 1.35 + thick * 0.35,
                    w * 0.58,
                    mid_y + amp * 0.25 + thick * 0.55,
                    w * 0.50,
                    mid_y + thick * 0.50,
                )
                .cubic_to(
                    w * 0.42,
                    mid_y - amp * 0.25 + thick * 0.35,
                    w * 0.25,
                    mid_y - amp * 0.95 + thin * 0.45,
                    0.0,
                    mid_y + amp * 0.55 + thin * 0.5,
                )
                .close();

            let cmd = PaintCommand::FillPath {
                path: p.clone(),
                fill_rule: FillRule::NonZero,
                brush,
            };
            WideAccentGeometry {
                kind: spec.kind,
                paths: vec![p],
                commands: vec![cmd],
                width_px: w,
                height_px: total_h,
                vertical_gap_px: metrics.overbar_gap_px * 0.85,
                annotation_anchor: (w * 0.5, 0.0),
            }
        }

        WideAccentKind::OverRightArrow
        | WideAccentKind::OverLeftArrow
        | WideAccentKind::OverLeftRightArrow => {
            let has_left = matches!(
                spec.kind,
                WideAccentKind::OverLeftArrow | WideAccentKind::OverLeftRightArrow
            );
            let has_right = matches!(
                spec.kind,
                WideAccentKind::OverRightArrow | WideAccentKind::OverLeftRightArrow
            );
            let head_len = (em * 0.26).min(w * 0.32).max(rule * 3.0);
            let head_half_h = (head_len * 0.62).max(rule * 2.0);
            let total_h = head_half_h * 2.0;
            let cy = head_half_h;
            let shaft_t = (rule * 0.95).max(MIN_RULE_PX);

            let shaft_x0 = if has_left { head_len * 0.65 } else { 0.0 };
            let shaft_x1 = if has_right { w - head_len * 0.65 } else { w };

            let mut paths = Vec::new();
            let mut cmds = Vec::new();

            if shaft_x1 > shaft_x0 {
                let shaft = VectorPath::from_rect(
                    shaft_x0,
                    cy - shaft_t * 0.5,
                    shaft_x1 - shaft_x0,
                    shaft_t,
                );
                cmds.push(PaintCommand::FillPath {
                    path: shaft.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: brush.clone(),
                });
                paths.push(shaft);
            }

            if has_right {
                // Calligraphic barbed right arrowhead
                let mut rh = VectorPath::with_capacity(6);
                rh.move_to(w, cy)
                    .quad_to(
                        w - head_len * 0.55,
                        cy - head_half_h * 0.35,
                        w - head_len,
                        cy - head_half_h,
                    )
                    .line_to(w - head_len * 0.72, cy)
                    .line_to(w - head_len, cy + head_half_h)
                    .quad_to(w - head_len * 0.55, cy + head_half_h * 0.35, w, cy)
                    .close();
                cmds.push(PaintCommand::FillPath {
                    path: rh.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: brush.clone(),
                });
                paths.push(rh);
            }

            if has_left {
                // Calligraphic barbed left arrowhead
                let mut lh = VectorPath::with_capacity(6);
                lh.move_to(0.0, cy)
                    .quad_to(
                        head_len * 0.55,
                        cy - head_half_h * 0.35,
                        head_len,
                        cy - head_half_h,
                    )
                    .line_to(head_len * 0.72, cy)
                    .line_to(head_len, cy + head_half_h)
                    .quad_to(head_len * 0.55, cy + head_half_h * 0.35, 0.0, cy)
                    .close();
                cmds.push(PaintCommand::FillPath {
                    path: lh.clone(),
                    fill_rule: FillRule::NonZero,
                    brush,
                });
                paths.push(lh);
            }

            WideAccentGeometry {
                kind: spec.kind,
                paths,
                commands: cmds,
                width_px: w,
                height_px: total_h,
                vertical_gap_px: metrics.overbar_gap_px * 0.9,
                annotation_anchor: (w * 0.5, 0.0),
            }
        }

        WideAccentKind::OverBrace | WideAccentKind::UnderBrace => {
            let over = spec.kind == WideAccentKind::OverBrace;
            let brace_h = (em * 0.34 + (w / em).sqrt() * em * 0.04).clamp(em * 0.32, em * 0.58);
            let arm_thick = (rule * 1.45).clamp(1.0, brace_h * 0.28);
            let tip_r = (brace_h * 0.50).min(w * 0.20).max(em * 0.14);
            let mid_x = w * 0.5;

            // Construct a symmetric calligraphic curly brace pointing toward `cusp_y`
            // from base tips at `tip_y`.
            let (tip_y, cusp_y, dir) = if over {
                (brace_h, 0.0, -1.0) // tips at bottom (y=brace_h), cusp at top (y=0)
            } else {
                (0.0, brace_h, 1.0) // tips at top (y=0), cusp at bottom (y=brace_h)
            };
            let arm_outer_y = tip_y + dir * (brace_h * 0.50 + arm_thick * 0.5);
            let arm_inner_y = tip_y + dir * (brace_h * 0.50 - arm_thick * 0.5);

            let mut p = VectorPath::with_capacity(14);
            // Outer contour: left tip -> left curve -> left arm -> central cusp -> right arm -> right tip
            p.move_to(0.0, tip_y)
                .cubic_to(
                    0.0,
                    arm_outer_y - dir * (brace_h * 0.10),
                    tip_r * 0.45,
                    arm_outer_y,
                    tip_r,
                    arm_outer_y,
                )
                .line_to((mid_x - tip_r).max(tip_r), arm_outer_y)
                .cubic_to(
                    mid_x - tip_r * 0.35,
                    arm_outer_y,
                    mid_x,
                    cusp_y - dir * (brace_h * 0.14),
                    mid_x,
                    cusp_y,
                )
                .cubic_to(
                    mid_x,
                    cusp_y - dir * (brace_h * 0.14),
                    mid_x + tip_r * 0.35,
                    arm_outer_y,
                    (mid_x + tip_r).min(w - tip_r),
                    arm_outer_y,
                )
                .line_to(w - tip_r, arm_outer_y)
                .cubic_to(
                    w - tip_r * 0.45,
                    arm_outer_y,
                    w,
                    arm_outer_y - dir * (brace_h * 0.10),
                    w,
                    tip_y,
                )
                // Inner contour returning right -> center -> left (creates calligraphic thickening along arms)
                .cubic_to(
                    w - tip_r * 0.12,
                    arm_inner_y - dir * (brace_h * 0.12),
                    w - tip_r * 0.45,
                    arm_inner_y,
                    w - tip_r,
                    arm_inner_y,
                )
                .line_to((mid_x + tip_r).min(w - tip_r), arm_inner_y)
                .cubic_to(
                    mid_x + tip_r * 0.30,
                    arm_inner_y,
                    mid_x + arm_thick * 0.25,
                    cusp_y - dir * (brace_h * 0.34),
                    mid_x,
                    cusp_y - dir * (arm_thick * 1.15),
                )
                .cubic_to(
                    mid_x - arm_thick * 0.25,
                    cusp_y - dir * (brace_h * 0.34),
                    mid_x - tip_r * 0.30,
                    arm_inner_y,
                    (mid_x - tip_r).max(tip_r),
                    arm_inner_y,
                )
                .line_to(tip_r, arm_inner_y)
                .cubic_to(
                    tip_r * 0.45,
                    arm_inner_y,
                    tip_r * 0.12,
                    arm_inner_y - dir * (brace_h * 0.12),
                    0.0,
                    tip_y,
                )
                .close();

            let cmd = PaintCommand::FillPath {
                path: p.clone(),
                fill_rule: FillRule::NonZero,
                brush,
            };
            let gap = if over {
                metrics.overbar_gap_px * 0.9
            } else {
                metrics.underbar_gap_px * 0.9
            };
            WideAccentGeometry {
                kind: spec.kind,
                paths: vec![p],
                commands: vec![cmd],
                width_px: w,
                height_px: brace_h,
                vertical_gap_px: gap,
                annotation_anchor: (mid_x, cusp_y),
            }
        }

        WideAccentKind::OverLine => {
            let t = metrics.overbar_rule_px.max(MIN_RULE_PX);
            let extra = metrics.overbar_extra_ascender_px;
            let bar = VectorPath::from_rect(0.0, extra, w, t);
            let cmd = PaintCommand::FillPath {
                path: bar.clone(),
                fill_rule: FillRule::NonZero,
                brush,
            };
            WideAccentGeometry {
                kind: spec.kind,
                paths: vec![bar],
                commands: vec![cmd],
                width_px: w,
                height_px: extra + t,
                vertical_gap_px: metrics.overbar_gap_px,
                annotation_anchor: (w * 0.5, extra),
            }
        }

        WideAccentKind::UnderLine => {
            let t = metrics.underbar_rule_px.max(MIN_RULE_PX);
            let extra = metrics.underbar_extra_descender_px;
            let bar = VectorPath::from_rect(0.0, 0.0, w, t);
            let cmd = PaintCommand::FillPath {
                path: bar.clone(),
                fill_rule: FillRule::NonZero,
                brush,
            };
            WideAccentGeometry {
                kind: spec.kind,
                paths: vec![bar],
                commands: vec![cmd],
                width_px: w,
                height_px: t + extra,
                vertical_gap_px: metrics.underbar_gap_px,
                annotation_anchor: (w * 0.5, t + extra),
            }
        }

        WideAccentKind::OverArch => {
            let h = (em * 0.18 + (w / em).sqrt() * em * 0.07).clamp(em * 0.20, em * 0.42);
            let thick = (rule * 1.45).clamp(1.0, h * 0.45);
            let mut p = VectorPath::with_capacity(6);
            p.move_to(0.0, h)
                .cubic_to(w * 0.22, -h * 0.12, w * 0.78, -h * 0.12, w, h)
                .line_to(w - rule * 0.5, h)
                .cubic_to(
                    w * 0.76,
                    thick + h * 0.04,
                    w * 0.24,
                    thick + h * 0.04,
                    rule * 0.5,
                    h,
                )
                .close();
            let cmd = PaintCommand::FillPath {
                path: p.clone(),
                fill_rule: FillRule::NonZero,
                brush,
            };
            WideAccentGeometry {
                kind: spec.kind,
                paths: vec![p],
                commands: vec![cmd],
                width_px: w,
                height_px: h,
                vertical_gap_px: metrics.overbar_gap_px * 0.85,
                annotation_anchor: (w * 0.5, 0.0),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Scalable Big Operator Synthesizer (∫, ∑, ∏, ∐, ⋃, ⋂, ⨁, ⨂)
// ---------------------------------------------------------------------------

/// Scalable big mathematical operator kinds synthesized as pure vector outlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BigOperatorKind {
    Integral,
    DoubleIntegral,
    TripleIntegral,
    ContourIntegral,
    SurfaceIntegral,
    Summation,
    Product,
    Coproduct,
    BigCup,
    BigCap,
    BigOplus,
    BigOtimes,
}

impl BigOperatorKind {
    /// All 12 scalable big operator kinds.
    pub const ALL: [Self; 12] = [
        Self::Integral,
        Self::DoubleIntegral,
        Self::TripleIntegral,
        Self::ContourIntegral,
        Self::SurfaceIntegral,
        Self::Summation,
        Self::Product,
        Self::Coproduct,
        Self::BigCup,
        Self::BigCap,
        Self::BigOplus,
        Self::BigOtimes,
    ];

    /// Classify a Unicode math operator glyph into a [`BigOperatorKind`], if supported.
    pub fn from_symbol(sym: &str) -> Option<Self> {
        match sym {
            "∫" => Some(Self::Integral),
            "∬" => Some(Self::DoubleIntegral),
            "∭" => Some(Self::TripleIntegral),
            "∮" => Some(Self::ContourIntegral),
            "∯" => Some(Self::SurfaceIntegral),
            "∑" => Some(Self::Summation),
            "∏" => Some(Self::Product),
            "∐" => Some(Self::Coproduct),
            "⋃" => Some(Self::BigCup),
            "⋂" => Some(Self::BigCap),
            "⨁" => Some(Self::BigOplus),
            "⨂" => Some(Self::BigOtimes),
            _ => None,
        }
    }

    /// Returns `true` for integral-family operators (slanted side-limits by TeX convention).
    #[inline]
    pub const fn is_integral(self) -> bool {
        matches!(
            self,
            Self::Integral
                | Self::DoubleIntegral
                | Self::TripleIntegral
                | Self::ContourIntegral
                | Self::SurfaceIntegral
        )
    }

    /// Canonical Unicode symbol.
    pub const fn unicode_glyph(self) -> &'static str {
        match self {
            Self::Integral => "∫",
            Self::DoubleIntegral => "∬",
            Self::TripleIntegral => "∭",
            Self::ContourIntegral => "∮",
            Self::SurfaceIntegral => "∯",
            Self::Summation => "∑",
            Self::Product => "∏",
            Self::Coproduct => "∐",
            Self::BigCup => "⋃",
            Self::BigCap => "⋂",
            Self::BigOplus => "⨁",
            Self::BigOtimes => "⨂",
        }
    }
}

/// Input specification for synthesizing a scalable pure-vector big operator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BigOperatorSpec {
    pub kind: BigOperatorKind,
    /// Optional explicit target height in CSS pixels (if `None`, uses display/text default).
    pub target_height_px: Option<f64>,
    pub display_style: bool,
    pub color: PaintColor,
}

impl BigOperatorSpec {
    pub fn new(kind: BigOperatorKind, display_style: bool) -> Self {
        Self {
            kind,
            target_height_px: None,
            display_style,
            color: PaintColor::BLACK,
        }
    }

    pub fn with_height(mut self, height_px: f64) -> Self {
        self.target_height_px = Some(clean_dim(height_px));
        self
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = color;
        self
    }
}

/// Synthesized big operator geometry, optical italic correction, limit anchors, and Paint IR v2 commands.
#[derive(Debug, Clone)]
pub struct BigOperatorGeometry {
    pub kind: BigOperatorKind,
    pub paths: Vec<VectorPath>,
    pub commands: Vec<PaintCommand>,
    pub width_px: f64,
    pub height_px: f64,
    /// Baseline y-coordinate measured downward from `y = 0` (placed so math axis bisects glyph).
    pub baseline_y_px: f64,
    /// Vertical center math-axis coordinate (`height_px * 0.5`).
    pub math_axis_y_px: f64,
    /// Optical italic correction in CSS pixels (non-zero for slanted integrals).
    pub italic_correction_px: f64,
    /// Center-bottom anchor `(x, y)` for upper limit placement.
    pub upper_limit_anchor: (f64, f64),
    /// Center-top anchor `(x, y)` for lower limit placement.
    pub lower_limit_anchor: (f64, f64),
}

impl BigOperatorGeometry {
    pub fn to_layer_node(&self) -> LayerNode {
        LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Equation),
                id: None,
                label: Some(format!("vector-bigop-{}", self.kind.unicode_glyph())),
                z_order: 0,
                editor_only: false,
            }),
            children: vec![LayerNode::leaf(self.commands.clone())],
        }
    }

    pub fn to_scene_tree(&self, padding_px: f64) -> SceneLayerTree {
        wrap_commands_to_scene_tree(
            "vector-bigop",
            self.width_px,
            self.height_px,
            padding_px,
            self.commands.clone(),
        )
    }
}

/// Build a single calligraphic integral stroke (`∫`) shifted horizontally by `offset_x`.
fn build_single_integral_path(offset_x: f64, single_w: f64, h: f64) -> VectorPath {
    // Slanted S-curve with teardrop bulbs at upper-right and lower-left terminals.
    let stem_w = (single_w * 0.21).max(1.25);
    let bulb_r = (stem_w * 0.78).max(1.0);
    let x0 = offset_x;

    let top_x = x0 + single_w * 0.84;
    let top_y = bulb_r * 1.1;
    let bot_x = x0 + single_w * 0.16;
    let bot_y = h - bulb_r * 1.1;
    let mid_x = x0 + single_w * 0.50;
    let mid_y = h * 0.50;

    let mut p = VectorPath::with_capacity(14);
    // Start at top-right bulb crest
    p.move_to(top_x, top_y - bulb_r)
        // Upper right bulb curl
        .cubic_to(
            top_x + bulb_r * 1.1,
            top_y - bulb_r * 0.9,
            top_x + bulb_r * 1.0,
            top_y + bulb_r * 1.1,
            top_x - bulb_r * 0.35,
            top_y + bulb_r * 0.95,
        )
        // Right/inner upper curve descending into center stem
        .cubic_to(
            x0 + single_w * 0.68,
            h * 0.12,
            mid_x + stem_w * 0.62,
            h * 0.28,
            mid_x + stem_w * 0.50,
            mid_y,
        )
        // Right/outer lower curve sweeping to bottom-left bulb
        .cubic_to(
            mid_x + stem_w * 0.38,
            h * 0.74,
            x0 + single_w * 0.44,
            h * 0.96,
            bot_x + bulb_r * 0.10,
            bot_y + bulb_r,
        )
        // Lower-left bulb curl
        .cubic_to(
            bot_x - bulb_r * 1.1,
            bot_y + bulb_r * 0.9,
            bot_x - bulb_r * 1.0,
            bot_y - bulb_r * 1.1,
            bot_x + bulb_r * 0.35,
            bot_y - bulb_r * 0.95,
        )
        // Left/inner lower curve ascending to center stem
        .cubic_to(
            x0 + single_w * 0.32,
            h * 0.88,
            mid_x - stem_w * 0.62,
            h * 0.72,
            mid_x - stem_w * 0.50,
            mid_y,
        )
        // Left/outer upper curve sweeping back to top-right bulb crest
        .cubic_to(
            mid_x - stem_w * 0.38,
            h * 0.26,
            x0 + single_w * 0.56,
            h * 0.04,
            top_x,
            top_y - bulb_r,
        )
        .close();
    p
}

/// Synthesize a scalable pure-vector big mathematical operator (`∫`, `∑`, `∏`, etc.).
pub fn synthesize_big_operator(
    spec: &BigOperatorSpec,
    metrics: &VectorConstructMetrics,
) -> BigOperatorGeometry {
    let em = metrics.font_size_px;
    let default_h = if spec.display_style {
        if spec.kind.is_integral() {
            (metrics.display_operator_min_height_px * 1.38).max(em * 2.15)
        } else {
            metrics.display_operator_min_height_px.max(em * 1.55)
        }
    } else if spec.kind.is_integral() {
        em * 1.42
    } else {
        em * 1.18
    };
    let h = spec
        .target_height_px
        .map_or(default_h, |t| t.max(em * 0.95));
    let axis_y = h * 0.5;
    let baseline_y = axis_y + metrics.axis_height_px;
    let brush = PaintBrush::Solid(spec.color);
    let rule = metrics.rule_thickness_px.max(MIN_RULE_PX);

    match spec.kind {
        BigOperatorKind::Integral
        | BigOperatorKind::DoubleIntegral
        | BigOperatorKind::TripleIntegral
        | BigOperatorKind::ContourIntegral
        | BigOperatorKind::SurfaceIntegral => {
            let count = match spec.kind {
                BigOperatorKind::DoubleIntegral | BigOperatorKind::SurfaceIntegral => 2usize,
                BigOperatorKind::TripleIntegral => 3usize,
                _ => 1usize,
            };
            let has_loop = matches!(
                spec.kind,
                BigOperatorKind::ContourIntegral | BigOperatorKind::SurfaceIntegral
            );

            let single_w = (h * 0.34).clamp(em * 0.45, h * 0.44);
            let step = single_w * 0.62;
            let total_w = single_w + step * ((count - 1) as f64);

            let mut paths = Vec::with_capacity(count + usize::from(has_loop));
            let mut cmds = Vec::with_capacity(count + usize::from(has_loop));

            for i in 0..count {
                let p = build_single_integral_path(step * (i as f64), single_w, h);
                cmds.push(PaintCommand::FillPath {
                    path: p.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: brush.clone(),
                });
                paths.push(p);
            }

            if has_loop {
                let cx = total_w * 0.50;
                let cy = h * 0.50;
                let rx = if count == 2 {
                    single_w * 0.66
                } else {
                    single_w * 0.36
                };
                let ry = single_w * 0.36;
                let loop_path = VectorPath::from_ellipse(cx, cy, rx, ry);
                let stroke = StrokeStyle {
                    width: (rule * 1.15).max(1.0),
                    dash_array: Vec::new(),
                    dash_offset: 0.0,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    miter_limit: 4.0,
                };
                cmds.push(PaintCommand::StrokePath {
                    path: loop_path.clone(),
                    stroke,
                    color: spec.color,
                });
                paths.push(loop_path);
            }

            let italic_corr = single_w * 0.32;
            BigOperatorGeometry {
                kind: spec.kind,
                paths,
                commands: cmds,
                width_px: total_w,
                height_px: h,
                baseline_y_px: baseline_y,
                math_axis_y_px: axis_y,
                italic_correction_px: italic_corr,
                upper_limit_anchor: (total_w + italic_corr * 0.35, 0.0),
                lower_limit_anchor: (total_w - single_w * 0.35, h),
            }
        }

        BigOperatorKind::Summation => {
            // Classic TeX / STIX serifed capital Sigma (∑) with calligraphic bar weights.
            let w = (h * 0.74).max(em * 0.85);
            let bar_t = (h * 0.075).max(rule * 1.25);
            let diag_heavy = (h * 0.095).max(rule * 1.6);
            let diag_thin = (h * 0.048).max(rule * 0.9);
            let serif_h = h * 0.16;
            let serif_w = (w * 0.065).max(bar_t * 0.75);
            let mid_x = w * 0.44;
            let mid_y = h * 0.50;

            let mut p = VectorPath::with_capacity(18);
            p.move_to(0.0, 0.0)
                // Top horizontal bar
                .line_to(w, 0.0)
                // Upper-right calligraphic hanging serif
                .line_to(w, serif_h)
                .line_to(w - serif_w, serif_h)
                .cubic_to(
                    w - serif_w * 1.4,
                    bar_t * 1.15,
                    w * 0.86,
                    bar_t,
                    w * 0.74,
                    bar_t,
                )
                // Inner top bar to inner-top vertex
                .line_to(diag_heavy * 1.25, bar_t)
                // Inner-right side of upper heavy diagonal down to center crotch
                .line_to(mid_x + diag_heavy * 0.45, mid_y)
                // Inner-right side of lower thin diagonal down to bottom bar
                .line_to(diag_thin * 2.2, h - bar_t)
                // Inner bottom bar to lower-right rising serif
                .line_to(w * 0.76, h - bar_t)
                .cubic_to(
                    w * 0.88,
                    h - bar_t,
                    w - serif_w * 1.4,
                    h - bar_t * 1.15,
                    w - serif_w,
                    h - serif_h,
                )
                .line_to(w, h - serif_h)
                .line_to(w, h)
                // Bottom outer edge
                .line_to(0.0, h)
                .line_to(0.0, h - bar_t * 0.7)
                // Outer lower diagonal ascending to center apex
                .line_to(mid_x - diag_heavy * 0.55, mid_y + diag_thin * 0.25)
                // Outer upper diagonal ascending back to top-left
                .line_to(0.0, bar_t * 0.7)
                .close();

            let cmd = PaintCommand::FillPath {
                path: p.clone(),
                fill_rule: FillRule::NonZero,
                brush,
            };
            BigOperatorGeometry {
                kind: spec.kind,
                paths: vec![p],
                commands: vec![cmd],
                width_px: w,
                height_px: h,
                baseline_y_px: baseline_y,
                math_axis_y_px: axis_y,
                italic_correction_px: 0.0,
                upper_limit_anchor: (w * 0.5, -metrics.upper_limit_gap_px),
                lower_limit_anchor: (w * 0.5, h + metrics.lower_limit_gap_px),
            }
        }

        BigOperatorKind::Product | BigOperatorKind::Coproduct => {
            // Serifed capital Pi (∏) or inverted Coproduct (∐) with bracketed optical feet.
            let inverted = spec.kind == BigOperatorKind::Coproduct;
            let w = (h * 0.78).max(em * 0.88);
            let bar_t = (h * 0.072).max(rule * 1.2);
            let stem_w = (w * 0.125).max(rule * 1.6);
            let foot_ext = w * 0.10;
            let foot_t = bar_t * 0.85;
            let lx = foot_ext;
            let rx = w - foot_ext - stem_w;

            let mut p = VectorPath::with_capacity(20);
            if !inverted {
                // Top bar spanning full width
                p.move_to(0.0, 0.0)
                    .line_to(w, 0.0)
                    .line_to(w, bar_t)
                    // Right pillar outer side down to right foot
                    .line_to(rx + stem_w, bar_t)
                    .line_to(rx + stem_w, h - foot_t)
                    .line_to(w, h - foot_t)
                    .line_to(w, h)
                    .line_to(rx - foot_ext * 0.7, h)
                    .line_to(rx - foot_ext * 0.7, h - foot_t)
                    .line_to(rx, h - foot_t)
                    // Right pillar inner side up to crossbar
                    .line_to(rx, bar_t)
                    // Crossbar underside to left pillar inner side
                    .line_to(lx + stem_w, bar_t)
                    .line_to(lx + stem_w, h - foot_t)
                    .line_to(lx + stem_w + foot_ext * 0.7, h - foot_t)
                    .line_to(lx + stem_w + foot_ext * 0.7, h)
                    .line_to(0.0, h)
                    .line_to(0.0, h - foot_t)
                    .line_to(lx, h - foot_t)
                    .line_to(lx, bar_t)
                    .line_to(0.0, bar_t)
                    .close();
            } else {
                // Vertically mirrored coproduct (∐)
                p.move_to(0.0, h)
                    .line_to(w, h)
                    .line_to(w, h - bar_t)
                    .line_to(rx + stem_w, h - bar_t)
                    .line_to(rx + stem_w, foot_t)
                    .line_to(w, foot_t)
                    .line_to(w, 0.0)
                    .line_to(rx - foot_ext * 0.7, 0.0)
                    .line_to(rx - foot_ext * 0.7, foot_t)
                    .line_to(rx, foot_t)
                    .line_to(rx, h - bar_t)
                    .line_to(lx + stem_w, h - bar_t)
                    .line_to(lx + stem_w, foot_t)
                    .line_to(lx + stem_w + foot_ext * 0.7, foot_t)
                    .line_to(lx + stem_w + foot_ext * 0.7, 0.0)
                    .line_to(0.0, 0.0)
                    .line_to(0.0, foot_t)
                    .line_to(lx, foot_t)
                    .line_to(lx, h - bar_t)
                    .line_to(0.0, h - bar_t)
                    .close();
            }

            let cmd = PaintCommand::FillPath {
                path: p.clone(),
                fill_rule: FillRule::NonZero,
                brush,
            };
            BigOperatorGeometry {
                kind: spec.kind,
                paths: vec![p],
                commands: vec![cmd],
                width_px: w,
                height_px: h,
                baseline_y_px: baseline_y,
                math_axis_y_px: axis_y,
                italic_correction_px: 0.0,
                upper_limit_anchor: (w * 0.5, -metrics.upper_limit_gap_px),
                lower_limit_anchor: (w * 0.5, h + metrics.lower_limit_gap_px),
            }
        }

        BigOperatorKind::BigCup | BigOperatorKind::BigCap => {
            let is_cup = spec.kind == BigOperatorKind::BigCup;
            let w = (h * 0.68).max(em * 0.78);
            let stroke_w = (h * 0.075).max(rule * 1.25);
            let pad = stroke_w * 0.5;
            let rx = (w - stroke_w) * 0.5;
            let arc_h = (h * 0.42).min(rx * 1.15);

            let mut p = VectorPath::with_capacity(6);
            if is_cup {
                // U-shaped union curve
                let y_join = h - pad - arc_h;
                p.move_to(pad, pad)
                    .line_to(pad, y_join)
                    .cubic_to(
                        pad,
                        h - pad + arc_h * 0.28,
                        w - pad,
                        h - pad + arc_h * 0.28,
                        w - pad,
                        y_join,
                    )
                    .line_to(w - pad, pad);
            } else {
                // Inverted U intersection curve
                let y_join = pad + arc_h;
                p.move_to(pad, h - pad)
                    .line_to(pad, y_join)
                    .cubic_to(
                        pad,
                        pad - arc_h * 0.28,
                        w - pad,
                        pad - arc_h * 0.28,
                        w - pad,
                        y_join,
                    )
                    .line_to(w - pad, h - pad);
            }

            let stroke = StrokeStyle {
                width: stroke_w,
                dash_array: Vec::new(),
                dash_offset: 0.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            };
            let cmd = PaintCommand::StrokePath {
                path: p.clone(),
                stroke,
                color: spec.color,
            };
            BigOperatorGeometry {
                kind: spec.kind,
                paths: vec![p],
                commands: vec![cmd],
                width_px: w,
                height_px: h,
                baseline_y_px: baseline_y,
                math_axis_y_px: axis_y,
                italic_correction_px: 0.0,
                upper_limit_anchor: (w * 0.5, -metrics.upper_limit_gap_px),
                lower_limit_anchor: (w * 0.5, h + metrics.lower_limit_gap_px),
            }
        }

        BigOperatorKind::BigOplus | BigOperatorKind::BigOtimes => {
            let stroke_w = (h * 0.068).max(rule * 1.15);
            let r = (h - stroke_w) * 0.5;
            let cx = h * 0.5;
            let cy = h * 0.5;

            let circle = VectorPath::from_ellipse(cx, cy, r, r);
            let stroke = StrokeStyle {
                width: stroke_w,
                dash_array: Vec::new(),
                dash_offset: 0.0,
                cap: LineCap::Butt,
                join: LineJoin::Miter,
                miter_limit: 4.0,
            };

            let mut cross = VectorPath::with_capacity(4);
            if spec.kind == BigOperatorKind::BigOplus {
                cross
                    .move_to(cx - r, cy)
                    .line_to(cx + r, cy)
                    .move_to(cx, cy - r)
                    .line_to(cx, cy + r);
            } else {
                let d = r * (PI * 0.25).cos();
                cross
                    .move_to(cx - d, cy - d)
                    .line_to(cx + d, cy + d)
                    .move_to(cx + d, cy - d)
                    .line_to(cx - d, cy + d);
            }

            let cmds = vec![
                PaintCommand::StrokePath {
                    path: circle.clone(),
                    stroke: stroke.clone(),
                    color: spec.color,
                },
                PaintCommand::StrokePath {
                    path: cross.clone(),
                    stroke,
                    color: spec.color,
                },
            ];

            BigOperatorGeometry {
                kind: spec.kind,
                paths: vec![circle, cross],
                commands: cmds,
                width_px: h,
                height_px: h,
                baseline_y_px: baseline_y,
                math_axis_y_px: axis_y,
                italic_correction_px: 0.0,
                upper_limit_anchor: (cx, -metrics.upper_limit_gap_px),
                lower_limit_anchor: (cx, h + metrics.lower_limit_gap_px),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Paint IR v2 Scene Tree & Command Translation Helpers
// ---------------------------------------------------------------------------

/// Translate every coordinate in a slice of [`PaintCommand`]s by `(dx, dy)`.
pub fn translate_paint_commands(cmds: &[PaintCommand], dx: f64, dy: f64) -> Vec<PaintCommand> {
    let tx = clean_coord(dx);
    let ty = clean_coord(dy);
    if tx.abs() <= 1e-9 && ty.abs() <= 1e-9 {
        return cmds.to_vec();
    }
    let m = Transform2D::translate(tx, ty);
    cmds.iter()
        .map(|cmd| match cmd {
            PaintCommand::FillRect { rect, brush } => PaintCommand::FillRect {
                rect: RectPx {
                    x: rect.x + tx,
                    y: rect.y + ty,
                    width: rect.width,
                    height: rect.height,
                },
                brush: brush.clone(),
            },
            PaintCommand::StrokeRect {
                rect,
                stroke,
                color,
            } => PaintCommand::StrokeRect {
                rect: RectPx {
                    x: rect.x + tx,
                    y: rect.y + ty,
                    width: rect.width,
                    height: rect.height,
                },
                stroke: stroke.clone(),
                color: *color,
            },
            PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke,
                color,
                border_style,
            } => PaintCommand::StrokeLine {
                x1: x1 + tx,
                y1: y1 + ty,
                x2: x2 + tx,
                y2: y2 + ty,
                stroke: stroke.clone(),
                color: *color,
                border_style: *border_style,
            },
            PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            } => PaintCommand::DrawEllipse {
                cx: cx + tx,
                cy: cy + ty,
                rx: *rx,
                ry: *ry,
                fill: fill.clone(),
                stroke: stroke.clone(),
            },
            PaintCommand::FillPath {
                path,
                fill_rule,
                brush,
            } => PaintCommand::FillPath {
                path: path.transform(&m),
                fill_rule: *fill_rule,
                brush: brush.clone(),
            },
            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } => PaintCommand::StrokePath {
                path: path.transform(&m),
                stroke: stroke.clone(),
                color: *color,
            },
            PaintCommand::DrawText {
                x,
                y,
                text,
                font_family,
                font_resource_id,
                font_size_px,
                bold,
                italic,
                color,
                width_px,
                ratio_percent,
                spacing_percent,
                decorations,
                source_id,
                editor_only,
            } => PaintCommand::DrawText {
                x: x + tx,
                y: y + ty,
                text: text.clone(),
                font_family: font_family.clone(),
                font_resource_id: *font_resource_id,
                font_size_px: *font_size_px,
                bold: *bold,
                italic: *italic,
                color: *color,
                width_px: *width_px,
                ratio_percent: *ratio_percent,
                spacing_percent: *spacing_percent,
                decorations: decorations.clone(),
                source_id: *source_id,
                editor_only: *editor_only,
            },
            PaintCommand::DrawGlyphOutline {
                x,
                y,
                path,
                fill,
                stroke,
            } => PaintCommand::DrawGlyphOutline {
                x: x + tx,
                y: y + ty,
                path: path.transform(&m),
                fill: *fill,
                stroke: stroke.clone(),
            },
            other => other.clone(),
        })
        .collect()
}

/// Sanitize a [`VectorPath`] so every coordinate is guaranteed finite.
pub fn sanitize_vector_path(path: &VectorPath) -> VectorPath {
    let verbs = path
        .verbs
        .iter()
        .map(|&v| match v {
            PathVerb::MoveTo { x, y } => PathVerb::MoveTo {
                x: clean_coord(x),
                y: clean_coord(y),
            },
            PathVerb::LineTo { x, y } => PathVerb::LineTo {
                x: clean_coord(x),
                y: clean_coord(y),
            },
            PathVerb::QuadTo { x1, y1, x, y } => PathVerb::QuadTo {
                x1: clean_coord(x1),
                y1: clean_coord(y1),
                x: clean_coord(x),
                y: clean_coord(y),
            },
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => PathVerb::CubicTo {
                x1: clean_coord(x1),
                y1: clean_coord(y1),
                x2: clean_coord(x2),
                y2: clean_coord(y2),
                x: clean_coord(x),
                y: clean_coord(y),
            },
            PathVerb::Close => PathVerb::Close,
        })
        .collect();
    VectorPath::from_verbs(verbs)
}

/// Helper to emit a horizontal stroke line command (e.g., for fraction bars or rules).
pub fn horizontal_rule_command(
    x: f64,
    y: f64,
    width: f64,
    thickness: f64,
    color: PaintColor,
) -> PaintCommand {
    let sx = clean_coord(x);
    let sy = clean_coord(y);
    let sw = clean_dim(width);
    let st = clean_dim(thickness).max(MIN_RULE_PX);
    PaintCommand::StrokeLine {
        x1: sx,
        y1: sy,
        x2: sx + sw,
        y2: sy,
        stroke: StrokeStyle::solid(st),
        color,
        border_style: BorderLineStyle::Solid,
    }
}

/// Wrap a flat vector of [`PaintCommand`]s into a valid, padded Paint IR v2 [`SceneLayerTree`].
pub fn wrap_commands_to_scene_tree(
    label: &str,
    content_width_px: f64,
    content_height_px: f64,
    padding_px: f64,
    commands: Vec<PaintCommand>,
) -> SceneLayerTree {
    let pad = clean_dim(padding_px);
    let total_w = (clean_dim(content_width_px) + 2.0 * pad).max(MIN_DIM_PX);
    let total_h = (clean_dim(content_height_px) + 2.0 * pad).max(MIN_DIM_PX);
    let mut tree = SceneLayerTree::new(0, total_w, total_h);

    let transform = if pad > 1e-9 {
        Some(Transform2D::translate(pad, pad))
    } else {
        None
    };

    let group = LayerNode::Group {
        transform,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Equation),
            id: None,
            label: Some(label.to_string()),
            z_order: 0,
            editor_only: false,
        }),
        children: vec![LayerNode::leaf(commands)],
    };

    tree.push_node(PaintPlane::FlowContent, group);
    tree
}
