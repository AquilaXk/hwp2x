//! Automatic Narrow-Column Equation Line-Wrapping & Breakpoint Scorer
//! (TeX / MathML 3 `linebreak` rules + Hancom / Korean KS / ISO 80000-2 operator duplication).
//!
//! Features:
//! - Semantic operator break classification (`Implication` / `Relation` > `Additive` >
//!   `CommaPunct` > `Multiplicative`), distinguishing binary vs unary signs (`-x` never splits)
//! - Structural nesting penalty scoring across delimiter (`(...)`, `[...]`, `{...}`),
//!   fraction, and radical depths so top-level breaks are strongly preferred over nested breaks
//! - Knuth-Plass-style dynamic programming optimal multi-line breakpoint solver accounting for
//!   continuation indents and duplicated operator widths
//! - Configurable operator break placement: `AfterBreak` (AMS/TeX), `BeforeBreak`, and
//!   `DuplicateBoth` (Hancom / Korean / ISO 80000-2 style repeating operators on both lines)
//! - Clean wrapped line alignment: `AlignToFirstRelation` (`=`), `HangingIndent`, `LeftAlign`,
//!   and `Multline`
//! - Direct Paint IR v2 [`SceneLayerTree`] rendering passing `validate_scene_tree`.
//!
//! 100% pure Rust Edition 2024, zero `unsafe`, zero `std::time` (fully `wasm32`-safe).

use crate::paint::{
    BlendMode, GroupMetadata, LayerNode, PaintColor, PaintCommand, PaintPlane, SceneLayerTree,
    SemanticRole, Transform2D, paint_ops_to_commands,
};
use crate::renderer::equation::render::offset_ops;
use crate::renderer::equation::visual_pro::{MathStyle, layout_node_tex};
use crate::renderer::equation::{EqFontStyle, EqLayoutBox, EqNode, parse_equation};

use super::vector_constructs::wrap_commands_to_scene_tree;

/// Semantic operator class determining base line-break preference per TeX & MathML 3 rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BreakOpClass {
    /// Logical implication & map arrows (`⇒`, `⇔`, `→`, `⟹`, `⟺`, `↦`): most preferred.
    Implication,
    /// Equality & order relations (`=`, `≠`, `≤`, `≥`, `<`, `>`, `≡`, `≈`, `∈`, `⊆`, ...).
    Relation,
    /// Binary additive & set-union operators (`+`, `-`, `−`, `±`, `∓`, `⊕`, `∪`, `∨`).
    Additive,
    /// Top-level list / tuple separators (`,`, `;`).
    CommaPunct,
    /// Binary multiplicative & set-intersection operators (`·`, `×`, `÷`, `∗`, `⊗`, `∩`, `∧`).
    Multiplicative,
    /// Non-breakable atom (identifier, number, unary sign, delimiter, fraction, matrix).
    NonBreakable,
}

impl BreakOpClass {
    /// Returns `true` if a line break may be placed at this operator class.
    #[inline]
    pub const fn is_breakable(self) -> bool {
        !matches!(self, Self::NonBreakable)
    }

    /// Returns `true` for relation-tier operators (`Implication` or `Relation`).
    #[inline]
    pub const fn is_relation_tier(self) -> bool {
        matches!(self, Self::Implication | Self::Relation)
    }

    /// Returns `true` for binary arithmetic/logical operators (`Additive` or `Multiplicative`).
    #[inline]
    pub const fn is_binary_tier(self) -> bool {
        matches!(self, Self::Additive | Self::Multiplicative)
    }
}

/// Configurable penalty weights for TeX / MathML 3 equation breakpoint scoring.
#[derive(Debug, Clone, PartialEq)]
pub struct BreakPenaltyModel {
    pub implication_penalty: u32,
    pub relation_penalty: u32,
    pub additive_penalty: u32,
    pub comma_penalty: u32,
    pub multiplicative_penalty: u32,
    /// Additive penalty per level of enclosing parentheses/brackets/braces (`paren_depth`).
    pub paren_depth_penalty: u32,
    /// Additive penalty per level of enclosing fraction/binomial depth (`frac_depth`).
    pub frac_depth_penalty: u32,
    /// Additive penalty per level of enclosing radical depth (`radical_depth`).
    pub radical_depth_penalty: u32,
    /// Extra penalty for creating a very short line (`fill_ratio < 0.25`).
    pub short_line_penalty: u32,
    /// Demerit weight for underfull line raggedness (`(1 - fill_ratio)^2 * ragged_weight`).
    pub ragged_weight: f64,
    /// Per-pixel overflow penalty when a line cannot avoid exceeding `max_width_px`.
    pub overflow_per_px_penalty: f64,
}

impl Default for BreakPenaltyModel {
    fn default() -> Self {
        Self {
            implication_penalty: 80,
            relation_penalty: 100,
            additive_penalty: 240,
            comma_penalty: 320,
            multiplicative_penalty: 460,
            paren_depth_penalty: 650,
            frac_depth_penalty: 1_200,
            radical_depth_penalty: 1_400,
            short_line_penalty: 180,
            ragged_weight: 260.0,
            overflow_per_px_penalty: 25_000.0,
        }
    }
}

impl BreakPenaltyModel {
    /// Base operator penalty for `class`.
    pub const fn base_penalty(&self, class: BreakOpClass) -> u32 {
        match class {
            BreakOpClass::Implication => self.implication_penalty,
            BreakOpClass::Relation => self.relation_penalty,
            BreakOpClass::Additive => self.additive_penalty,
            BreakOpClass::CommaPunct => self.comma_penalty,
            BreakOpClass::Multiplicative => self.multiplicative_penalty,
            BreakOpClass::NonBreakable => 100_000,
        }
    }

    /// Compute total structural penalty for breaking at `class` with the given nesting depths.
    pub fn structural_penalty(
        &self,
        class: BreakOpClass,
        paren_depth: u16,
        frac_depth: u16,
        radical_depth: u16,
    ) -> u32 {
        let base = self.base_penalty(class);
        let depth = u32::from(paren_depth)
            .saturating_mul(self.paren_depth_penalty)
            .saturating_add(u32::from(frac_depth).saturating_mul(self.frac_depth_penalty))
            .saturating_add(u32::from(radical_depth).saturating_mul(self.radical_depth_penalty));
        base.saturating_add(depth)
    }
}

/// Operator placement policy across line breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OperatorBreakStyle {
    /// Operator moves to the start of the continuation line (AMS-LaTeX / TeX / MathML 3 default).
    #[default]
    AfterBreak,
    /// Operator stays at the end of the broken line.
    BeforeBreak,
    /// Operator stays at the end of the broken line AND is duplicated at the start of the
    /// continuation line (Hancom / Korean KS / ISO 80000-2 mathematical typesetting convention).
    DuplicateBoth {
        duplicate_relations: bool,
        duplicate_binary_ops: bool,
    },
}

impl OperatorBreakStyle {
    /// AMS-LaTeX / TeX default: operator leads the continuation line.
    pub const fn ams_default() -> Self {
        Self::AfterBreak
    }

    /// Hancom / Korean / ISO 80000-2 style duplicating both relation and binary operators.
    pub const fn iso_80000_duplicate() -> Self {
        Self::DuplicateBoth {
            duplicate_relations: true,
            duplicate_binary_ops: true,
        }
    }

    /// Duplicate binary operators (`+`, `-`, `×`, `·`) while placing relations (`=`) after break.
    pub const fn duplicate_binary_only() -> Self {
        Self::DuplicateBoth {
            duplicate_relations: false,
            duplicate_binary_ops: true,
        }
    }

    /// Determine whether an operator of `class` stays on line `k` (trailing) and/or appears on
    /// line `k + 1` (leading). Returns `(keep_on_prev_line, emit_on_next_line)`.
    pub const fn placement_for(self, class: BreakOpClass) -> (bool, bool) {
        if matches!(class, BreakOpClass::CommaPunct) {
            // Commas/semicolons always stay at the end of the preceding line and never duplicate.
            return (true, false);
        }
        match self {
            Self::AfterBreak => (false, true),
            Self::BeforeBreak => (true, false),
            Self::DuplicateBoth {
                duplicate_relations,
                duplicate_binary_ops,
            } => {
                let dup = (class.is_relation_tier() && duplicate_relations)
                    || (class.is_binary_tier() && duplicate_binary_ops);
                if dup { (true, true) } else { (false, true) }
            }
        }
    }
}

/// Alignment policy for continuation lines produced by the narrow-column equation wrapper.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WrapAlignmentMode {
    /// Align continuation lines to the horizontal x-coordinate of the first top-level relation
    /// (`=`, `≤`, `≥`, `≡`, ...) on line 0. Falls back to `fallback_indent_em` if line 0 has no
    /// top-level relation.
    AlignToFirstRelation {
        /// If `true`, continuation lines starting with a non-relation operator (`+`, `-`) align
        /// just past the `=` operator's right edge (classic AMS RHS alignment).
        align_rhs_past_op: bool,
        fallback_indent_em: f64,
    },
    /// Indent all continuation lines by a fixed hanging indent in `em` units.
    HangingIndent { indent_em: f64 },
    /// Left-align every line at `x = 0`.
    LeftAlign,
    /// AMS `multline` layout: first line left-aligned, middle lines centered, last line right-aligned.
    Multline,
}

impl Default for WrapAlignmentMode {
    fn default() -> Self {
        Self::AlignToFirstRelation {
            align_rhs_past_op: false,
            fallback_indent_em: 2.0,
        }
    }
}

/// Complete configuration for the narrow-column equation line-wrapper.
#[derive(Debug, Clone, PartialEq)]
pub struct EqWrapConfig {
    /// Maximum target column width in CSS pixels.
    pub max_width_px: f64,
    /// Base font size in CSS pixels.
    pub font_size_px: f64,
    /// Active TeX Appendix G math style.
    pub math_style: MathStyle,
    /// Foreground ink color.
    pub color: PaintColor,
    /// Vertical line-to-line gap in CSS pixels (defaults to `font_size_px * 0.42`).
    pub line_gap_px: f64,
    /// Operator placement / duplication policy across breaks.
    pub operator_style: OperatorBreakStyle,
    /// Horizontal alignment policy for continuation lines.
    pub alignment: WrapAlignmentMode,
    /// Breakpoint penalty scoring model.
    pub penalties: BreakPenaltyModel,
    /// Allow breaking inside `EqNode::Delimited` when top-level breaks cannot fit `max_width_px`.
    pub allow_break_inside_delimited: bool,
}

impl EqWrapConfig {
    /// Create a default configuration for a narrow column of `max_width_px` at `font_size_px`.
    pub fn new(max_width_px: f64, font_size_px: f64) -> Self {
        let fs = if font_size_px.is_finite() {
            font_size_px.clamp(6.0, 240.0)
        } else {
            16.0
        };
        let mw = if max_width_px.is_finite() {
            max_width_px.max(24.0)
        } else {
            320.0
        };
        Self {
            max_width_px: mw,
            font_size_px: fs,
            math_style: MathStyle::Display,
            color: PaintColor::BLACK,
            line_gap_px: fs * 0.42,
            operator_style: OperatorBreakStyle::AfterBreak,
            alignment: WrapAlignmentMode::default(),
            penalties: BreakPenaltyModel::default(),
            allow_break_inside_delimited: true,
        }
    }

    pub fn with_operator_style(mut self, style: OperatorBreakStyle) -> Self {
        self.operator_style = style;
        self
    }

    pub fn with_alignment(mut self, alignment: WrapAlignmentMode) -> Self {
        self.alignment = alignment;
        self
    }

    pub fn with_penalties(mut self, penalties: BreakPenaltyModel) -> Self {
        self.penalties = penalties;
        self
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = color;
        self
    }
}

impl Default for EqWrapConfig {
    fn default() -> Self {
        Self::new(260.0, 16.0)
    }
}

/// Flattened, measured item in an equation token stream with nesting metadata.
#[derive(Debug, Clone)]
pub struct WrapItem {
    pub node: EqNode,
    pub op_class: BreakOpClass,
    pub paren_depth: u16,
    pub frac_depth: u16,
    pub radical_depth: u16,
    pub width_px: f64,
    pub ascent_px: f64,
    pub descent_px: f64,
    pub is_unary_sign: bool,
    pub layout_box: EqLayoutBox,
}

/// Detailed score breakdown for a candidate line-break position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakCandidate {
    /// Index of the operator item inside the flattened item stream.
    pub item_index: usize,
    /// Human-readable symbol string of the break operator (e.g. `"="`, `"+"`, `"×"`).
    pub symbol: String,
    pub op_class: BreakOpClass,
    pub paren_depth: u16,
    pub frac_depth: u16,
    pub radical_depth: u16,
    pub base_penalty: u32,
    pub depth_penalty: u32,
    pub total_penalty: u32,
}

/// Record of an actual breakpoint chosen by the optimal DP solver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenBreakpoint {
    pub item_index: usize,
    pub symbol: String,
    pub op_class: BreakOpClass,
    pub paren_depth: u16,
    pub total_penalty: u32,
    pub duplicated: bool,
}

/// Single wrapped output line with measured geometry and alignment offset.
#[derive(Debug, Clone)]
pub struct WrappedEquationLine {
    pub line_index: usize,
    pub nodes: Vec<EqNode>,
    pub indent_x_px: f64,
    pub content_width_px: f64,
    pub ascent_px: f64,
    pub descent_px: f64,
    pub height_px: f64,
    pub baseline_y_px: f64,
    /// Operator symbol repeated at the start of this line (if duplicated or moved after break).
    pub leading_op: Option<String>,
    /// Operator symbol remaining at the end of this line (if before break or duplicated).
    pub trailing_op: Option<String>,
    /// True if the operator at the start of this line is a duplicate of the previous line's trailing op.
    pub has_duplicated_leading_op: bool,
    /// Rendered Paint IR v2 commands for this line in local coordinates `(0, 0)`.
    pub commands: Vec<PaintCommand>,
}

/// Complete output of narrow-column equation line-wrapping.
#[derive(Debug, Clone)]
pub struct WrappedEquationResult {
    pub lines: Vec<WrappedEquationLine>,
    pub chosen_breaks: Vec<ChosenBreakpoint>,
    /// Every scored breakable operator candidate in the expression (for diagnostics & tests).
    pub all_candidates: Vec<BreakCandidate>,
    pub total_width_px: f64,
    pub total_height_px: f64,
    /// X-coordinate of the detected primary alignment relation (`=`) on line 0, if any.
    pub aligned_relation_x_px: Option<f64>,
    /// True if any single indivisible atom or line exceeded `config.max_width_px`.
    pub overflowed: bool,
}

impl WrappedEquationResult {
    /// Render all wrapped lines into a validated Paint IR v2 [`SceneLayerTree`].
    pub fn to_scene_tree(&self, padding_px: f64) -> SceneLayerTree {
        let pad = if padding_px.is_finite() {
            padding_px.max(0.0)
        } else {
            0.0
        };
        let total_w = (self.total_width_px + 2.0 * pad).max(1.0);
        let total_h = (self.total_height_px + 2.0 * pad).max(1.0);
        let mut tree = SceneLayerTree::new(0, total_w, total_h);

        let mut line_nodes = Vec::with_capacity(self.lines.len());
        let mut y_cursor = 0.0;
        for (idx, line) in self.lines.iter().enumerate() {
            let line_top = line.baseline_y_px - line.ascent_px;
            let ty = if line_top.is_finite() {
                line_top
            } else {
                y_cursor
            };
            let tx = if line.indent_x_px.is_finite() {
                line.indent_x_px.max(0.0)
            } else {
                0.0
            };
            line_nodes.push(LayerNode::Group {
                transform: Some(Transform2D::translate(tx, ty)),
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Equation),
                    id: Some(format!("eq-line-{idx}")),
                    label: Some(format!("wrapped-line-{idx}")),
                    z_order: idx as i32,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(line.commands.clone())],
            });
            y_cursor = ty + line.height_px;
        }

        let root_transform = if pad > 1e-9 {
            Some(Transform2D::translate(pad, pad))
        } else {
            None
        };
        tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::Group {
                transform: root_transform,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Equation),
                    id: None,
                    label: Some("wrapped-equation".to_string()),
                    z_order: 0,
                    editor_only: false,
                }),
                children: line_nodes,
            },
        );
        tree
    }

    /// Convenience helper producing a flat single-group scene tree.
    pub fn to_flat_scene_tree(&self, padding_px: f64) -> SceneLayerTree {
        let tree = self.to_scene_tree(padding_px);
        let cmds = tree.flatten_to_commands();
        wrap_commands_to_scene_tree(
            "wrapped-equation-flat",
            self.total_width_px,
            self.total_height_px,
            0.0,
            cmds,
        )
    }
}

// ---------------------------------------------------------------------------
// Symbol Classification & AST Flattening
// ---------------------------------------------------------------------------

/// Classify a math symbol string into its semantic [`BreakOpClass`].
pub fn classify_break_symbol(sym: &str) -> BreakOpClass {
    match sym.trim() {
        // Implication / logical arrows
        "⇒" | "⇐" | "⇔" | "→" | "←" | "↔" | "⟹" | "⟸" | "⟺" | "⟶" | "⟵" | "⟷" | "↦" | "=>"
        | "<=>" | "->" | "<-" | "<->" => BreakOpClass::Implication,

        // Equality & order relations
        "=" | "≠" | "≤" | "≥" | "<" | ">" | "≡" | "≈" | "∼" | "≃" | "≅" | "∝" | "≪" | "≫" | "≺"
        | "≻" | "≼" | "≽" | "∈" | "∉" | "∋" | "⊂" | "⊃" | "⊆" | "⊇" | "⊈" | "⊉" | "⊏" | "⊐"
        | "⊑" | "⊒" | "⊥" | "∥" | "∣" | "∤" | "⊨" | "⊢" | "⊣" | "≍" | "≐" | "≮" | "≯" | "≰"
        | "≱" | "≢" | "≉" | "<=" | ">=" | "!=" => BreakOpClass::Relation,

        // Additive & set-union binary operators
        "+" | "-" | "−" | "±" | "∓" | "⊕" | "⊖" | "∪" | "⊔" | "∨" | "∖" | "+-" | "-+" => {
            BreakOpClass::Additive
        }

        // Comma / semicolon separators
        "," | ";" => BreakOpClass::CommaPunct,

        // Multiplicative & set-intersection binary operators
        "·" | "×" | "÷" | "∗" | "*" | "⋆" | "∘" | "•" | "⊗" | "⊘" | "⊙" | "∩" | "⊓" | "∧" => {
            BreakOpClass::Multiplicative
        }

        _ => BreakOpClass::NonBreakable,
    }
}

fn is_open_delimiter(sym: &str) -> bool {
    matches!(
        sym.trim(),
        "(" | "[" | "{" | "⟨" | "⌊" | "⌈" | "lbrace" | "langle" | "lfloor" | "lceil"
    )
}

fn is_close_delimiter(sym: &str) -> bool {
    matches!(
        sym.trim(),
        ")" | "]" | "}" | "⟩" | "⌋" | "⌉" | "rbrace" | "rangle" | "rfloor" | "rceil"
    )
}

fn node_symbol_text(node: &EqNode) -> Option<&str> {
    match node {
        EqNode::Symbol(s) => Some(s.as_str()),
        EqNode::Rel { op, .. } => node_symbol_text(op),
        _ => None,
    }
}

fn flatten_ast_into_items(
    node: &EqNode,
    paren_depth: &mut u16,
    frac_depth: u16,
    radical_depth: u16,
    allow_break_inside_delimited: bool,
    config: &EqWrapConfig,
    out: &mut Vec<WrapItem>,
) {
    match node {
        EqNode::Row(children) => {
            for child in children {
                flatten_ast_into_items(
                    child,
                    paren_depth,
                    frac_depth,
                    radical_depth,
                    allow_break_inside_delimited,
                    config,
                    out,
                );
            }
        }
        EqNode::Delimited { left, right, body } if allow_break_inside_delimited => {
            if !left.is_empty() && left != "." {
                push_measured_item(
                    EqNode::Symbol(left.clone()),
                    BreakOpClass::NonBreakable,
                    *paren_depth,
                    frac_depth,
                    radical_depth,
                    false,
                    config,
                    out,
                );
            }
            *paren_depth = paren_depth.saturating_add(1);
            flatten_ast_into_items(
                body,
                paren_depth,
                frac_depth,
                radical_depth,
                allow_break_inside_delimited,
                config,
                out,
            );
            *paren_depth = paren_depth.saturating_sub(1);
            if !right.is_empty() && right != "." {
                push_measured_item(
                    EqNode::Symbol(right.clone()),
                    BreakOpClass::NonBreakable,
                    *paren_depth,
                    frac_depth,
                    radical_depth,
                    false,
                    config,
                    out,
                );
            }
        }
        EqNode::Symbol(sym) => {
            if is_close_delimiter(sym) {
                *paren_depth = paren_depth.saturating_sub(1);
            }
            let raw_class = classify_break_symbol(sym);
            let is_unary = matches!(sym.trim(), "+" | "-" | "−" | "±" | "∓")
                && is_previous_prefix_context(out);
            let op_class = if is_unary {
                BreakOpClass::NonBreakable
            } else {
                raw_class
            };
            push_measured_item(
                node.clone(),
                op_class,
                *paren_depth,
                frac_depth,
                radical_depth,
                is_unary,
                config,
                out,
            );
            if is_open_delimiter(sym) {
                *paren_depth = paren_depth.saturating_add(1);
            }
        }
        EqNode::Rel { op, .. } => {
            let class = node_symbol_text(op).map_or(BreakOpClass::Relation, classify_break_symbol);
            let effective = if class == BreakOpClass::NonBreakable {
                BreakOpClass::Relation
            } else {
                class
            };
            push_measured_item(
                node.clone(),
                effective,
                *paren_depth,
                frac_depth,
                radical_depth,
                false,
                config,
                out,
            );
        }
        EqNode::ExtArrow { .. } => {
            push_measured_item(
                node.clone(),
                BreakOpClass::Implication,
                *paren_depth,
                frac_depth,
                radical_depth,
                false,
                config,
                out,
            );
        }
        _ => {
            // Atomic sub-expressions (Frac, Sqrt, Root, SubSup, Matrix, Limits, Styled, etc.).
            push_measured_item(
                node.clone(),
                BreakOpClass::NonBreakable,
                *paren_depth,
                frac_depth,
                radical_depth,
                false,
                config,
                out,
            );
        }
    }
}

fn is_previous_prefix_context(items: &[WrapItem]) -> bool {
    let Some(prev) = items.last() else {
        return true;
    };
    if prev.op_class.is_breakable() {
        return true;
    }
    if let EqNode::Symbol(s) = &prev.node {
        return is_open_delimiter(s);
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn push_measured_item(
    node: EqNode,
    op_class: BreakOpClass,
    paren_depth: u16,
    frac_depth: u16,
    radical_depth: u16,
    is_unary_sign: bool,
    config: &EqWrapConfig,
    out: &mut Vec<WrapItem>,
) {
    let bx = layout_node_tex(
        &node,
        config.font_size_px,
        config.math_style,
        config.color.to_color_ref(),
        EqFontStyle::Default,
    );
    let extra_pad = match op_class {
        BreakOpClass::Implication | BreakOpClass::Relation => config.font_size_px * 0.24,
        BreakOpClass::Additive | BreakOpClass::Multiplicative => config.font_size_px * 0.16,
        BreakOpClass::CommaPunct => config.font_size_px * 0.10,
        BreakOpClass::NonBreakable => 0.0,
    };
    let width_px = bx.width + extra_pad;
    let ascent_px = bx.baseline.max(config.font_size_px * 0.65);
    let descent_px = (bx.height - bx.baseline).max(config.font_size_px * 0.20);
    out.push(WrapItem {
        node,
        op_class,
        paren_depth,
        frac_depth,
        radical_depth,
        width_px,
        ascent_px,
        descent_px,
        is_unary_sign,
        layout_box: bx,
    });
}

/// Score all breakable operator positions inside `node` without performing line wrapping.
pub fn score_equation_breakpoints(node: &EqNode, config: &EqWrapConfig) -> Vec<BreakCandidate> {
    let mut items = Vec::new();
    let mut paren_depth = 0u16;
    flatten_ast_into_items(
        node,
        &mut paren_depth,
        0,
        0,
        config.allow_break_inside_delimited,
        config,
        &mut items,
    );
    collect_break_candidates(&items, &config.penalties)
}

fn collect_break_candidates(
    items: &[WrapItem],
    penalties: &BreakPenaltyModel,
) -> Vec<BreakCandidate> {
    let mut candidates = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        // Never break at index 0 (nothing before) or final item (nothing after).
        if idx == 0 || idx + 1 >= items.len() {
            continue;
        }
        if !item.op_class.is_breakable() {
            continue;
        }
        let base_penalty = penalties.base_penalty(item.op_class);
        let total_penalty = penalties.structural_penalty(
            item.op_class,
            item.paren_depth,
            item.frac_depth,
            item.radical_depth,
        );
        let depth_penalty = total_penalty.saturating_sub(base_penalty);
        let symbol = node_symbol_text(&item.node).unwrap_or("op").to_string();
        candidates.push(BreakCandidate {
            item_index: idx,
            symbol,
            op_class: item.op_class,
            paren_depth: item.paren_depth,
            frac_depth: item.frac_depth,
            radical_depth: item.radical_depth,
            base_penalty,
            depth_penalty,
            total_penalty,
        });
    }
    candidates
}

// ---------------------------------------------------------------------------
// Optimal DP Narrow-Column Line Wrapper
// ---------------------------------------------------------------------------

/// Parse a Hancom Equation Script string and wrap it cleanly for `config.max_width_px`.
pub fn wrap_equation_script(script: &str, config: &EqWrapConfig) -> WrappedEquationResult {
    let ast = parse_equation(script);
    wrap_equation_ast(&ast, config)
}

/// Wrap an [`EqNode`] AST cleanly into multiple lines respecting `config.max_width_px`,
/// TeX / MathML 3 operator break penalties, nesting depth penalties, operator duplication,
/// and continuation alignment.
pub fn wrap_equation_ast(node: &EqNode, config: &EqWrapConfig) -> WrappedEquationResult {
    let mut items = Vec::new();
    let mut paren_depth = 0u16;
    flatten_ast_into_items(
        node,
        &mut paren_depth,
        0,
        0,
        config.allow_break_inside_delimited,
        config,
        &mut items,
    );

    let all_candidates = collect_break_candidates(&items, &config.penalties);

    if items.is_empty() {
        let em = config.font_size_px;
        return WrappedEquationResult {
            lines: vec![WrappedEquationLine {
                line_index: 0,
                nodes: Vec::new(),
                indent_x_px: 0.0,
                content_width_px: 0.0,
                ascent_px: em * 0.88,
                descent_px: em * 0.28,
                height_px: em * 1.16,
                baseline_y_px: em * 0.88,
                leading_op: None,
                trailing_op: None,
                has_duplicated_leading_op: false,
                commands: Vec::new(),
            }],
            chosen_breaks: Vec::new(),
            all_candidates,
            total_width_px: 1.0,
            total_height_px: em * 1.16,
            aligned_relation_x_px: None,
            overflowed: false,
        };
    }

    let total_unbroken_w: f64 = items.iter().map(|it| it.width_px).sum();

    // Fast path: fits cleanly on a single line!
    if total_unbroken_w <= config.max_width_px || all_candidates.is_empty() {
        let rel_x = find_first_top_level_relation_x(&items).map(|(x, _)| x);
        let line = build_single_wrapped_line(0, &items, None, None, false, 0.0, 0.0, config);
        let total_w = line.content_width_px.max(1.0);
        let total_h = line.height_px.max(1.0);
        let overflowed = total_unbroken_w > config.max_width_px;
        return WrappedEquationResult {
            lines: vec![line],
            chosen_breaks: Vec::new(),
            all_candidates,
            total_width_px: total_w,
            total_height_px: total_h,
            aligned_relation_x_px: rel_x,
            overflowed,
        };
    }

    // Estimate continuation indent so the DP solver accounts for narrower continuation lines.
    let first_rel_info = find_first_top_level_relation_x(&items);
    let est_cont_indent = estimate_continuation_indent(first_rel_info, config);

    // Prefix sums of widths for O(1) span measurement.
    let mut prefix_w = Vec::with_capacity(items.len() + 1);
    prefix_w.push(0.0);
    for it in &items {
        prefix_w.push(prefix_w.last().copied().unwrap_or(0.0) + it.width_px);
    }

    // Build DP node list: node 0 = start of stream, nodes 1..=m = candidate break positions,
    // node m+1 = end of stream.
    let m = all_candidates.len();
    let end_node = m + 1;
    let mut dp_cost = vec![f64::INFINITY; end_node + 1];
    let mut dp_prev = vec![0usize; end_node + 1];
    dp_cost[0] = 0.0;

    for j in 1..=end_node {
        for i in 0..j {
            if !dp_cost[i].is_finite() {
                continue;
            }
            let line_w = segment_width(
                i,
                j,
                &all_candidates,
                &items,
                &prefix_w,
                config.operator_style,
            );
            let is_first_line = i == 0;
            let is_last_line = j == end_node;
            let avail_w = if is_first_line {
                config.max_width_px
            } else {
                (config.max_width_px - est_cont_indent).max(config.font_size_px * 3.0)
            };

            let mut seg_cost = 0.0;
            if line_w > avail_w {
                let over = line_w - avail_w;
                seg_cost += over * config.penalties.overflow_per_px_penalty;
            } else {
                let fill = (line_w / avail_w).clamp(0.0, 1.0);
                // Last line is naturally allowed to be shorter without harsh raggedness penalty.
                let ragged_factor = if is_last_line { 0.25 } else { 1.0 };
                let slack = 1.0 - fill;
                seg_cost += slack * slack * config.penalties.ragged_weight * ragged_factor;
                if !is_last_line && fill < 0.25 {
                    seg_cost += f64::from(config.penalties.short_line_penalty);
                }
            }

            // Add structural break penalty for ending this line at candidate `j - 1`.
            if !is_last_line {
                let cand = &all_candidates[j - 1];
                seg_cost += f64::from(cand.total_penalty);
            }

            // Small fixed cost per line break to prevent unnecessary extra breaks when lines fit.
            if !is_first_line {
                seg_cost += 60.0;
            }

            let total = dp_cost[i] + seg_cost;
            if total < dp_cost[j] {
                dp_cost[j] = total;
                dp_prev[j] = i;
            }
        }
    }

    // Backtrack chosen candidate indices.
    let mut chosen_cand_indices: Vec<usize> = Vec::new();
    let mut cur = end_node;
    while cur > 0 {
        let prev = dp_prev[cur];
        if prev > 0 {
            chosen_cand_indices.push(prev - 1);
        }
        cur = prev;
    }
    chosen_cand_indices.reverse();

    // Materialize wrapped lines and chosen breakpoints.
    let mut chosen_breaks = Vec::with_capacity(chosen_cand_indices.len());
    for &c_idx in &chosen_cand_indices {
        let cand = &all_candidates[c_idx];
        let (keep_prev, emit_next) = config.operator_style.placement_for(cand.op_class);
        chosen_breaks.push(ChosenBreakpoint {
            item_index: cand.item_index,
            symbol: cand.symbol.clone(),
            op_class: cand.op_class,
            paren_depth: cand.paren_depth,
            total_penalty: cand.total_penalty,
            duplicated: keep_prev && emit_next,
        });
    }

    // Build slice ranges for each line `(leading_dup_item, slice_range, trailing_op_label)`.
    let mut raw_lines: Vec<(Option<WrapItem>, usize, usize, bool)> =
        Vec::with_capacity(chosen_cand_indices.len() + 1);
    let mut start_idx = 0usize;
    let mut next_leading_dup: Option<WrapItem> = None;
    let mut next_is_dup = false;

    for &c_idx in &chosen_cand_indices {
        let cand = &all_candidates[c_idx];
        let op_idx = cand.item_index;
        let (keep_prev, emit_next) = config.operator_style.placement_for(cand.op_class);

        let line_end = if keep_prev { op_idx + 1 } else { op_idx };
        raw_lines.push((next_leading_dup.take(), start_idx, line_end, next_is_dup));

        if keep_prev && emit_next {
            // Operator stays on previous line AND is duplicated on next line!
            next_leading_dup = Some(items[op_idx].clone());
            next_is_dup = true;
            start_idx = op_idx + 1;
        } else if emit_next {
            // Operator moves to start of next line (no duplication).
            next_leading_dup = None;
            next_is_dup = false;
            start_idx = op_idx;
        } else {
            // Operator stayed on previous line only.
            next_leading_dup = None;
            next_is_dup = false;
            start_idx = op_idx + 1;
        }
    }
    raw_lines.push((next_leading_dup.take(), start_idx, items.len(), next_is_dup));

    // Determine exact relation x-position on line 0 for `AlignToFirstRelation`.
    let line0_items = collect_line_items(&raw_lines[0], &items);
    let line0_rel_info = find_first_top_level_relation_x(&line0_items);
    let aligned_relation_x_px = line0_rel_info.map(|(x, _)| x);

    // Lay out every line with vertical stacking and exact alignment indents.
    let num_lines = raw_lines.len();
    let mut built_lines = Vec::with_capacity(num_lines);
    let mut y_cursor = 0.0;
    let mut max_right = 0.0f64;
    let mut overflowed = false;

    for (line_idx, spec) in raw_lines.iter().enumerate() {
        let line_items = collect_line_items(spec, &items);
        let leading_op = line_items
            .first()
            .filter(|it| it.op_class.is_breakable())
            .and_then(|it| node_symbol_text(&it.node))
            .map(str::to_string);
        let trailing_op = line_items
            .last()
            .filter(|it| it.op_class.is_breakable())
            .and_then(|it| node_symbol_text(&it.node))
            .map(str::to_string);
        let line_content_w: f64 = line_items.iter().map(|it| it.width_px).sum();

        let indent_x = compute_line_indent(
            line_idx,
            num_lines,
            line_content_w,
            line_items.first().map(|it| it.op_class),
            line0_rel_info,
            config,
        );

        let line = build_single_wrapped_line(
            line_idx,
            &line_items,
            leading_op,
            trailing_op,
            spec.3,
            indent_x,
            y_cursor,
            config,
        );

        let right_edge = line.indent_x_px + line.content_width_px;
        if right_edge > config.max_width_px + 0.5 {
            overflowed = true;
        }
        max_right = max_right.max(right_edge);
        y_cursor += line.height_px;
        if line_idx + 1 < num_lines {
            y_cursor += config.line_gap_px;
        }
        built_lines.push(line);
    }

    WrappedEquationResult {
        lines: built_lines,
        chosen_breaks,
        all_candidates,
        total_width_px: max_right.max(1.0),
        total_height_px: y_cursor.max(1.0),
        aligned_relation_x_px,
        overflowed,
    }
}

fn segment_width(
    start_dp_node: usize,
    end_dp_node: usize,
    candidates: &[BreakCandidate],
    items: &[WrapItem],
    prefix_w: &[f64],
    op_style: OperatorBreakStyle,
) -> f64 {
    let mut extra_w = 0.0;
    let start_item = if start_dp_node == 0 {
        0
    } else {
        let prev_cand = &candidates[start_dp_node - 1];
        let (keep_prev, emit_next) = op_style.placement_for(prev_cand.op_class);
        if keep_prev && emit_next {
            extra_w += items[prev_cand.item_index].width_px;
            prev_cand.item_index + 1
        } else if emit_next {
            prev_cand.item_index
        } else {
            prev_cand.item_index + 1
        }
    };

    let end_item = if end_dp_node > candidates.len() {
        items.len()
    } else {
        let end_cand = &candidates[end_dp_node - 1];
        let (keep_prev, _) = op_style.placement_for(end_cand.op_class);
        if keep_prev {
            end_cand.item_index + 1
        } else {
            end_cand.item_index
        }
    };

    if end_item <= start_item {
        return extra_w;
    }
    extra_w + (prefix_w[end_item] - prefix_w[start_item])
}

fn find_first_top_level_relation_x(items: &[WrapItem]) -> Option<(f64, f64)> {
    let mut x = 0.0;
    for it in items {
        if it.paren_depth == 0 && it.op_class.is_relation_tier() {
            return Some((x, it.width_px));
        }
        x += it.width_px;
    }
    None
}

fn estimate_continuation_indent(first_rel: Option<(f64, f64)>, config: &EqWrapConfig) -> f64 {
    let max_indent = (config.max_width_px * 0.45).max(0.0);
    match config.alignment {
        WrapAlignmentMode::AlignToFirstRelation {
            align_rhs_past_op,
            fallback_indent_em,
        } => {
            if let Some((rel_x, rel_w)) = first_rel {
                let raw = if align_rhs_past_op {
                    rel_x + rel_w
                } else {
                    rel_x
                };
                raw.clamp(0.0, max_indent)
            } else {
                (fallback_indent_em.max(0.0) * config.font_size_px).min(max_indent)
            }
        }
        WrapAlignmentMode::HangingIndent { indent_em } => {
            (indent_em.max(0.0) * config.font_size_px).min(max_indent)
        }
        WrapAlignmentMode::LeftAlign | WrapAlignmentMode::Multline => 0.0,
    }
}

fn compute_line_indent(
    line_idx: usize,
    total_lines: usize,
    line_content_w: f64,
    first_item_class: Option<BreakOpClass>,
    line0_rel: Option<(f64, f64)>,
    config: &EqWrapConfig,
) -> f64 {
    if line_idx == 0 {
        return 0.0;
    }
    let max_indent = (config.max_width_px - line_content_w).max(0.0);
    match config.alignment {
        WrapAlignmentMode::AlignToFirstRelation {
            align_rhs_past_op,
            fallback_indent_em,
        } => {
            if let Some((rel_x, rel_w)) = line0_rel {
                let target = if align_rhs_past_op
                    && !first_item_class.is_some_and(BreakOpClass::is_relation_tier)
                {
                    rel_x + rel_w
                } else {
                    rel_x
                };
                target.clamp(0.0, max_indent)
            } else {
                (fallback_indent_em.max(0.0) * config.font_size_px).clamp(0.0, max_indent)
            }
        }
        WrapAlignmentMode::HangingIndent { indent_em } => {
            (indent_em.max(0.0) * config.font_size_px).clamp(0.0, max_indent)
        }
        WrapAlignmentMode::LeftAlign => 0.0,
        WrapAlignmentMode::Multline => {
            if line_idx + 1 == total_lines {
                // Final line right-aligned within column width
                (config.max_width_px - line_content_w).max(0.0)
            } else {
                // Intermediate lines horizontally centered
                ((config.max_width_px - line_content_w) * 0.5).max(0.0)
            }
        }
    }
}

fn collect_line_items(
    spec: &(Option<WrapItem>, usize, usize, bool),
    all_items: &[WrapItem],
) -> Vec<WrapItem> {
    let (dup, start, end, _) = spec;
    let mut out = Vec::with_capacity(usize::from(dup.is_some()) + end.saturating_sub(*start));
    if let Some(d) = dup {
        out.push(d.clone());
    }
    if *start < *end && *end <= all_items.len() {
        out.extend_from_slice(&all_items[*start..*end]);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_single_wrapped_line(
    line_index: usize,
    line_items: &[WrapItem],
    leading_op: Option<String>,
    trailing_op: Option<String>,
    has_duplicated_leading_op: bool,
    indent_x_px: f64,
    line_top_y_px: f64,
    config: &EqWrapConfig,
) -> WrappedEquationLine {
    let mut max_ascent = config.font_size_px * 0.85;
    let mut max_descent = config.font_size_px * 0.25;
    for it in line_items {
        max_ascent = max_ascent.max(it.ascent_px);
        max_descent = max_descent.max(it.descent_px);
    }

    let mut x_cursor = 0.0;
    let mut v1_ops = Vec::new();
    let mut nodes = Vec::with_capacity(line_items.len());
    for it in line_items {
        let extra = (it.width_px - it.layout_box.width).max(0.0);
        let left_pad = extra * 0.5;
        let item_dy = max_ascent - it.layout_box.baseline;
        offset_ops(
            &mut v1_ops,
            &it.layout_box.ops,
            x_cursor + left_pad,
            item_dy,
        );
        x_cursor += it.width_px;
        nodes.push(it.node.clone());
    }

    let commands = paint_ops_to_commands(&v1_ops);
    let height_px = max_ascent + max_descent;
    WrappedEquationLine {
        line_index,
        nodes,
        indent_x_px,
        content_width_px: x_cursor,
        ascent_px: max_ascent,
        descent_px: max_descent,
        height_px,
        baseline_y_px: line_top_y_px + max_ascent,
        leading_op,
        trailing_op,
        has_duplicated_leading_op,
        commands,
    }
}
