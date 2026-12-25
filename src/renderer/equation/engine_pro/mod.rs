//! Wave 18 Advanced Mathematical Typesetting Engine (`engine_pro`).
//!
//! Unifies multi-row aligned equation systems, partitioned/augmented matrices,
//! commutative diagrams with crossing whiteout masks, physics/tensor/derivation/chemical
//! equilibrium notation, and MathML/OMML/LaTeX/Hancom Script visual rendering into
//! validated Paint IR v2 [`SceneLayerTree`] graphs.
//!
//! Architecture:
//! - [`aligned_systems`]: Multi-row `align`, `gather`, `cases`, `rcases`, `split`, `eqnarray`,
//!   and Hancom `eqalign`/`pile`/`lpile`/`rpile` solver with `R-L` alternating columns,
//!   column-gap balancing, extensible braces, and `(1.1)` / `(1.2a)` per-row tags.
//! - [`matrix_partition`]: Partitioned & augmented matrix engine (`[A | b]`, block matrices)
//!   with solid/dashed/dotted/double rules, `bordermatrix` labels, geometric ellipsis dots
//!   (`\cdots`, `\vdots`, `\ddots`, `\iddots`, `\hdotsfor`), and optical delimiters.
//! - [`commutative_diag`]: 2D grid commutative diagram engine with cardinal/diagonal/bent/shifted
//!   arrows (`\rightarrow`, `\hookrightarrow`, `\twoheadrightarrow`, `\dashrightarrow`,
//!   `\Rightarrow`), automatic crossing detection, whiteout masks, and collision-free labels.
//! - [`physics_tensor`]: Dirac bra-ket (`\bra`, `\ket`, `\braket`, `\mel`), staggered
//!   covariant/contravariant tensor scripts, Feynman slash, derivation annotations
//!   (`\boxed`, `\colorbox`, `\cancel`, `\bcancel`, `\xcancel`), and chemical equilibrium arrows.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time` (fully `wasm32`-safe).

pub mod aligned_systems;
pub mod commutative_diag;
pub mod matrix_partition;
pub mod physics_tensor;

#[cfg(test)]
mod tests;

use crate::error::Result;
use crate::paint::{
    BorderLineStyle, FillRule, GroupMetadata, LayerNode, LineCap, LineJoin, PageLayerTree,
    PaintBrush, PaintColor, PaintCommand, PaintPlane, PaintValidationReport, PathVerb,
    SceneLayerTree, SemanticRole, StrokeStyle, TextDecorations, Transform2D, VectorPath,
    paint_ops_to_commands, validate_scene_tree,
};
use crate::renderer::equation::bridge::{latex_to_ast, mathml_to_ast, omml_to_ast};
use crate::renderer::equation::render::offset_ops;
use crate::renderer::equation::visual_pro::{
    DelimiterAssembly, EqNumberSide, MathStyle, SpeechLocale, TexMathMetrics, layout_node_tex,
    node_to_speech,
};
use crate::renderer::equation::{EqFontStyle, EqLayoutBox, EqNode, parse_equation};
use crate::units::{ColorRef, RectPx};

pub use aligned_systems::{
    AlignedCell, AlignedEnvKind, AlignedRow, AlignedSystemLayout, AlignedSystemSpec,
    AlignedTagNumbering, EqTagSpec, SolvedAlignedColumn, SolvedAlignedRow,
    format_subequation_letter, parse_hancom_aligned_env, parse_latex_aligned_env,
    solve_aligned_system,
};
pub use commutative_diag::{
    ArrowCrossing, ArrowHeadKind, ArrowLabelSide, ArrowShaftKind, ArrowTailKind,
    CommutativeDiagramSpec, DiagramArrow, DiagramNode, SolvedArrowGeometry, SolvedDiagramLayout,
    SolvedDiagramNode, detect_arrow_crossings, solve_commutative_diagram,
};
pub use matrix_partition::{
    BorderLabels, EllipsisDot, MatrixCellContent, MatrixDelimiterStyle, MatrixEllipsisKind,
    PartitionRuleGeometry, PartitionRuleStyle, PartitionedMatrixSpec, SolvedMatrixLayout,
    parse_column_spec, parse_latex_matrix_env, solve_partitioned_matrix,
};
pub use physics_tensor::{
    AnnotatedExprLayout, AnnotatedExprSpec, ChemArrowGeometry, ChemArrowSpec, ChemReactionLayout,
    ChemReactionSpec, ChemReactionTerm, DerivationAnnotationKind, DiracKind, DiracLayout,
    EquilibriumArrowKind, FeynmanSlashLayout, FeynmanSlashSpec, PhysicsExpr, PhysicsLayout,
    TensorIndex, TensorIndexKind, TensorIndexPlacement, TensorLayout, TensorSpec,
    TensorStaggerMode, layout_annotated_expr, layout_chem_reaction, layout_dirac,
    layout_feynman_slash, layout_physics_expr, layout_tensor, parse_latex_physics_macro,
};

/// Canonical serif math font stack used across all `engine_pro` emitters.
pub const ENGINE_PRO_MATH_FONT: &str = "'STIX Two Math', 'Cambria Math', 'Noto Serif KR', serif";

/// Canonical upright text/prose font stack used for `\intertext`, chemical conditions, and tags.
pub const ENGINE_PRO_TEXT_FONT: &str = "'Noto Serif', 'Noto Serif KR', 'Times New Roman', serif";

/// Minimum safe font size floor in pixels to prevent degenerate glyph metrics.
pub const MIN_FONT_SIZE_PX: f64 = 5.0;

/// Minimum safe canvas dimension in pixels so emitted `SceneLayerTree` is always well-formed.
pub const MIN_SCENE_DIM_PX: f64 = 1.0;

/// High-level classification of an advanced mathematical scene produced by [`EquationEnginePro`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdvEquationKind {
    AlignedSystem,
    PartitionedMatrix,
    CommutativeDiagram,
    PhysicsTensor,
    ChemicalReaction,
    MathMl,
    Omml,
    Latex,
    HancomScript,
    Ast,
}

impl AdvEquationKind {
    /// Human-readable semantic label attached to root Paint IR v2 `GroupMetadata`.
    pub const fn semantic_label(self) -> &'static str {
        match self {
            Self::AlignedSystem => "equation-aligned-system",
            Self::PartitionedMatrix => "equation-partitioned-matrix",
            Self::CommutativeDiagram => "equation-commutative-diagram",
            Self::PhysicsTensor => "equation-physics-tensor",
            Self::ChemicalReaction => "equation-chemical-reaction",
            Self::MathMl => "equation-mathml",
            Self::Omml => "equation-omml",
            Self::Latex => "equation-latex",
            Self::HancomScript => "equation-hancom-script",
            Self::Ast => "equation-ast",
        }
    }
}

/// Complete typesetting style and geometry context shared across all `engine_pro` engines.
#[derive(Debug, Clone, PartialEq)]
pub struct MathStyleContext {
    /// Active TeX Appendix G math style (`Display`, `Text`, `Script`, `ScriptScript`, cramped variants).
    pub math_style: MathStyle,
    /// Base font size in CSS pixels at text/display scale (e.g. `16.0` for 12pt).
    pub base_font_size_px: f64,
    /// Active font family override for math symbols.
    pub font_family: String,
    /// Active text font family for prose (`\intertext`), equation tags, and chemical conditions.
    pub text_font_family: String,
    /// Default math font style modifier (italic variables vs upright/bold/etc.).
    pub font_style: EqFontStyle,
    /// Primary foreground ink color.
    pub foreground: PaintColor,
    /// Optional opaque canvas backdrop fill color (`None` = transparent).
    pub background: Option<PaintColor>,
    /// Backdrop color used for arrow crossing whiteout masks and Feynman slash halos.
    pub whiteout_color: PaintColor,
    /// Outer margin padding added around the laid-out equation scene in pixels.
    pub padding_px: f64,
    /// Optional target page/column width in pixels (used for `align`/`flalign` centering and tag placement).
    pub column_width_px: Option<f64>,
    /// Default equation number placement side (`Right` = `reqno`, `Left` = `leqno`).
    pub number_side: EqNumberSide,
    /// Optional accessibility speech narration locale (`Some(En)` / `Some(Ko)`).
    pub speech_locale: Option<SpeechLocale>,
}

impl Default for MathStyleContext {
    fn default() -> Self {
        Self::new(16.0)
    }
}

impl MathStyleContext {
    /// Create a display-mode style context at the given base font size in CSS pixels.
    pub fn new(base_font_size_px: f64) -> Self {
        let safe_size = if base_font_size_px.is_finite() {
            base_font_size_px.clamp(MIN_FONT_SIZE_PX, 240.0)
        } else {
            16.0
        };
        Self {
            math_style: MathStyle::Display,
            base_font_size_px: safe_size,
            font_family: ENGINE_PRO_MATH_FONT.to_string(),
            text_font_family: ENGINE_PRO_TEXT_FONT.to_string(),
            font_style: EqFontStyle::Default,
            foreground: PaintColor::BLACK,
            background: None,
            whiteout_color: PaintColor::WHITE,
            padding_px: 4.0,
            column_width_px: None,
            number_side: EqNumberSide::Right,
            speech_locale: Some(SpeechLocale::En),
        }
    }

    /// Derive a new context with a different TeX [`MathStyle`].
    pub fn with_style(&self, style: MathStyle) -> Self {
        let mut next = self.clone();
        next.math_style = style;
        next
    }

    /// Derive the first-level script style context (superscript/subscript/diagram label scale).
    pub fn for_script(&self) -> Self {
        self.with_style(self.math_style.superscript_style())
    }

    /// Derive the cramped subscript style context.
    pub fn for_subscript(&self) -> Self {
        self.with_style(self.math_style.subscript_style())
    }

    /// Derive the second-level scriptscript style context.
    pub fn for_scriptscript(&self) -> Self {
        self.with_style(MathStyle::ScriptScript)
    }

    /// Derive the inline text style context.
    pub fn for_text(&self) -> Self {
        self.with_style(MathStyle::Text)
    }

    /// Derive the cramped variant of the active style.
    pub fn for_cramped(&self) -> Self {
        self.with_style(self.math_style.cramp())
    }

    /// Derive a context with an overridden foreground [`PaintColor`].
    pub fn with_foreground(&self, color: PaintColor) -> Self {
        let mut next = self.clone();
        next.foreground = color;
        next
    }

    /// Derive a context with a specified optional canvas background fill color.
    pub fn with_background(&self, bg: Option<PaintColor>) -> Self {
        let mut next = self.clone();
        next.background = bg;
        if let Some(c) = bg {
            next.whiteout_color = c;
        }
        next
    }

    /// Derive a context with an explicit outer padding in pixels.
    pub fn with_padding(&self, padding_px: f64) -> Self {
        let mut next = self.clone();
        next.padding_px = sanitize_dim(padding_px);
        next
    }

    /// Derive a context with a target display column width in pixels.
    pub fn with_column_width(&self, width_px: Option<f64>) -> Self {
        let mut next = self.clone();
        next.column_width_px = width_px.map(|w| sanitize_dim(w).max(40.0));
        next
    }

    /// Derive a context with a custom font style modifier (e.g. `EqFontStyle::Roman`).
    pub fn with_font_style(&self, style: EqFontStyle) -> Self {
        let mut next = self.clone();
        next.font_style = style;
        next
    }

    /// Compute the resolved TeX Appendix G metrics for the active style and base size.
    pub fn metrics(&self) -> TexMathMetrics {
        TexMathMetrics::for_style(self.base_font_size_px, self.math_style)
    }

    /// Resolved effective font size in pixels for the active style.
    #[inline]
    pub fn effective_font_size_px(&self) -> f64 {
        self.metrics().em.max(MIN_FONT_SIZE_PX)
    }

    /// Height of the math axis above the baseline in pixels (`sigma_22`).
    #[inline]
    pub fn axis_height_px(&self) -> f64 {
        self.metrics().axis_height
    }

    /// Default rule thickness in pixels (`xi_8`, clamped >= 0.75px).
    #[inline]
    pub fn rule_thickness_px(&self) -> f64 {
        self.metrics().rule_thickness.max(0.75)
    }

    /// Foreground color projected to v1 [`ColorRef`] for compatibility with `visual_pro`.
    #[inline]
    pub fn foreground_ref(&self) -> ColorRef {
        self.foreground.to_color_ref()
    }
}

/// Summary geometry and Paint IR statistics for a rendered [`AdvEquationScene`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdvEquationMetrics {
    pub command_count: usize,
    pub text_run_count: usize,
    pub vector_path_count: usize,
    pub line_count: usize,
    pub ellipse_count: usize,
    pub rect_count: usize,
    pub row_count: usize,
    pub col_count: usize,
    pub crossing_count: usize,
}

/// Unified advanced equation rendering output wrapping a Paint IR v2 [`SceneLayerTree`].
#[derive(Debug, Clone)]
pub struct AdvEquationScene {
    /// Validated hierarchical Paint IR v2 scene graph ready for SVG/PDF/PNG/Canvas replay.
    pub tree: SceneLayerTree,
    /// Total scene width including outer padding in CSS pixels.
    pub width_px: f64,
    /// Total scene height including outer padding in CSS pixels.
    pub height_px: f64,
    /// Primary text baseline measured downward from top of scene (`y = 0`).
    pub baseline_px: f64,
    /// Mathematical horizontal axis measured downward from top of scene (`y = 0`).
    pub math_axis_px: f64,
    /// Outer padding applied around the equation content in CSS pixels.
    pub padding_px: f64,
    /// Classification of the rendered mathematical construct.
    pub kind: AdvEquationKind,
    /// Optional natural-language accessibility description (for PDF/UA `/Alt` / ARIA).
    pub speech: Option<String>,
    /// Structural command and layout metrics.
    pub metrics: AdvEquationMetrics,
}

impl AdvEquationScene {
    /// Run the structural Paint IR v2 validator on this scene's [`SceneLayerTree`].
    pub fn validate(&self) -> PaintValidationReport {
        validate_scene_tree(&self.tree, None)
    }

    /// Flatten all planes in canonical z-order into a flat `PaintCommand` stream.
    pub fn flatten_commands(&self) -> Vec<PaintCommand> {
        self.tree.flatten_to_commands()
    }

    /// Lower the hierarchical v2 scene tree into a legacy v1 [`PageLayerTree`].
    pub fn to_v1_page(&self) -> PageLayerTree {
        self.tree.to_v1()
    }

    /// Return the tight outer bounding rectangle of the scene.
    pub fn bounds(&self) -> RectPx {
        make_rect(0.0, 0.0, self.width_px, self.height_px)
    }
}

/// Unified polymorphic input accepted by [`EquationEnginePro::render_unified`].
#[derive(Debug, Clone)]
pub enum AdvEquationInput {
    AlignedSystem(AlignedSystemSpec),
    PartitionedMatrix(PartitionedMatrixSpec),
    CommutativeDiagram(CommutativeDiagramSpec),
    Physics(PhysicsExpr),
    ChemReaction(ChemReactionSpec),
    HancomScript(String),
    Latex(String),
    MathMl(String),
    Omml(String),
    Ast(EqNode),
}

/// Complete Advanced Mathematical Typesetting Engine unifying aligned systems,
/// partitioned matrices, commutative diagrams, physics/tensor notation, chemical
/// equilibria, and MathML/OMML/LaTeX/Hancom Script visual rendering.
#[derive(Debug, Clone)]
pub struct EquationEnginePro {
    pub ctx: MathStyleContext,
}

impl Default for EquationEnginePro {
    fn default() -> Self {
        Self::new(MathStyleContext::default())
    }
}

impl EquationEnginePro {
    /// Create a new engine instance configured with `ctx`.
    pub fn new(ctx: MathStyleContext) -> Self {
        Self { ctx }
    }

    /// Create an engine instance with default styling at `base_font_size_px`.
    pub fn with_font_size(base_font_size_px: f64) -> Self {
        Self::new(MathStyleContext::new(base_font_size_px))
    }

    /// Render a multi-row aligned equation system (`align`, `gather`, `cases`, `split`,
    /// `eqnarray`, Hancom `eqalign`/`pile`/`lpile`/`rpile`) into an [`AdvEquationScene`].
    pub fn render_aligned_system(&self, spec: &AlignedSystemSpec) -> AdvEquationScene {
        let layout = solve_aligned_system(spec, &self.ctx);
        let mut metrics = collect_command_metrics(&layout.commands);
        metrics.row_count = layout.rows.len();
        metrics.col_count = layout.columns.len();
        let baseline_px = layout
            .rows
            .first()
            .map_or(layout.math_axis_y_px + self.ctx.axis_height_px(), |r| {
                r.baseline_y_px
            });
        wrap_equation_scene(
            &self.ctx,
            AdvEquationKind::AlignedSystem,
            layout.total_width_px,
            layout.total_height_px,
            baseline_px,
            layout.math_axis_y_px,
            layout.layer_node,
            metrics,
            None,
        )
    }

    /// Render a partitioned or augmented matrix (`[A | b]`, block matrices, `bordermatrix`)
    /// into an [`AdvEquationScene`].
    pub fn render_partitioned_matrix(&self, spec: &PartitionedMatrixSpec) -> AdvEquationScene {
        let layout = solve_partitioned_matrix(spec, &self.ctx);
        let mut metrics = collect_command_metrics(&layout.commands);
        metrics.row_count = layout.row_heights.len();
        metrics.col_count = layout.col_widths.len();
        let baseline_px = layout.math_axis_y_px + self.ctx.axis_height_px();
        wrap_equation_scene(
            &self.ctx,
            AdvEquationKind::PartitionedMatrix,
            layout.total_width_px,
            layout.total_height_px,
            baseline_px,
            layout.math_axis_y_px,
            layout.layer_node,
            metrics,
            None,
        )
    }

    /// Render a 2D commutative diagram with automatic arrow clipping, crossing whiteout masks,
    /// and collision-free labels into an [`AdvEquationScene`].
    pub fn render_commutative_diagram(&self, spec: &CommutativeDiagramSpec) -> AdvEquationScene {
        let layout = solve_commutative_diagram(spec, &self.ctx);
        let mut metrics = collect_command_metrics(&layout.commands);
        metrics.row_count = layout.rows;
        metrics.col_count = layout.cols;
        metrics.crossing_count = layout.crossings.len();
        let baseline_px = layout.math_axis_y_px + self.ctx.axis_height_px();
        wrap_equation_scene(
            &self.ctx,
            AdvEquationKind::CommutativeDiagram,
            layout.total_width_px,
            layout.total_height_px,
            baseline_px,
            layout.math_axis_y_px,
            layout.layer_node,
            metrics,
            None,
        )
    }

    /// Render a physics / tensor / derivation expression into an [`AdvEquationScene`].
    pub fn render_physics_expression(&self, expr: &PhysicsExpr) -> AdvEquationScene {
        let layout = layout_physics_expr(expr, &self.ctx);
        let metrics = collect_command_metrics(&layout.commands);
        wrap_equation_scene(
            &self.ctx,
            AdvEquationKind::PhysicsTensor,
            layout.width_px,
            layout.height_px,
            layout.baseline_px,
            layout.math_axis_y_px,
            layout.layer_node,
            metrics,
            None,
        )
    }

    /// Render a chemical reaction with equilibrium arrows and above/below conditions.
    pub fn render_chemical_reaction(&self, spec: &ChemReactionSpec) -> AdvEquationScene {
        let layout = layout_chem_reaction(spec, &self.ctx);
        let mut metrics = collect_command_metrics(&layout.commands);
        metrics.col_count = layout.term_rects.len();
        metrics.row_count = 1;
        wrap_equation_scene(
            &self.ctx,
            AdvEquationKind::ChemicalReaction,
            layout.width_px,
            layout.height_px,
            layout.baseline_px,
            layout.math_axis_y_px,
            layout.layer_node,
            metrics,
            None,
        )
    }

    /// Render a Hancom Equation Script v6.0 string, routing `eqalign`/`pile`/`lpile`/`rpile`/`cases`
    /// through the advanced multi-row solver and falling back to TeX Appendix G layout.
    pub fn render_hancom_script(&self, script: &str) -> AdvEquationScene {
        if let Some(aligned) = parse_hancom_aligned_env(script) {
            let mut scene = self.render_aligned_system(&aligned);
            scene.kind = AdvEquationKind::HancomScript;
            return scene;
        }
        let ast = parse_equation(script);
        let mut scene = self.render_ast(&ast);
        scene.kind = AdvEquationKind::HancomScript;
        scene
    }

    /// Render a LaTeX math expression, automatically dispatching aligned environments,
    /// partitioned/border matrices, and physics macros (`\bra`, `\ket`, `\braket`, `\mel`,
    /// `\slashed`, `\cancel`, `\bcancel`, `\xcancel`, `\boxed`) before falling back to the
    /// general LaTeX bridge AST.
    pub fn render_latex(&self, latex: &str) -> AdvEquationScene {
        let trimmed = latex.trim();
        if let Some(aligned) = parse_latex_aligned_env(trimmed) {
            let mut scene = self.render_aligned_system(&aligned);
            scene.kind = AdvEquationKind::Latex;
            return scene;
        }
        if let Some(matrix) = parse_latex_matrix_env(trimmed) {
            let mut scene = self.render_partitioned_matrix(&matrix);
            scene.kind = AdvEquationKind::Latex;
            return scene;
        }
        if let Some(phys) = parse_latex_physics_macro(trimmed) {
            let mut scene = self.render_physics_expression(&phys);
            scene.kind = AdvEquationKind::Latex;
            return scene;
        }
        let ast = latex_to_ast(trimmed);
        let mut scene = self.render_ast(&ast);
        scene.kind = AdvEquationKind::Latex;
        scene
    }

    /// Parse W3C Presentation MathML 3.0 XML and render it into a Paint IR v2 [`AdvEquationScene`].
    pub fn render_mathml(&self, xml: &str) -> Result<AdvEquationScene> {
        let ast = mathml_to_ast(xml)?;
        let mut scene = self.render_ast(&ast);
        scene.kind = AdvEquationKind::MathMl;
        Ok(scene)
    }

    /// Parse Office Open XML Math (OMML) markup and render it into a Paint IR v2 [`AdvEquationScene`].
    pub fn render_omml(&self, xml: &str) -> Result<AdvEquationScene> {
        let ast = omml_to_ast(xml)?;
        let mut scene = self.render_ast(&ast);
        scene.kind = AdvEquationKind::Omml;
        Ok(scene)
    }

    /// Render a parsed [`EqNode`] AST using the TeX Appendix G 8-style visual engine
    /// directly into a validated Paint IR v2 [`AdvEquationScene`].
    pub fn render_ast(&self, node: &EqNode) -> AdvEquationScene {
        let bx = layout_expr_box(node, &self.ctx);
        let cmds = emit_layout_box_cmds(&bx, 0.0, 0.0);
        let mut metrics = collect_command_metrics(&cmds);
        metrics.row_count = 1;
        metrics.col_count = 1;
        let speech = self.ctx.speech_locale.map(|loc| node_to_speech(node, loc));
        let axis_y = (bx.baseline - self.ctx.axis_height_px()).max(0.0);
        let layer = LayerNode::semantic_group(SemanticRole::Equation, vec![LayerNode::leaf(cmds)]);
        wrap_equation_scene(
            &self.ctx,
            AdvEquationKind::Ast,
            bx.width,
            bx.height,
            bx.baseline,
            axis_y,
            layer,
            metrics,
            speech,
        )
    }

    /// Dispatch any [`AdvEquationInput`] variant through the unified advanced typesetting pipeline.
    pub fn render_unified(&self, input: &AdvEquationInput) -> Result<AdvEquationScene> {
        match input {
            AdvEquationInput::AlignedSystem(spec) => Ok(self.render_aligned_system(spec)),
            AdvEquationInput::PartitionedMatrix(spec) => Ok(self.render_partitioned_matrix(spec)),
            AdvEquationInput::CommutativeDiagram(spec) => Ok(self.render_commutative_diagram(spec)),
            AdvEquationInput::Physics(expr) => Ok(self.render_physics_expression(expr)),
            AdvEquationInput::ChemReaction(spec) => Ok(self.render_chemical_reaction(spec)),
            AdvEquationInput::HancomScript(script) => Ok(self.render_hancom_script(script)),
            AdvEquationInput::Latex(latex) => Ok(self.render_latex(latex)),
            AdvEquationInput::MathMl(xml) => self.render_mathml(xml),
            AdvEquationInput::Omml(xml) => self.render_omml(xml),
            AdvEquationInput::Ast(node) => Ok(self.render_ast(node)),
        }
    }
}

// ---------------------------------------------------------------------------
// Shared Paint IR v2 & Box Layout Helpers
// ---------------------------------------------------------------------------

/// Clamp any coordinate to a guaranteed finite value (replacing NaN/Inf with `0.0`).
#[inline]
pub fn sanitize_coord(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// Clamp any dimension to a guaranteed finite, non-negative value.
#[inline]
pub fn sanitize_dim(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Construct a validated [`RectPx`] with finite coordinates and non-negative width/height.
#[inline]
pub fn make_rect(x: f64, y: f64, width: f64, height: f64) -> RectPx {
    RectPx {
        x: sanitize_coord(x),
        y: sanitize_coord(y),
        width: sanitize_dim(width),
        height: sanitize_dim(height),
    }
}

/// Estimate horizontal advance width in pixels for a plain prose or equation tag string.
pub fn measure_plain_text_px(text: &str, font_size_px: f64) -> f64 {
    let sz = sanitize_dim(font_size_px).max(MIN_FONT_SIZE_PX);
    let mut advance = 0.0;
    for ch in text.chars() {
        let factor = if ch.is_whitespace() {
            0.30
        } else if ch.is_ascii_digit() {
            0.54
        } else if matches!(
            ch,
            '(' | ')' | '[' | ']' | '.' | ',' | ':' | ';' | '|' | 'i' | 'l'
        ) {
            0.34
        } else if matches!(ch, 'm' | 'w' | 'M' | 'W') {
            0.78
        } else if ch.is_ascii() {
            0.56
        } else if ('\u{AC00}'..='\u{D7AF}').contains(&ch) || ('\u{4E00}'..='\u{9FFF}').contains(&ch)
        {
            0.96
        } else {
            0.62
        };
        advance += sz * factor;
    }
    advance.max(if text.is_empty() { 0.0 } else { sz * 0.4 })
}

/// Build a Paint IR v2 [`PaintCommand::DrawText`] command with finite metrics.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_cmd(
    x: f64,
    y: f64,
    text: impl Into<String>,
    font_family: impl Into<String>,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    color: PaintColor,
    width_px: f64,
) -> PaintCommand {
    let text_str = text.into();
    let sz = sanitize_dim(font_size_px).max(MIN_FONT_SIZE_PX);
    let w = if width_px.is_finite() && width_px > 0.0 {
        width_px
    } else {
        measure_plain_text_px(&text_str, sz)
    };
    PaintCommand::DrawText {
        x: sanitize_coord(x),
        y: sanitize_coord(y),
        text: text_str,
        font_family: font_family.into(),
        font_resource_id: None,
        font_size_px: sz,
        bold,
        italic,
        color,
        width_px: sanitize_dim(w),
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    }
}

/// Build a Paint IR v2 [`PaintCommand::StrokeLine`] command.
pub fn stroke_line_cmd(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    stroke: StrokeStyle,
    color: PaintColor,
    border_style: BorderLineStyle,
) -> PaintCommand {
    PaintCommand::StrokeLine {
        x1: sanitize_coord(x1),
        y1: sanitize_coord(y1),
        x2: sanitize_coord(x2),
        y2: sanitize_coord(y2),
        stroke: sanitize_stroke(stroke),
        color,
        border_style,
    }
}

/// Build a Paint IR v2 [`PaintCommand::StrokePath`] command.
pub fn stroke_path_cmd(path: VectorPath, stroke: StrokeStyle, color: PaintColor) -> PaintCommand {
    PaintCommand::StrokePath {
        path: sanitize_path(path),
        stroke: sanitize_stroke(stroke),
        color,
    }
}

/// Build a Paint IR v2 [`PaintCommand::FillPath`] command with solid brush.
pub fn fill_path_cmd(path: VectorPath, color: PaintColor) -> PaintCommand {
    PaintCommand::FillPath {
        path: sanitize_path(path),
        fill_rule: FillRule::NonZero,
        brush: PaintBrush::solid(color),
    }
}

/// Build a Paint IR v2 [`PaintCommand::FillRect`] command with solid brush.
pub fn fill_rect_cmd(rect: RectPx, color: PaintColor) -> PaintCommand {
    PaintCommand::FillRect {
        rect: make_rect(rect.x, rect.y, rect.width, rect.height),
        brush: PaintBrush::solid(color),
    }
}

/// Build a Paint IR v2 [`PaintCommand::StrokeRect`] command.
pub fn stroke_rect_cmd(rect: RectPx, stroke: StrokeStyle, color: PaintColor) -> PaintCommand {
    PaintCommand::StrokeRect {
        rect: make_rect(rect.x, rect.y, rect.width, rect.height),
        stroke: sanitize_stroke(stroke),
        color,
    }
}

/// Build a filled circle [`PaintCommand::DrawEllipse`] command (used for ellipsis dots & nodes).
pub fn draw_circle_cmd(cx: f64, cy: f64, radius: f64, color: PaintColor) -> PaintCommand {
    let r = sanitize_dim(radius);
    PaintCommand::DrawEllipse {
        cx: sanitize_coord(cx),
        cy: sanitize_coord(cy),
        rx: r,
        ry: r,
        fill: Some(PaintBrush::solid(color)),
        stroke: None,
    }
}

/// Sanitize a [`StrokeStyle`] so width, dash lengths, offset, and miter limit always pass validation.
pub fn sanitize_stroke(mut st: StrokeStyle) -> StrokeStyle {
    st.width = sanitize_dim(st.width);
    st.dash_offset = sanitize_coord(st.dash_offset);
    st.miter_limit = if st.miter_limit.is_finite() && st.miter_limit >= 1.0 {
        st.miter_limit
    } else {
        4.0
    };
    st.dash_array.retain(|d| d.is_finite() && *d >= 0.0);
    st
}

/// Construct a round-capped solid [`StrokeStyle`].
pub fn round_stroke(width: f64) -> StrokeStyle {
    StrokeStyle {
        width: sanitize_dim(width),
        dash_array: Vec::new(),
        dash_offset: 0.0,
        cap: LineCap::Round,
        join: LineJoin::Round,
        miter_limit: 4.0,
    }
}

/// Sanitize a [`VectorPath`] so every coordinate is guaranteed finite.
pub fn sanitize_path(path: VectorPath) -> VectorPath {
    let verbs = path
        .verbs
        .into_iter()
        .map(|v| match v {
            PathVerb::MoveTo { x, y } => PathVerb::MoveTo {
                x: sanitize_coord(x),
                y: sanitize_coord(y),
            },
            PathVerb::LineTo { x, y } => PathVerb::LineTo {
                x: sanitize_coord(x),
                y: sanitize_coord(y),
            },
            PathVerb::QuadTo { x1, y1, x, y } => PathVerb::QuadTo {
                x1: sanitize_coord(x1),
                y1: sanitize_coord(y1),
                x: sanitize_coord(x),
                y: sanitize_coord(y),
            },
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => PathVerb::CubicTo {
                x1: sanitize_coord(x1),
                y1: sanitize_coord(y1),
                x2: sanitize_coord(x2),
                y2: sanitize_coord(y2),
                x: sanitize_coord(x),
                y: sanitize_coord(y),
            },
            PathVerb::Close => PathVerb::Close,
        })
        .collect();
    VectorPath::from_verbs(verbs)
}

/// Lay out an [`EqNode`] with TeX Appendix G 8-style metrics from `ctx`.
pub fn layout_expr_box(node: &EqNode, ctx: &MathStyleContext) -> EqLayoutBox {
    layout_node_tex(
        node,
        ctx.base_font_size_px,
        ctx.math_style,
        ctx.foreground_ref(),
        ctx.font_style,
    )
}

/// Parse and lay out a Hancom/LaTeX math snippet string under `ctx`.
pub fn layout_script_box(script: &str, ctx: &MathStyleContext) -> EqLayoutBox {
    let trimmed = script.trim();
    if trimmed.is_empty() {
        let em = ctx.effective_font_size_px();
        return EqLayoutBox {
            width: 0.0,
            height: em * 1.16,
            baseline: em * 0.88,
            ops: Vec::new(),
        };
    }
    let ast = if trimmed.contains('\\') {
        latex_to_ast(trimmed)
    } else {
        parse_equation(trimmed)
    };
    layout_expr_box(&ast, ctx)
}

/// Convert an [`EqLayoutBox`]'s v1 `PaintOp`s shifted by `(dx, dy)` into Paint IR v2 commands.
pub fn emit_layout_box_cmds(bx: &EqLayoutBox, dx: f64, dy: f64) -> Vec<PaintCommand> {
    if bx.ops.is_empty() {
        return Vec::new();
    }
    let mut shifted = Vec::with_capacity(bx.ops.len());
    offset_ops(
        &mut shifted,
        &bx.ops,
        sanitize_coord(dx),
        sanitize_coord(dy),
    );
    paint_ops_to_commands(&shifted)
}

/// Convert an optical [`DelimiterAssembly`] into Paint IR v2 commands.
pub fn emit_delimiter_cmds(asm: &DelimiterAssembly) -> Vec<PaintCommand> {
    paint_ops_to_commands(&asm.ops)
}

/// Shift a slice of Paint IR v2 commands by `(dx, dy)` using a single Transform group or
/// direct coordinate translation for flat leaf commands.
pub fn translate_commands(cmds: &[PaintCommand], dx: f64, dy: f64) -> Vec<PaintCommand> {
    let tx = sanitize_coord(dx);
    let ty = sanitize_coord(dy);
    if tx.abs() <= 1e-9 && ty.abs() <= 1e-9 {
        return cmds.to_vec();
    }
    cmds.iter()
        .map(|cmd| translate_single_command(cmd, tx, ty))
        .collect()
}

fn translate_path(path: &VectorPath, dx: f64, dy: f64) -> VectorPath {
    let verbs = path
        .verbs
        .iter()
        .map(|v| match *v {
            PathVerb::MoveTo { x, y } => PathVerb::MoveTo {
                x: x + dx,
                y: y + dy,
            },
            PathVerb::LineTo { x, y } => PathVerb::LineTo {
                x: x + dx,
                y: y + dy,
            },
            PathVerb::QuadTo { x1, y1, x, y } => PathVerb::QuadTo {
                x1: x1 + dx,
                y1: y1 + dy,
                x: x + dx,
                y: y + dy,
            },
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => PathVerb::CubicTo {
                x1: x1 + dx,
                y1: y1 + dy,
                x2: x2 + dx,
                y2: y2 + dy,
                x: x + dx,
                y: y + dy,
            },
            PathVerb::Close => PathVerb::Close,
        })
        .collect();
    VectorPath::from_verbs(verbs)
}

fn translate_single_command(cmd: &PaintCommand, dx: f64, dy: f64) -> PaintCommand {
    match cmd {
        PaintCommand::FillRect { rect, brush } => PaintCommand::FillRect {
            rect: make_rect(rect.x + dx, rect.y + dy, rect.width, rect.height),
            brush: brush.clone(),
        },
        PaintCommand::StrokeRect {
            rect,
            stroke,
            color,
        } => PaintCommand::StrokeRect {
            rect: make_rect(rect.x + dx, rect.y + dy, rect.width, rect.height),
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
            x1: x1 + dx,
            y1: y1 + dy,
            x2: x2 + dx,
            y2: y2 + dy,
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
            cx: cx + dx,
            cy: cy + dy,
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
            path: translate_path(path, dx, dy),
            fill_rule: *fill_rule,
            brush: brush.clone(),
        },
        PaintCommand::StrokePath {
            path,
            stroke,
            color,
        } => PaintCommand::StrokePath {
            path: translate_path(path, dx, dy),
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
            x: x + dx,
            y: y + dy,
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
            x: x + dx,
            y: y + dy,
            path: translate_path(path, dx, dy),
            fill: *fill,
            stroke: stroke.clone(),
        },
        other => other.clone(),
    }
}

/// Count command categories across a flat slice of [`PaintCommand`]s.
pub fn collect_command_metrics(cmds: &[PaintCommand]) -> AdvEquationMetrics {
    let mut m = AdvEquationMetrics {
        command_count: cmds.len(),
        ..AdvEquationMetrics::default()
    };
    for cmd in cmds {
        match cmd {
            PaintCommand::DrawText { .. } => m.text_run_count += 1,
            PaintCommand::FillPath { .. }
            | PaintCommand::StrokePath { .. }
            | PaintCommand::DrawGlyphOutline { .. } => m.vector_path_count += 1,
            PaintCommand::StrokeLine { .. } => m.line_count += 1,
            PaintCommand::DrawEllipse { .. } => m.ellipse_count += 1,
            PaintCommand::FillRect { .. } | PaintCommand::StrokeRect { .. } => m.rect_count += 1,
            _ => {}
        }
    }
    m
}

/// Assemble a complete, padded, validated [`AdvEquationScene`] from a content [`LayerNode`].
#[allow(clippy::too_many_arguments)]
pub fn wrap_equation_scene(
    ctx: &MathStyleContext,
    kind: AdvEquationKind,
    content_width_px: f64,
    content_height_px: f64,
    content_baseline_px: f64,
    content_axis_y_px: f64,
    content_node: LayerNode,
    metrics: AdvEquationMetrics,
    speech: Option<String>,
) -> AdvEquationScene {
    let pad = sanitize_dim(ctx.padding_px);
    let total_w = (sanitize_dim(content_width_px) + 2.0 * pad).max(MIN_SCENE_DIM_PX);
    let total_h = (sanitize_dim(content_height_px) + 2.0 * pad).max(MIN_SCENE_DIM_PX);
    let mut tree = SceneLayerTree::new(0, total_w, total_h);

    if let Some(bg) = ctx.background {
        tree.push_node(
            PaintPlane::MasterBackground,
            LayerNode::leaf(vec![fill_rect_cmd(
                make_rect(0.0, 0.0, total_w, total_h),
                bg,
            )]),
        );
    }

    let root_transform = if pad > 1e-9 {
        Some(Transform2D::translate(pad, pad))
    } else {
        None
    };

    let root_group = LayerNode::Group {
        transform: root_transform,
        clip: None,
        opacity: 1.0,
        blend_mode: crate::paint::BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Equation),
            id: None,
            label: Some(kind.semantic_label().to_string()),
            z_order: 0,
            editor_only: false,
        }),
        children: vec![content_node],
    };

    tree.push_node(PaintPlane::FlowContent, root_group);

    AdvEquationScene {
        tree,
        width_px: total_w,
        height_px: total_h,
        baseline_px: sanitize_coord(content_baseline_px) + pad,
        math_axis_px: sanitize_coord(content_axis_y_px) + pad,
        padding_px: pad,
        kind,
        speech,
        metrics,
    }
}
