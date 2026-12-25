//! Wave 20 Advanced Mathematical Typesetting & Multi-Syntax Engine (`render_pro2`).
//!
//! Unifies four subsystems into a single validated Paint IR v2 rendering pipeline:
//! - [`opentype_math_table`]: Complete pure-Rust OpenType `MATH` v1.0 binary table parser,
//!   serializer, SFNT extractor, and builder covering all 56 `MathConstants`, `DeviceTable` /
//!   `VariationIndex`, `MathGlyphInfo` (italics correction, top accent attachment, extended
//!   shapes, and 4-corner staircase `MathKernInfo` cut-in kerning), and `MathVariants`
//!   (vertical & horizontal optical size variants + `GlyphAssembly` connector-overlap solver).
//! - [`vector_constructs`]: Pure-vector mathematical construct synthesizer for fonts without
//!   `MATH` glyphs — calligraphic optical radical surds (`√` / `ⁿ√`), 11 wide stretchy accents
//!   (`\widehat`, `\widetilde`, `\overrightarrow`, `\overleftarrow`, `\overleftrightarrow`,
//!   `\overbrace`, `\underbrace`, `\overline`, `\underline`, `\widecheck`, `\overparen`),
//!   and 12 scalable big operators (`∫`, `∬`, `∭`, `∮`, `∯`, `∑`, `∏`, `∐`, `⋃`, `⋂`, `⨁`, `⨂`).
//! - [`eq_line_wrapper`]: Narrow-column equation line-wrapper & breakpoint scorer implementing
//!   TeX / MathML 3 `linebreak` operator penalties, nesting depth penalties, Hancom / Korean /
//!   ISO 80000-2 operator duplication, and `=` / hanging-indent / `multline` alignment.
//! - [`multi_syntax_bridge`]: Bidirectional **Hancom EqEdit ↔ Typst Math ↔ AsciiMath ↔ SymPy/Python**
//!   AST converter, normalizer, and executable SymPy script generator.
//!
//! 100% pure Rust Edition 2024, zero `unsafe`, zero `std::time` (fully `wasm32`-safe).

pub mod eq_line_wrapper;
pub mod multi_syntax_bridge;
pub mod opentype_math_table;
pub mod vector_constructs;

#[cfg(test)]
mod tests;

use crate::error::Result;
use crate::paint::{
    BlendMode, GroupMetadata, LayerNode, PaintBrush, PaintColor, PaintCommand, PaintPlane,
    PaintValidationReport, SceneLayerTree, SemanticRole, Transform2D, paint_ops_to_commands,
    validate_scene_tree,
};
use crate::renderer::equation::bridge::ast_to_eqedit;
use crate::renderer::equation::visual_pro::{MathStyle, layout_node_tex};
use crate::renderer::equation::{EqDecoration, EqFontStyle, EqNode};
use crate::units::RectPx;

pub use eq_line_wrapper::{
    BreakCandidate, BreakOpClass, BreakPenaltyModel, ChosenBreakpoint, EqWrapConfig,
    OperatorBreakStyle, WrapAlignmentMode, WrapItem, WrappedEquationLine, WrappedEquationResult,
    classify_break_symbol, score_equation_breakpoints, wrap_equation_ast, wrap_equation_script,
};
pub use multi_syntax_bridge::{
    MAX_SYNTAX_PARSE_DEPTH, MathSyntaxFormat, SymPyConfig, asciimath_to_ast, asciimath_to_hancom,
    ast_to_asciimath, ast_to_sympy, ast_to_sympy_with_config, ast_to_typst, convert_math_syntax,
    default_matrix_col_aligns, emit_math_syntax, emit_sympy_script, hancom_to_asciimath,
    hancom_to_sympy, hancom_to_typst, normalize_eq_ast, parse_math_syntax, sympy_to_ast,
    sympy_to_hancom, typst_to_ast, typst_to_hancom,
};
pub use opentype_math_table::{
    EXTENDER_PART_FLAG, MATH_CONSTANTS_BODY_LEN, MATH_HEADER_LEN, MAX_ASSEMBLY_EXTENDER_REPEATS,
    MathConstantId, MathDeviceTable, MathGlyphAssembly, MathGlyphPartRecord, MathKernCorners,
    MathKernStaircase, MathResult, MathTableBuilder, MathTableError, MathValueRecord,
    MathVariantRecord, OT_TAG_HEAD, OT_TAG_MATH, OpenTypeGlyphConstruction, OpenTypeMathConstants,
    OpenTypeMathGlyphInfo, OpenTypeMathTable, OpenTypeMathVariants, OpticalGlyphPlan,
    PlacedAssemblyPiece, ScaledMathConstants, StaircaseCorner, build_minimal_sfnt,
    extract_math_and_upm_from_sfnt, parse_coverage_table,
};
pub use vector_constructs::{
    BigOperatorGeometry, BigOperatorKind, BigOperatorSpec, RadicalGeometry, RadicalSpec,
    VectorConstructMetrics, WideAccentGeometry, WideAccentKind, WideAccentSpec,
    horizontal_rule_command, sanitize_vector_path, synthesize_big_operator, synthesize_radical,
    synthesize_wide_accent, translate_paint_commands, wrap_commands_to_scene_tree,
};

/// Minimum safe font size floor in CSS pixels.
pub const MIN_PRO2_FONT_SIZE_PX: f64 = 6.0;

/// Top-level configuration for [`EqRenderPro2Engine`].
#[derive(Debug, Clone)]
pub struct EqRenderPro2Config {
    /// Base font size in CSS pixels (e.g. `16.0` for 12pt).
    pub font_size_px: f64,
    /// Active TeX Appendix G math style (`Display`, `Text`, `Script`, `ScriptScript`, ...).
    pub math_style: MathStyle,
    /// Primary ink color.
    pub foreground: PaintColor,
    /// Optional opaque background fill (`None` = transparent).
    pub background: Option<PaintColor>,
    /// Outer margin padding added around the equation scene in CSS pixels.
    pub padding_px: f64,
    /// Optional narrow-column width limit in CSS pixels; enables automatic line-wrapping.
    pub max_column_width_px: Option<f64>,
    /// Operator placement / duplication policy when wrapping lines.
    pub operator_break_style: OperatorBreakStyle,
    /// Continuation line alignment mode when wrapping lines.
    pub wrap_alignment: WrapAlignmentMode,
    /// Breakpoint penalty model used by the narrow-column wrapper.
    pub break_penalties: BreakPenaltyModel,
    /// OpenType `MATH` table supplying all 56 typographic constants, italic corrections,
    /// staircase kerns, and glyph variants (defaults to Hancom EqEdit-calibrated table).
    pub math_table: OpenTypeMathTable,
    /// Synthesize pure-vector calligraphic radicals, wide accents, and scalable big operators
    /// instead of falling back to plain glyph scaling.
    pub prefer_vector_constructs: bool,
    /// Draw a small downward textbook serif hook at the right end of radical overbars.
    pub radical_right_end_hook: bool,
    /// Configuration for SymPy/Python expression emission.
    pub sympy_config: SymPyConfig,
    /// Populate `typst`, `asciimath`, and `sympy` output strings alongside the scene graph.
    pub emit_multi_syntax: bool,
}

impl Default for EqRenderPro2Config {
    fn default() -> Self {
        Self::new(16.0)
    }
}

impl EqRenderPro2Config {
    /// Create a default configuration at `font_size_px`.
    pub fn new(font_size_px: f64) -> Self {
        let safe_fs = if font_size_px.is_finite() {
            font_size_px.clamp(MIN_PRO2_FONT_SIZE_PX, 240.0)
        } else {
            16.0
        };
        Self {
            font_size_px: safe_fs,
            math_style: MathStyle::Display,
            foreground: PaintColor::BLACK,
            background: None,
            padding_px: 4.0,
            max_column_width_px: None,
            operator_break_style: OperatorBreakStyle::AfterBreak,
            wrap_alignment: WrapAlignmentMode::default(),
            break_penalties: BreakPenaltyModel::default(),
            math_table: OpenTypeMathTable::hancom_default(),
            prefer_vector_constructs: true,
            radical_right_end_hook: false,
            sympy_config: SymPyConfig::default(),
            emit_multi_syntax: true,
        }
    }

    pub fn with_math_style(mut self, style: MathStyle) -> Self {
        self.math_style = style;
        self
    }

    pub fn with_foreground(mut self, color: PaintColor) -> Self {
        self.foreground = color;
        self
    }

    pub fn with_background(mut self, color: Option<PaintColor>) -> Self {
        self.background = color;
        self
    }

    pub fn with_padding(mut self, padding_px: f64) -> Self {
        self.padding_px = if padding_px.is_finite() {
            padding_px.max(0.0)
        } else {
            0.0
        };
        self
    }

    pub fn with_max_column_width(mut self, max_width_px: Option<f64>) -> Self {
        self.max_column_width_px =
            max_width_px.map(|w| if w.is_finite() { w.max(24.0) } else { 320.0 });
        self
    }

    pub fn with_operator_break_style(mut self, style: OperatorBreakStyle) -> Self {
        self.operator_break_style = style;
        self
    }

    pub fn with_wrap_alignment(mut self, alignment: WrapAlignmentMode) -> Self {
        self.wrap_alignment = alignment;
        self
    }

    pub fn with_math_table(mut self, table: OpenTypeMathTable) -> Self {
        self.math_table = table;
        self
    }

    /// Parse raw OpenType `MATH` table bytes or an SFNT font binary and attach it to this config.
    pub fn with_math_table_bytes(mut self, bytes: &[u8], fallback_upm: u16) -> Result<Self> {
        let table = OpenTypeMathTable::parse_auto(bytes, fallback_upm)?;
        self.math_table = table;
        Ok(self)
    }

    pub fn with_prefer_vector_constructs(mut self, enabled: bool) -> Self {
        self.prefer_vector_constructs = enabled;
        self
    }

    pub fn with_radical_right_end_hook(mut self, enabled: bool) -> Self {
        self.radical_right_end_hook = enabled;
        self
    }

    pub fn with_emit_multi_syntax(mut self, enabled: bool) -> Self {
        self.emit_multi_syntax = enabled;
        self
    }
}

/// Complete rendering, wrapping, metrics, validation, and multi-syntax output of [`EqRenderPro2Engine`].
#[derive(Debug, Clone)]
pub struct EqRenderPro2Output {
    /// Validated hierarchical Paint IR v2 scene graph ready for SVG/PDF/PNG/Canvas replay.
    pub tree: SceneLayerTree,
    /// Total scene width including outer padding in CSS pixels.
    pub width_px: f64,
    /// Total scene height including outer padding in CSS pixels.
    pub height_px: f64,
    /// Primary text baseline measured downward from top of scene (`y = 0`).
    pub baseline_px: f64,
    /// Mathematical axis measured downward from top of scene (`y = 0`).
    pub math_axis_px: f64,
    /// Normalized [`EqNode`] AST that was rendered.
    pub ast: EqNode,
    /// Pre-scaled OpenType `MATH` constants used during layout.
    pub scaled_constants: ScaledMathConstants,
    /// Narrow-column line-wrapping breakdown (populated when wrapping occurred).
    pub wrapped: Option<WrappedEquationResult>,
    /// Number of visual equation lines in the rendered output (`1` if unbroken).
    pub line_count: usize,
    /// Number of pure-vector mathematical constructs synthesized (radicals, wide accents, big ops).
    pub vector_construct_count: usize,
    /// Canonical Hancom EqEdit v6.0 script representation.
    pub hancom_script: String,
    /// Typst Math translation (when `emit_multi_syntax` is enabled).
    pub typst: Option<String>,
    /// AsciiMath translation (when `emit_multi_syntax` is enabled).
    pub asciimath: Option<String>,
    /// SymPy/Python symbolic expression translation (when `emit_multi_syntax` is enabled).
    pub sympy: Option<String>,
    /// Structural Paint IR v2 validation report (`validate_scene_tree`).
    pub validation: PaintValidationReport,
}

impl EqRenderPro2Output {
    /// Returns `true` if the emitted Paint IR v2 [`SceneLayerTree`] passed structural validation
    /// with zero errors.
    pub fn is_valid(&self) -> bool {
        self.validation.is_valid()
    }

    /// Flatten the scene graph in canonical z-order into a flat `PaintCommand` stream.
    pub fn flatten_commands(&self) -> Vec<PaintCommand> {
        self.tree.flatten_to_commands()
    }

    /// Outer bounding rectangle of the rendered equation scene.
    pub fn bounds(&self) -> RectPx {
        RectPx {
            x: 0.0,
            y: 0.0,
            width: self.width_px,
            height: self.height_px,
        }
    }
}

/// Internal positioned Paint IR v2 layout box used by `EqRenderPro2Engine`.
struct Pro2Box {
    width_px: f64,
    ascent_px: f64,
    descent_px: f64,
    commands: Vec<PaintCommand>,
    vector_constructs: usize,
}

impl Pro2Box {
    fn height_px(&self) -> f64 {
        (self.ascent_px + self.descent_px).max(1.0)
    }
}

/// Unified Wave 20 Mathematical Typesetting Engine combining OpenType `MATH` binary metrics,
/// pure-vector construct synthesis, narrow-column equation wrapping, and multi-syntax bridges.
#[derive(Debug, Clone)]
pub struct EqRenderPro2Engine {
    pub config: EqRenderPro2Config,
}

impl Default for EqRenderPro2Engine {
    fn default() -> Self {
        Self::new(EqRenderPro2Config::default())
    }
}

impl EqRenderPro2Engine {
    /// Create a new engine instance from `config`.
    pub fn new(config: EqRenderPro2Config) -> Self {
        Self { config }
    }

    /// Create a new engine with default settings at `font_size_px`.
    pub fn with_font_size(font_size_px: f64) -> Self {
        Self::new(EqRenderPro2Config::new(font_size_px))
    }

    /// Create a new engine loading its OpenType `MATH` table from raw `MATH` or SFNT bytes.
    pub fn from_math_table_bytes(bytes: &[u8], font_size_px: f64) -> Result<Self> {
        let cfg = EqRenderPro2Config::new(font_size_px).with_math_table_bytes(bytes, 1000)?;
        Ok(Self::new(cfg))
    }

    /// Return the pre-scaled OpenType `MATH` constants for the current font size.
    pub fn scaled_constants(&self) -> ScaledMathConstants {
        self.config
            .math_table
            .scaled_constants(self.config.font_size_px)
    }

    /// Return pure-vector construct synthesis metrics calibrated to the active OpenType `MATH` table.
    pub fn construct_metrics(&self) -> VectorConstructMetrics {
        VectorConstructMetrics::from_math_table(&self.config.math_table, self.config.font_size_px)
    }

    /// Synthesize a standalone pure-vector optical radical using this engine's `MATH` metrics.
    pub fn synthesize_radical(&self, spec: &RadicalSpec) -> RadicalGeometry {
        synthesize_radical(spec, &self.construct_metrics())
    }

    /// Synthesize a standalone pure-vector wide stretchy accent using this engine's `MATH` metrics.
    pub fn synthesize_accent(&self, spec: &WideAccentSpec) -> WideAccentGeometry {
        synthesize_wide_accent(spec, &self.construct_metrics())
    }

    /// Synthesize a standalone pure-vector scalable big operator using this engine's `MATH` metrics.
    pub fn synthesize_big_operator(&self, spec: &BigOperatorSpec) -> BigOperatorGeometry {
        synthesize_big_operator(spec, &self.construct_metrics())
    }

    /// Convert an equation string directly between any two [`MathSyntaxFormat`]s.
    pub fn convert(
        &self,
        input: &str,
        from: MathSyntaxFormat,
        to: MathSyntaxFormat,
    ) -> Result<String> {
        let ast = parse_math_syntax(input, from)?;
        Ok(emit_math_syntax(&ast, to, &self.config.sympy_config))
    }

    /// Wrap an [`EqNode`] AST to fit `max_width_px` using this engine's break policies.
    pub fn wrap_ast(&self, ast: &EqNode, max_width_px: f64) -> WrappedEquationResult {
        let mut wrap_cfg = EqWrapConfig::new(max_width_px, self.config.font_size_px)
            .with_operator_style(self.config.operator_break_style)
            .with_alignment(self.config.wrap_alignment)
            .with_penalties(self.config.break_penalties.clone())
            .with_color(self.config.foreground);
        wrap_cfg.math_style = self.config.math_style;
        wrap_equation_ast(ast, &wrap_cfg)
    }

    /// Parse and render a Hancom EqEdit v6.0 script into an [`EqRenderPro2Output`].
    pub fn render_hancom(&self, script: &str) -> Result<EqRenderPro2Output> {
        self.render_syntax(script, MathSyntaxFormat::HancomEqEdit)
    }

    /// Parse and render a Typst Math expression into an [`EqRenderPro2Output`].
    pub fn render_typst(&self, typst: &str) -> Result<EqRenderPro2Output> {
        self.render_syntax(typst, MathSyntaxFormat::Typst)
    }

    /// Parse and render an AsciiMath expression into an [`EqRenderPro2Output`].
    pub fn render_asciimath(&self, asciimath: &str) -> Result<EqRenderPro2Output> {
        self.render_syntax(asciimath, MathSyntaxFormat::AsciiMath)
    }

    /// Parse and render a SymPy/Python expression into an [`EqRenderPro2Output`].
    pub fn render_sympy(&self, sympy: &str) -> Result<EqRenderPro2Output> {
        self.render_syntax(sympy, MathSyntaxFormat::SymPy)
    }

    /// Parse and render an equation written in any [`MathSyntaxFormat`].
    pub fn render_syntax(
        &self,
        input: &str,
        format: MathSyntaxFormat,
    ) -> Result<EqRenderPro2Output> {
        let ast = parse_math_syntax(input, format)?;
        Ok(self.render_ast(&ast))
    }

    /// Render a normalized [`EqNode`] AST into a validated Paint IR v2 [`EqRenderPro2Output`],
    /// combining OpenType `MATH` metrics, pure-vector construct synthesis, and optional
    /// narrow-column automatic line wrapping.
    pub fn render_ast(&self, ast: &EqNode) -> EqRenderPro2Output {
        let norm_ast = normalize_eq_ast(ast);
        let scaled = self.scaled_constants();
        let pad = self.config.padding_px.max(0.0);

        let hancom_script = ast_to_eqedit(&norm_ast);
        let (typst, asciimath, sympy) = if self.config.emit_multi_syntax {
            (
                Some(ast_to_typst(&norm_ast)),
                Some(ast_to_asciimath(&norm_ast)),
                Some(ast_to_sympy_with_config(
                    &norm_ast,
                    &self.config.sympy_config,
                )),
            )
        } else {
            (None, None, None)
        };

        // First lay out unbroken using OpenType MATH metrics + pure-vector construct synthesis.
        let unbroken = self.layout_node_pro2(
            &norm_ast,
            self.config.font_size_px,
            self.config.math_style,
            self.config.foreground,
            0,
        );

        // If a narrow column width is configured and the unbroken box overflows it, invoke
        // the TeX / MathML 3 narrow-column line wrapper!
        if let Some(max_col_w) = self.config.max_column_width_px
            && unbroken.width_px > max_col_w
        {
            let wrapped = self.wrap_ast(&norm_ast, max_col_w);
            if wrapped.lines.len() > 1 {
                let mut tree = wrapped.to_scene_tree(pad);
                if let Some(bg) = self.config.background {
                    prepend_background_rect(&mut tree, bg);
                }
                let validation = validate_scene_tree(&tree, None);
                let first_baseline = wrapped
                    .lines
                    .first()
                    .map_or(scaled.font_size_px * 0.88, |l| l.baseline_y_px);
                let total_w = tree.width_px;
                let total_h = tree.height_px;
                let line_count = wrapped.lines.len();
                return EqRenderPro2Output {
                    tree,
                    width_px: total_w,
                    height_px: total_h,
                    baseline_px: first_baseline + pad,
                    math_axis_px: (first_baseline - scaled.axis_height).max(0.0) + pad,
                    ast: norm_ast,
                    scaled_constants: scaled,
                    wrapped: Some(wrapped),
                    line_count,
                    vector_construct_count: 0,
                    hancom_script,
                    typst,
                    asciimath,
                    sympy,
                    validation,
                };
            }
        }

        // Assemble single-line / display scene tree from `unbroken`.
        let content_w = unbroken.width_px.max(1.0);
        let content_h = unbroken.height_px().max(1.0);
        let total_w = (content_w + 2.0 * pad).max(1.0);
        let total_h = (content_h + 2.0 * pad).max(1.0);

        let mut tree = SceneLayerTree::new(0, total_w, total_h);
        if let Some(bg) = self.config.background {
            prepend_background_rect(&mut tree, bg);
        }
        let transform = if pad > 1e-9 {
            Some(Transform2D::translate(pad, pad))
        } else {
            None
        };
        tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::Group {
                transform,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Equation),
                    id: None,
                    label: Some("eq-render-pro2".to_string()),
                    z_order: 0,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(unbroken.commands)],
            },
        );

        let validation = validate_scene_tree(&tree, None);
        EqRenderPro2Output {
            tree,
            width_px: total_w,
            height_px: total_h,
            baseline_px: unbroken.ascent_px + pad,
            math_axis_px: (unbroken.ascent_px - scaled.axis_height).max(0.0) + pad,
            ast: norm_ast,
            scaled_constants: scaled,
            wrapped: None,
            line_count: 1,
            vector_construct_count: unbroken.vector_constructs,
            hancom_script,
            typst,
            asciimath,
            sympy,
            validation,
        }
    }

    fn effective_size_for_style(&self, base_size_px: f64, style: MathStyle) -> f64 {
        let c = &self.config.math_table.constants;
        let scale = match style {
            MathStyle::Display
            | MathStyle::DisplayCramped
            | MathStyle::Text
            | MathStyle::TextCramped => 1.0,
            MathStyle::Script | MathStyle::ScriptCramped => {
                (f64::from(c.script_percent_scale_down) / 100.0).clamp(0.45, 0.90)
            }
            MathStyle::ScriptScript | MathStyle::ScriptScriptCramped => {
                (f64::from(c.script_script_percent_scale_down) / 100.0).clamp(0.35, 0.80)
            }
        };
        (base_size_px * scale).max(MIN_PRO2_FONT_SIZE_PX)
    }

    fn layout_node_pro2(
        &self,
        node: &EqNode,
        base_size_px: f64,
        style: MathStyle,
        color: PaintColor,
        depth: usize,
    ) -> Pro2Box {
        if depth >= MAX_SYNTAX_PARSE_DEPTH {
            return Pro2Box {
                width_px: 1.0,
                ascent_px: base_size_px * 0.7,
                descent_px: base_size_px * 0.2,
                commands: Vec::new(),
                vector_constructs: 0,
            };
        }

        let eff_size = self.effective_size_for_style(base_size_px, style);
        let scaled = self.config.math_table.scaled_constants(eff_size);
        let vmetrics = VectorConstructMetrics::from_scaled(&scaled);

        match node {
            EqNode::Row(items) => {
                if items.is_empty() {
                    return Pro2Box {
                        width_px: 0.0,
                        ascent_px: eff_size * 0.85,
                        descent_px: eff_size * 0.25,
                        commands: Vec::new(),
                        vector_constructs: 0,
                    };
                }
                let mut child_boxes = Vec::with_capacity(items.len());
                let mut max_asc = eff_size * 0.72;
                let mut max_desc = eff_size * 0.22;
                let mut total_vc = 0usize;
                for item in items {
                    let b = self.layout_node_pro2(item, base_size_px, style, color, depth + 1);
                    max_asc = max_asc.max(b.ascent_px);
                    max_desc = max_desc.max(b.descent_px);
                    total_vc += b.vector_constructs;
                    child_boxes.push(b);
                }

                let mut cmds = Vec::new();
                let mut x = 0.0;
                for (idx, (item, b)) in items.iter().zip(child_boxes).enumerate() {
                    let pad = if idx > 0 {
                        inter_node_gap_px(&items[idx - 1], item, eff_size)
                    } else {
                        0.0
                    };
                    x += pad;
                    let dy = max_asc - b.ascent_px;
                    cmds.extend(translate_paint_commands(&b.commands, x, dy));
                    x += b.width_px;
                }

                Pro2Box {
                    width_px: x,
                    ascent_px: max_asc,
                    descent_px: max_desc,
                    commands: cmds,
                    vector_constructs: total_vc,
                }
            }

            EqNode::Frac(num, den) => {
                let num_style = style.numerator_style();
                let den_style = style.denominator_style();
                let num_box = self.layout_node_pro2(num, base_size_px, num_style, color, depth + 1);
                let den_box = self.layout_node_pro2(den, base_size_px, den_style, color, depth + 1);

                let rule_t = scaled.fraction_rule_thickness.max(0.75);
                let side_pad = (eff_size * 0.10).max(1.2);
                let width = num_box.width_px.max(den_box.width_px) + 2.0 * side_pad;

                let (num_shift, num_gap, den_shift, den_gap) = if style.is_display() {
                    (
                        scaled.fraction_numerator_display_style_shift_up,
                        scaled.fraction_num_display_style_gap_min,
                        scaled.fraction_denominator_display_style_shift_down,
                        scaled.fraction_denom_display_style_gap_min,
                    )
                } else {
                    (
                        scaled.fraction_numerator_shift_up,
                        scaled.fraction_numerator_gap_min,
                        scaled.fraction_denominator_shift_down,
                        scaled.fraction_denominator_gap_min,
                    )
                };

                let axis = scaled.axis_height;
                let num_base_above_axis =
                    (num_shift - axis).max(num_box.descent_px + rule_t * 0.5 + num_gap);
                let den_base_below_axis =
                    (den_shift + axis).max(den_box.ascent_px + rule_t * 0.5 + den_gap);

                let ascent = axis + num_base_above_axis + num_box.ascent_px;
                let descent = (den_base_below_axis + den_box.descent_px - axis).max(eff_size * 0.3);
                let rule_y = ascent - axis;

                let num_x = (width - num_box.width_px) * 0.5;
                let num_y = rule_y - num_base_above_axis - num_box.ascent_px;
                let den_x = (width - den_box.width_px) * 0.5;
                let den_y = rule_y + den_base_below_axis - den_box.ascent_px;

                let mut cmds = Vec::new();
                cmds.extend(translate_paint_commands(&num_box.commands, num_x, num_y));
                cmds.push(horizontal_rule_command(
                    side_pad * 0.4,
                    rule_y,
                    width - side_pad * 0.8,
                    rule_t,
                    color,
                ));
                cmds.extend(translate_paint_commands(&den_box.commands, den_x, den_y));

                Pro2Box {
                    width_px: width,
                    ascent_px: ascent,
                    descent_px: descent,
                    commands: cmds,
                    vector_constructs: num_box.vector_constructs + den_box.vector_constructs,
                }
            }

            EqNode::Sqrt(body) if self.config.prefer_vector_constructs => {
                let rad_box =
                    self.layout_node_pro2(body, base_size_px, style.cramp(), color, depth + 1);
                let mut spec = RadicalSpec::square_root(
                    rad_box.width_px,
                    rad_box.ascent_px,
                    rad_box.descent_px,
                )
                .with_color(color)
                .with_right_end_hook(self.config.radical_right_end_hook);
                spec.display_style = style.is_display();
                let geom = synthesize_radical(&spec, &vmetrics);

                let mut cmds = geom.commands.clone();
                cmds.extend(translate_paint_commands(
                    &rad_box.commands,
                    geom.radicand_origin.0,
                    geom.radicand_origin.1,
                ));
                Pro2Box {
                    width_px: geom.width_px,
                    ascent_px: geom.baseline_y_px,
                    descent_px: (geom.height_px - geom.baseline_y_px).max(rad_box.descent_px),
                    commands: cmds,
                    vector_constructs: rad_box.vector_constructs + 1,
                }
            }

            EqNode::Root(deg, body) if self.config.prefer_vector_constructs => {
                let rad_box =
                    self.layout_node_pro2(body, base_size_px, style.cramp(), color, depth + 1);
                let deg_box = self.layout_node_pro2(
                    deg,
                    base_size_px,
                    MathStyle::ScriptScript,
                    color,
                    depth + 1,
                );
                let mut spec = RadicalSpec::square_root(
                    rad_box.width_px,
                    rad_box.ascent_px,
                    rad_box.descent_px,
                )
                .with_degree(deg_box.width_px, deg_box.height_px())
                .with_color(color)
                .with_right_end_hook(self.config.radical_right_end_hook);
                spec.display_style = style.is_display();
                let geom = synthesize_radical(&spec, &vmetrics);

                let mut cmds = geom.commands.clone();
                cmds.extend(translate_paint_commands(
                    &rad_box.commands,
                    geom.radicand_origin.0,
                    geom.radicand_origin.1,
                ));
                if let Some((dx, dy)) = geom.degree_origin {
                    cmds.extend(translate_paint_commands(&deg_box.commands, dx, dy));
                }
                Pro2Box {
                    width_px: geom.width_px,
                    ascent_px: geom.baseline_y_px,
                    descent_px: (geom.height_px - geom.baseline_y_px).max(rad_box.descent_px),
                    commands: cmds,
                    vector_constructs: rad_box.vector_constructs + deg_box.vector_constructs + 1,
                }
            }

            EqNode::Decorated { kind, body } => {
                if self.config.prefer_vector_constructs
                    && let Some(accent_kind) = map_decoration_to_wide_accent(*kind)
                {
                    let body_box =
                        self.layout_node_pro2(body, base_size_px, style, color, depth + 1);
                    let accent = synthesize_wide_accent(
                        &WideAccentSpec::new(accent_kind, body_box.width_px).with_color(color),
                        &vmetrics,
                    );
                    let total_w = body_box.width_px.max(accent.width_px);
                    let body_x = (total_w - body_box.width_px) * 0.5;
                    let accent_x = (total_w - accent.width_px) * 0.5;

                    let mut cmds = Vec::new();
                    if accent_kind.is_under() {
                        let accent_y = body_box.height_px() + accent.vertical_gap_px;
                        cmds.extend(translate_paint_commands(&body_box.commands, body_x, 0.0));
                        cmds.extend(translate_paint_commands(
                            &accent.commands,
                            accent_x,
                            accent_y,
                        ));
                        return Pro2Box {
                            width_px: total_w,
                            ascent_px: body_box.ascent_px,
                            descent_px: body_box.descent_px
                                + accent.vertical_gap_px
                                + accent.height_px,
                            commands: cmds,
                            vector_constructs: body_box.vector_constructs + 1,
                        };
                    }
                    let body_y = accent.height_px + accent.vertical_gap_px;
                    cmds.extend(translate_paint_commands(&accent.commands, accent_x, 0.0));
                    cmds.extend(translate_paint_commands(&body_box.commands, body_x, body_y));
                    return Pro2Box {
                        width_px: total_w,
                        ascent_px: body_y + body_box.ascent_px,
                        descent_px: body_box.descent_px,
                        commands: cmds,
                        vector_constructs: body_box.vector_constructs + 1,
                    };
                }
                self.fallback_tex_box(node, base_size_px, style, color)
            }

            EqNode::BraceAnnotation {
                over,
                body,
                annotation,
            } if self.config.prefer_vector_constructs => {
                let body_box = self.layout_node_pro2(body, base_size_px, style, color, depth + 1);
                let kind = if *over {
                    WideAccentKind::OverBrace
                } else {
                    WideAccentKind::UnderBrace
                };
                let brace = synthesize_wide_accent(
                    &WideAccentSpec::new(kind, body_box.width_px).with_color(color),
                    &vmetrics,
                );
                let ann_box = annotation.as_deref().map(|a| {
                    self.layout_node_pro2(a, base_size_px, MathStyle::Script, color, depth + 1)
                });
                let ann_w = ann_box.as_ref().map_or(0.0, |b| b.width_px);
                let total_w = body_box.width_px.max(brace.width_px).max(ann_w);
                let body_x = (total_w - body_box.width_px) * 0.5;
                let brace_x = (total_w - brace.width_px) * 0.5;
                let ann_gap = eff_size * 0.14;

                let mut cmds = Vec::new();
                let mut total_vc = body_box.vector_constructs + 1;
                if let Some(ab) = &ann_box {
                    total_vc += ab.vector_constructs;
                }

                if *over {
                    let ann_h = ann_box.as_ref().map_or(0.0, |b| b.height_px() + ann_gap);
                    if let Some(ab) = ann_box {
                        let ax = (total_w - ab.width_px) * 0.5;
                        cmds.extend(translate_paint_commands(&ab.commands, ax, 0.0));
                    }
                    cmds.extend(translate_paint_commands(&brace.commands, brace_x, ann_h));
                    let body_y = ann_h + brace.height_px + brace.vertical_gap_px;
                    cmds.extend(translate_paint_commands(&body_box.commands, body_x, body_y));
                    Pro2Box {
                        width_px: total_w,
                        ascent_px: body_y + body_box.ascent_px,
                        descent_px: body_box.descent_px,
                        commands: cmds,
                        vector_constructs: total_vc,
                    }
                } else {
                    cmds.extend(translate_paint_commands(&body_box.commands, body_x, 0.0));
                    let brace_y = body_box.height_px() + brace.vertical_gap_px;
                    cmds.extend(translate_paint_commands(&brace.commands, brace_x, brace_y));
                    let mut extra_desc = brace.vertical_gap_px + brace.height_px;
                    if let Some(ab) = ann_box {
                        let ax = (total_w - ab.width_px) * 0.5;
                        let ay = brace_y + brace.height_px + ann_gap;
                        cmds.extend(translate_paint_commands(&ab.commands, ax, ay));
                        extra_desc += ann_gap + ab.height_px();
                    }
                    Pro2Box {
                        width_px: total_w,
                        ascent_px: body_box.ascent_px,
                        descent_px: body_box.descent_px + extra_desc,
                        commands: cmds,
                        vector_constructs: total_vc,
                    }
                }
            }

            EqNode::Limits { op, from, to } if self.config.prefer_vector_constructs => {
                if let EqNode::Symbol(sym) = op.as_ref()
                    && let Some(big_kind) = BigOperatorKind::from_symbol(sym)
                {
                    let op_geom = synthesize_big_operator(
                        &BigOperatorSpec::new(big_kind, style.is_display()).with_color(color),
                        &vmetrics,
                    );
                    let from_box = from.as_deref().map(|f| {
                        self.layout_node_pro2(
                            f,
                            base_size_px,
                            MathStyle::ScriptCramped,
                            color,
                            depth + 1,
                        )
                    });
                    let to_box = to.as_deref().map(|t| {
                        self.layout_node_pro2(t, base_size_px, MathStyle::Script, color, depth + 1)
                    });

                    let mut total_vc = 1
                        + from_box.as_ref().map_or(0, |b| b.vector_constructs)
                        + to_box.as_ref().map_or(0, |b| b.vector_constructs);

                    // Integrals place limits to the right (with italic correction); sum/prod stack above/below in display style.
                    if big_kind.is_integral() || !style.is_display() {
                        let right_x = op_geom.width_px + eff_size * 0.06;
                        let sup_x = right_x + op_geom.italic_correction_px * 0.45;
                        let sub_x = (right_x - op_geom.italic_correction_px * 0.25)
                            .max(op_geom.width_px * 0.72);
                        let mut max_w = op_geom.width_px;
                        let mut cmds = op_geom.commands.clone();

                        if let Some(tb) = to_box {
                            cmds.extend(translate_paint_commands(&tb.commands, sup_x, 0.0));
                            max_w = max_w.max(sup_x + tb.width_px);
                        }
                        if let Some(fb) = from_box {
                            let fy = (op_geom.height_px - fb.height_px()).max(0.0);
                            cmds.extend(translate_paint_commands(&fb.commands, sub_x, fy));
                            max_w = max_w.max(sub_x + fb.width_px);
                        }
                        return Pro2Box {
                            width_px: max_w,
                            ascent_px: op_geom.baseline_y_px,
                            descent_px: (op_geom.height_px - op_geom.baseline_y_px).max(0.0),
                            commands: cmds,
                            vector_constructs: total_vc,
                        };
                    }

                    // Stacked display limits (∑, ∏, ⋃, ⋂, ...)
                    let to_w = to_box.as_ref().map_or(0.0, |b| b.width_px);
                    let from_w = from_box.as_ref().map_or(0.0, |b| b.width_px);
                    let total_w = op_geom.width_px.max(to_w).max(from_w);
                    let top_gap = scaled.upper_limit_gap_min.max(eff_size * 0.12);
                    let bot_gap = scaled.lower_limit_gap_min.max(eff_size * 0.12);

                    let mut cmds = Vec::new();
                    let top_offset = if let Some(tb) = to_box {
                        let tx = (total_w - tb.width_px) * 0.5;
                        cmds.extend(translate_paint_commands(&tb.commands, tx, 0.0));
                        tb.height_px() + top_gap
                    } else {
                        0.0
                    };
                    let op_x = (total_w - op_geom.width_px) * 0.5;
                    cmds.extend(translate_paint_commands(
                        &op_geom.commands,
                        op_x,
                        top_offset,
                    ));

                    let mut descent = (op_geom.height_px - op_geom.baseline_y_px).max(0.0);
                    if let Some(fb) = from_box {
                        let fx = (total_w - fb.width_px) * 0.5;
                        let fy = top_offset + op_geom.height_px + bot_gap;
                        cmds.extend(translate_paint_commands(&fb.commands, fx, fy));
                        descent += bot_gap + fb.height_px();
                    }
                    total_vc = total_vc.max(1);
                    return Pro2Box {
                        width_px: total_w,
                        ascent_px: top_offset + op_geom.baseline_y_px,
                        descent_px: descent,
                        commands: cmds,
                        vector_constructs: total_vc,
                    };
                }
                self.fallback_tex_box(node, base_size_px, style, color)
            }

            EqNode::Symbol(sym) => {
                if self.config.prefer_vector_constructs
                    && let Some(big_kind) = BigOperatorKind::from_symbol(sym)
                {
                    let op_geom = synthesize_big_operator(
                        &BigOperatorSpec::new(big_kind, style.is_display()).with_color(color),
                        &vmetrics,
                    );
                    return Pro2Box {
                        width_px: op_geom.width_px,
                        ascent_px: op_geom.baseline_y_px,
                        descent_px: (op_geom.height_px - op_geom.baseline_y_px).max(0.0),
                        commands: op_geom.commands,
                        vector_constructs: 1,
                    };
                }
                self.fallback_tex_box(node, base_size_px, style, color)
            }

            EqNode::Colored { color: c, body } => {
                self.layout_node_pro2(body, base_size_px, style, PaintColor::from(*c), depth + 1)
            }

            EqNode::Scaled { scale, body } => {
                let s = if scale.is_finite() {
                    scale.clamp(0.25, 4.0)
                } else {
                    1.0
                };
                self.layout_node_pro2(body, base_size_px * s, style, color, depth + 1)
            }

            _ => self.fallback_tex_box(node, base_size_px, style, color),
        }
    }

    fn fallback_tex_box(
        &self,
        node: &EqNode,
        base_size_px: f64,
        style: MathStyle,
        color: PaintColor,
    ) -> Pro2Box {
        let bx = layout_node_tex(
            node,
            base_size_px,
            style,
            color.to_color_ref(),
            EqFontStyle::Default,
        );
        let cmds = paint_ops_to_commands(&bx.ops);
        Pro2Box {
            width_px: bx.width,
            ascent_px: bx.baseline,
            descent_px: (bx.height - bx.baseline).max(0.0),
            commands: cmds,
            vector_constructs: 0,
        }
    }
}

fn map_decoration_to_wide_accent(kind: EqDecoration) -> Option<WideAccentKind> {
    match kind {
        EqDecoration::Hat => Some(WideAccentKind::WideHat),
        EqDecoration::Tilde => Some(WideAccentKind::WideTilde),
        EqDecoration::Check => Some(WideAccentKind::WideCheck),
        EqDecoration::Vec => Some(WideAccentKind::OverRightArrow),
        EqDecoration::Dyad => Some(WideAccentKind::OverLeftRightArrow),
        EqDecoration::Bar | EqDecoration::Overline => Some(WideAccentKind::OverLine),
        EqDecoration::Under | EqDecoration::Underline => Some(WideAccentKind::UnderLine),
        EqDecoration::Arch => Some(WideAccentKind::OverArch),
        _ => None,
    }
}

fn inter_node_gap_px(prev: &EqNode, next: &EqNode, em: f64) -> f64 {
    let class_of = |n: &EqNode| match n {
        EqNode::Symbol(s) => classify_break_symbol(s),
        _ => BreakOpClass::NonBreakable,
    };
    let pc = class_of(prev);
    let nc = class_of(next);
    if pc.is_relation_tier() || nc.is_relation_tier() {
        em * 0.24
    } else if pc.is_binary_tier() || nc.is_binary_tier() {
        em * 0.16
    } else {
        em * 0.04
    }
}

fn prepend_background_rect(tree: &mut SceneLayerTree, bg: PaintColor) {
    let rect = RectPx {
        x: 0.0,
        y: 0.0,
        width: tree.width_px,
        height: tree.height_px,
    };
    tree.push_node(
        PaintPlane::MasterBackground,
        LayerNode::leaf(vec![PaintCommand::FillRect {
            rect,
            brush: PaintBrush::Solid(bg),
        }]),
    );
}
