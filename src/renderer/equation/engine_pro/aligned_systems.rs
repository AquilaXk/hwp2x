//! Multi-row aligned equation system layout engine (`align`, `align*`, `alignat`, `flalign`,
//! `gather`, `cases`, `rcases`, `dcases`, `split`, `eqnarray`, and Hancom `eqalign`/`pile`/
//! `lpile`/`rpile`).
//!
//! Solves alternating `R-L` multi-column alignment widths, column-gap balancing, per-row
//! baseline alignment, left/right optical curly braces for piecewise `cases`, full-width
//! `\intertext` rows, and automatic `(1.1)` / `(1.2a)` per-row equation numbers with
//! overflow collision drop-down.
//!
//! Pure Rust (Edition 2024), zero `unsafe`, zero `std::time` (100% `wasm32`-safe).

use crate::paint::{GroupMetadata, LayerNode, PaintCommand, SemanticRole};
use crate::renderer::equation::bridge::latex_to_ast;
use crate::renderer::equation::engine_pro::{
    MathStyleContext, draw_text_cmd, emit_delimiter_cmds, emit_layout_box_cmds, layout_expr_box,
    make_rect, measure_plain_text_px, sanitize_dim,
};
use crate::renderer::equation::visual_pro::{
    DelimiterKind, EqNumberSide, MathStyle, assemble_vertical_delimiter,
};
use crate::renderer::equation::{EqLayoutBox, EqNode, MatrixColAlign, parse_equation};
use crate::units::RectPx;

/// Supported multi-row aligned equation environment kinds (AMS-LaTeX + Hancom EqEdit v6.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlignedEnvKind {
    /// AMS `\begin{align}`: alternating `R-L` pairs with per-row equation numbers.
    Align,
    /// AMS `\begin{align*}`: alternating `R-L` pairs, unnumbered.
    AlignStar,
    /// AMS `\begin{alignat}{n}`: alternating `R-L` pairs with zero automatic inter-pair gap.
    AlignAt { pairs: usize },
    /// AMS `\begin{flalign}`: flush-left / flush-right stretched inter-pair gaps.
    FlAlign,
    /// AMS `\begin{gather}`: centered rows with per-row equation numbers.
    Gather,
    /// AMS `\begin{gather*}`: centered rows, unnumbered.
    GatherStar,
    /// Piecewise `\begin{cases}`: extensible left `{`, `L-L` columns in text style.
    Cases,
    /// Right-braced `\begin{rcases}`: extensible right `}`, `L-L` columns in text style.
    RCases,
    /// Display-style piecewise `\begin{dcases}`: extensible left `{`, `L-L` columns in display style.
    DCases,
    /// Nested `\begin{split}`: single `R-L` pair sharing one vertically centered equation number.
    Split,
    /// Classic LaTeX `\begin{eqnarray}`: 3-column `R-C-L` layout with per-row numbers.
    EqnArray,
    /// Classic LaTeX `\begin{eqnarray*}`: 3-column `R-C-L` layout, unnumbered.
    EqnArrayStar,
    /// Hancom `eqalign { ... }`: alternating `R-L` pairs, unnumbered by default.
    HancomEqAlign,
    /// Hancom `pile { ... }`: centered vertical stack.
    HancomPile,
    /// Hancom `lpile { ... }`: left-aligned vertical stack.
    HancomLPile,
    /// Hancom `rpile { ... }`: right-aligned vertical stack.
    HancomRPile,
}

impl AlignedEnvKind {
    /// Returns `true` if rows receive automatic equation numbers unless suppressed with `EqTagSpec::None`.
    pub const fn is_numbered(self) -> bool {
        matches!(
            self,
            Self::Align | Self::AlignAt { .. } | Self::FlAlign | Self::Gather | Self::EqnArray
        )
    }

    /// Returns `true` if the environment encloses rows with an extensible left curly brace `{`.
    pub const fn has_left_brace(self) -> bool {
        matches!(self, Self::Cases | Self::DCases)
    }

    /// Returns `true` if the environment encloses rows with an extensible right curly brace `}`.
    pub const fn has_right_brace(self) -> bool {
        matches!(self, Self::RCases)
    }

    /// Returns `true` if cells default to TeX `Display` style (`false` uses `Text` style, e.g. `cases`).
    pub const fn uses_display_style(self) -> bool {
        !matches!(self, Self::Cases | Self::RCases)
    }

    /// Resolve the canonical horizontal alignment for 0-based column `col_idx`.
    pub const fn column_alignment(self, col_idx: usize) -> MatrixColAlign {
        match self {
            Self::Align
            | Self::AlignStar
            | Self::AlignAt { .. }
            | Self::FlAlign
            | Self::Split
            | Self::HancomEqAlign => {
                if col_idx.is_multiple_of(2) {
                    MatrixColAlign::Right
                } else {
                    MatrixColAlign::Left
                }
            }
            Self::EqnArray | Self::EqnArrayStar => match col_idx % 3 {
                0 => MatrixColAlign::Right,
                1 => MatrixColAlign::Center,
                _ => MatrixColAlign::Left,
            },
            Self::Cases | Self::RCases | Self::DCases | Self::HancomLPile => MatrixColAlign::Left,
            Self::Gather | Self::GatherStar | Self::HancomPile => MatrixColAlign::Center,
            Self::HancomRPile => MatrixColAlign::Right,
        }
    }

    /// Returns `true` when columns are grouped into alternating `R-L` alignment pairs.
    pub const fn uses_rl_pairs(self) -> bool {
        matches!(
            self,
            Self::Align
                | Self::AlignStar
                | Self::AlignAt { .. }
                | Self::FlAlign
                | Self::Split
                | Self::HancomEqAlign
        )
    }
}

/// Per-row equation numbering / tag directive.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum EqTagSpec {
    /// Follow the environment default (increment counter if numbered, omit if starred).
    #[default]
    Auto,
    /// Explicitly suppress numbering for this row (`\nonumber` / `\notag`).
    None,
    /// Use an explicit formatted tag string (e.g. `"(1.1)"`, `"(1.2a)"`, `"(*)"`).
    Explicit(String),
    /// Sub-equation tag with explicit base and 0-based letter index (`0 => a`, `1 => b`, ...).
    SubEquation { base: String, sub_index: usize },
}

/// One cell inside an aligned equation row.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedCell {
    pub node: EqNode,
    /// Optional per-cell horizontal alignment override.
    pub align_override: Option<MatrixColAlign>,
    /// When `true`, reserves width/height without emitting visible paint ops.
    pub is_phantom: bool,
}

impl AlignedCell {
    /// Construct a cell from a pre-parsed [`EqNode`].
    pub fn from_node(node: EqNode) -> Self {
        Self {
            node,
            align_override: None,
            is_phantom: false,
        }
    }

    /// Parse a Hancom Equation Script cell string into an [`AlignedCell`].
    pub fn from_script(script: &str) -> Self {
        let trimmed = script.trim();
        let node = if trimmed.is_empty() {
            EqNode::Row(Vec::new())
        } else if trimmed.contains('\\') {
            latex_to_ast(trimmed)
        } else {
            parse_equation(trimmed)
        };
        Self::from_node(node)
    }

    /// Parse a LaTeX math snippet cell into an [`AlignedCell`].
    pub fn from_latex(latex: &str) -> Self {
        let trimmed = latex.trim();
        let node = if trimmed.is_empty() {
            EqNode::Row(Vec::new())
        } else {
            latex_to_ast(trimmed)
        };
        Self::from_node(node)
    }

    /// Empty zero-width placeholder cell.
    pub fn empty() -> Self {
        Self::from_node(EqNode::Row(Vec::new()))
    }

    /// Override this cell's horizontal alignment within its solved column.
    pub fn with_align(mut self, align: MatrixColAlign) -> Self {
        self.align_override = Some(align);
        self
    }

    /// Mark this cell as a phantom (reserves geometry, emits no glyphs).
    pub fn phantom(mut self) -> Self {
        self.is_phantom = true;
        self
    }
}

/// One row of an aligned equation system (either math cells or full-width `\intertext` prose).
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedRow {
    pub cells: Vec<AlignedCell>,
    pub tag: EqTagSpec,
    /// Additional vertical spacing after this row in CSS pixels (e.g. `\\[6pt]`).
    pub extra_below_px: f64,
    /// Optional full-width prose string (`\intertext{...}`). When `Some`, math cells are ignored.
    pub intertext: Option<String>,
}

impl AlignedRow {
    /// Construct a math row from pre-built cells with automatic numbering.
    pub fn new(cells: Vec<AlignedCell>) -> Self {
        Self {
            cells,
            tag: EqTagSpec::Auto,
            extra_below_px: 0.0,
            intertext: None,
        }
    }

    /// Construct a math row from script/LaTeX cell strings.
    pub fn from_scripts(cells: &[&str]) -> Self {
        Self::new(cells.iter().map(|s| AlignedCell::from_script(s)).collect())
    }

    /// Construct a full-width `\intertext` prose row.
    pub fn intertext(text: impl Into<String>) -> Self {
        Self {
            cells: Vec::new(),
            tag: EqTagSpec::None,
            extra_below_px: 0.0,
            intertext: Some(text.into()),
        }
    }

    /// Set the equation tag specification for this row.
    pub fn with_tag(mut self, tag: EqTagSpec) -> Self {
        self.tag = tag;
        self
    }

    /// Suppress numbering on this row (`\nonumber`).
    pub fn nonumber(mut self) -> Self {
        self.tag = EqTagSpec::None;
        self
    }

    /// Add extra vertical spacing after this row in CSS pixels.
    pub fn with_extra_below(mut self, extra_px: f64) -> Self {
        self.extra_below_px = sanitize_dim(extra_px);
        self
    }
}

/// Numbering scheme for automatic per-row equation tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlignedTagNumbering {
    /// Sequential integers: `(1)`, `(2)`, `(3)`, ...
    Simple { start: u32 },
    /// Section-prefixed: `(1.1)`, `(1.2)`, ...
    Sectioned { section: u32, start: u32 },
    /// Sub-equation lettering: `(1.2a)`, `(1.2b)`, ... or `(2a)`, `(2b)` when `section` is `None`.
    SubEquations {
        section: Option<u32>,
        equation: u32,
        /// 0-based starting letter (`0 => 'a'`).
        start_letter: u8,
    },
}

impl Default for AlignedTagNumbering {
    fn default() -> Self {
        Self::Simple { start: 1 }
    }
}

impl AlignedTagNumbering {
    /// Format the `offset`-th automatic numbered row (`offset = 0, 1, 2, ...`).
    pub fn format_at(&self, offset: usize) -> String {
        let off_u32 = u32::try_from(offset).unwrap_or(u32::MAX / 2);
        match *self {
            Self::Simple { start } => format!("({})", start.saturating_add(off_u32)),
            Self::Sectioned { section, start } => {
                format!("({}.{})", section, start.saturating_add(off_u32))
            }
            Self::SubEquations {
                section,
                equation,
                start_letter,
            } => {
                let letters = format_subequation_letter(usize::from(start_letter) + offset);
                match section {
                    Some(sec) => format!("({sec}.{equation}{letters})"),
                    None => format!("({equation}{letters})"),
                }
            }
        }
    }
}

/// Convert a 0-based sub-equation index to lowercase alphabetic label (`0 => "a"`, `25 => "z"`, `26 => "aa"`).
pub fn format_subequation_letter(mut index: usize) -> String {
    let mut chars = Vec::new();
    loop {
        let rem = (index % 26) as u8;
        chars.push((b'a' + rem) as char);
        if index < 26 {
            break;
        }
        index = index / 26 - 1;
    }
    chars.reverse();
    chars.into_iter().collect()
}

/// Complete specification for a multi-row aligned equation system.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignedSystemSpec {
    pub env: AlignedEnvKind,
    pub rows: Vec<AlignedRow>,
    pub numbering: AlignedTagNumbering,
    pub tag_side: EqNumberSide,
    /// Optional target display width in pixels for centering / `flalign` stretching / tag placement.
    pub display_width_px: Option<f64>,
    /// Gap between the `R` and `L` columns inside a single alignment pair (`0.0` for standard `align`).
    pub intra_pair_gap_px: f64,
    /// Horizontal gap between consecutive alignment pairs (e.g. `x = 1 && y = 2`).
    pub col_pair_gap_px: f64,
    /// Minimum vertical gap between adjacent rows in pixels.
    pub row_gap_px: f64,
    /// Minimum clearance between equation body and equation tag before overflow drop-down.
    pub min_tag_gap_px: f64,
    /// Horizontal gap between a `cases`/`rcases` curly brace and the cell block.
    pub brace_gap_px: f64,
}

impl AlignedSystemSpec {
    /// Construct a default specification for `env` and `rows`.
    pub fn new(env: AlignedEnvKind, rows: Vec<AlignedRow>) -> Self {
        let (intra, pair_gap, row_gap) = match env {
            AlignedEnvKind::Cases | AlignedEnvKind::RCases | AlignedEnvKind::DCases => {
                (14.0, 14.0, 5.0)
            }
            AlignedEnvKind::EqnArray | AlignedEnvKind::EqnArrayStar => (5.0, 5.0, 6.0),
            AlignedEnvKind::AlignAt { .. } => (0.0, 0.0, 6.0),
            _ => (0.0, 24.0, 6.0),
        };
        Self {
            env,
            rows,
            numbering: AlignedTagNumbering::default(),
            tag_side: EqNumberSide::Right,
            display_width_px: None,
            intra_pair_gap_px: intra,
            col_pair_gap_px: pair_gap,
            row_gap_px: row_gap,
            min_tag_gap_px: 14.0,
            brace_gap_px: 5.0,
        }
    }

    pub fn with_numbering(mut self, numbering: AlignedTagNumbering) -> Self {
        self.numbering = numbering;
        self
    }

    pub fn with_tag_side(mut self, side: EqNumberSide) -> Self {
        self.tag_side = side;
        self
    }

    pub fn with_display_width(mut self, width_px: f64) -> Self {
        self.display_width_px = Some(sanitize_dim(width_px).max(40.0));
        self
    }

    pub fn with_col_pair_gap(mut self, gap_px: f64) -> Self {
        self.col_pair_gap_px = sanitize_dim(gap_px);
        self
    }

    pub fn with_intra_pair_gap(mut self, gap_px: f64) -> Self {
        self.intra_pair_gap_px = sanitize_dim(gap_px);
        self
    }

    pub fn with_row_gap(mut self, gap_px: f64) -> Self {
        self.row_gap_px = sanitize_dim(gap_px);
        self
    }
}

/// Solved horizontal span and alignment of one column in an aligned equation system.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SolvedAlignedColumn {
    pub col_index: usize,
    pub align: MatrixColAlign,
    pub max_width_px: f64,
    pub x_start_px: f64,
    pub x_end_px: f64,
}

/// Solved vertical geometry, cell bounds, and tag placement of one row.
#[derive(Debug, Clone, PartialEq)]
pub struct SolvedAlignedRow {
    pub row_index: usize,
    pub y_top_px: f64,
    pub baseline_y_px: f64,
    pub ascent_px: f64,
    pub descent_px: f64,
    pub height_px: f64,
    pub cell_rects: Vec<RectPx>,
    pub resolved_tag: Option<String>,
    pub tag_rect: Option<RectPx>,
    pub tag_overflowed: bool,
    pub is_intertext: bool,
}

/// Complete solved geometry and Paint IR v2 output of a multi-row aligned equation system.
#[derive(Debug, Clone)]
pub struct AlignedSystemLayout {
    pub env: AlignedEnvKind,
    pub columns: Vec<SolvedAlignedColumn>,
    pub rows: Vec<SolvedAlignedRow>,
    pub brace_rect: Option<RectPx>,
    pub brace_height_px: f64,
    pub total_width_px: f64,
    pub total_height_px: f64,
    pub math_axis_y_px: f64,
    pub layer_node: LayerNode,
    pub commands: Vec<PaintCommand>,
}

/// Internal measured row before final horizontal/vertical placement.
struct MeasuredRow {
    row_index: usize,
    cells: Vec<(EqLayoutBox, Option<MatrixColAlign>, bool)>,
    ascent_px: f64,
    descent_px: f64,
    extra_below_px: f64,
    resolved_tag: Option<String>,
    tag_width_px: f64,
    intertext: Option<String>,
    intertext_width_px: f64,
}

/// Solve column widths, balanced column gaps, per-row baselines, optical braces, and equation tags
/// for any multi-row aligned system, returning full geometry and Paint IR v2 commands.
pub fn solve_aligned_system(
    spec: &AlignedSystemSpec,
    ctx: &MathStyleContext,
) -> AlignedSystemLayout {
    let cell_ctx = if spec.env.uses_display_style() {
        ctx.with_style(MathStyle::Display)
    } else {
        ctx.with_style(MathStyle::Text)
    };
    let em = cell_ctx.effective_font_size_px();
    let default_ascent = em * 0.88;
    let default_descent = em * 0.28;
    let tag_font_size = ctx.base_font_size_px.max(6.0);

    // Pass 1: Measure every cell in every row, resolve tags, and find max column count/widths.
    let mut num_cols = 0usize;
    let mut auto_tag_counter = 0usize;
    let mut measured_rows: Vec<MeasuredRow> = Vec::with_capacity(spec.rows.len());

    for (row_index, row) in spec.rows.iter().enumerate() {
        if let Some(prose) = &row.intertext {
            let text_w = measure_plain_text_px(prose, tag_font_size);
            measured_rows.push(MeasuredRow {
                row_index,
                cells: Vec::new(),
                ascent_px: tag_font_size * 0.90,
                descent_px: tag_font_size * 0.30,
                extra_below_px: sanitize_dim(row.extra_below_px),
                resolved_tag: None,
                tag_width_px: 0.0,
                intertext: Some(prose.clone()),
                intertext_width_px: text_w,
            });
            continue;
        }

        num_cols = num_cols.max(row.cells.len());
        let mut cells = Vec::with_capacity(row.cells.len());
        let mut max_asc = default_ascent;
        let mut max_desc = default_descent;

        for cell in &row.cells {
            let bx = layout_expr_box(&cell.node, &cell_ctx);
            let asc = bx.baseline.max(0.0);
            let desc = (bx.height - bx.baseline).max(0.0);
            max_asc = max_asc.max(asc);
            max_desc = max_desc.max(desc);
            cells.push((bx, cell.align_override, cell.is_phantom));
        }

        let resolved_tag = resolve_row_tag(spec, &row.tag, &mut auto_tag_counter);
        let tag_width_px = resolved_tag
            .as_deref()
            .map_or(0.0, |t| measure_plain_text_px(t, tag_font_size));

        measured_rows.push(MeasuredRow {
            row_index,
            cells,
            ascent_px: max_asc,
            descent_px: max_desc,
            extra_below_px: sanitize_dim(row.extra_below_px),
            resolved_tag,
            tag_width_px,
            intertext: None,
            intertext_width_px: 0.0,
        });
    }

    if let AlignedEnvKind::AlignAt { pairs } = spec.env {
        num_cols = num_cols.max(pairs.saturating_mul(2));
    }

    // Pass 2: Compute maximum width per column across all non-intertext rows.
    let mut col_widths = vec![0.0_f64; num_cols];
    for mr in &measured_rows {
        if mr.intertext.is_some() {
            continue;
        }
        for (c_idx, (bx, _, _)) in mr.cells.iter().enumerate() {
            if c_idx < col_widths.len() {
                col_widths[c_idx] = col_widths[c_idx].max(sanitize_dim(bx.width));
            }
        }
    }

    // Determine inter-column gaps according to environment rules.
    let mut col_gaps = Vec::with_capacity(num_cols.saturating_sub(1));
    let mut pair_gap_indices = Vec::new();
    for c_idx in 0..num_cols.saturating_sub(1) {
        let is_pair_boundary = if spec.env.uses_rl_pairs() {
            // Pair boundaries occur after odd columns: (0,1) | (2,3) | (4,5)
            c_idx % 2 == 1
        } else if matches!(
            spec.env,
            AlignedEnvKind::EqnArray | AlignedEnvKind::EqnArrayStar
        ) {
            c_idx % 3 == 2
        } else {
            false
        };
        let gap = if is_pair_boundary {
            pair_gap_indices.push(c_idx);
            sanitize_dim(spec.col_pair_gap_px)
        } else {
            sanitize_dim(spec.intra_pair_gap_px)
        };
        col_gaps.push(gap);
    }

    let natural_cols_width: f64 = col_widths.iter().sum::<f64>() + col_gaps.iter().sum::<f64>();
    let max_tag_width: f64 = measured_rows
        .iter()
        .map(|r| r.tag_width_px)
        .fold(0.0_f64, f64::max);
    let max_intertext_width: f64 = measured_rows
        .iter()
        .map(|r| r.intertext_width_px)
        .fold(0.0_f64, f64::max);

    // Pre-estimate vertical span for cases/rcases optical curly brace sizing.
    let row_gap = sanitize_dim(spec.row_gap_px);
    let mut math_span_height = 0.0_f64;
    let mut math_row_count = 0usize;
    for mr in &measured_rows {
        if mr.intertext.is_none() {
            if math_row_count > 0 {
                math_span_height += row_gap;
            }
            math_span_height += mr.ascent_px + mr.descent_px + mr.extra_below_px;
            math_row_count += 1;
        }
    }
    let brace_overhang = (em * 0.18).clamp(2.0, 5.0);
    let brace_target_h = if spec.env.has_left_brace() || spec.env.has_right_brace() {
        (math_span_height + 2.0 * brace_overhang).max(em * 1.4)
    } else {
        0.0
    };

    // Measure optical brace width using delimiters_pro so horizontal layout is exact.
    let left_brace_sample = if spec.env.has_left_brace() {
        Some(assemble_vertical_delimiter(
            DelimiterKind::LBrace,
            0.0,
            0.0,
            brace_target_h,
            ctx.foreground_ref(),
        ))
    } else {
        None
    };
    let right_brace_sample = if spec.env.has_right_brace() {
        Some(assemble_vertical_delimiter(
            DelimiterKind::RBrace,
            0.0,
            0.0,
            brace_target_h,
            ctx.foreground_ref(),
        ))
    } else {
        None
    };

    let brace_gap = sanitize_dim(spec.brace_gap_px);
    let left_brace_reserve = left_brace_sample
        .as_ref()
        .map_or(0.0, |b| b.width_px + brace_gap);
    let right_brace_reserve = right_brace_sample
        .as_ref()
        .map_or(0.0, |b| b.width_px + brace_gap);

    let natural_math_block_width = left_brace_reserve + natural_cols_width + right_brace_reserve;
    let tag_reserve = if max_tag_width > 0.0 {
        max_tag_width + sanitize_dim(spec.min_tag_gap_px)
    } else {
        0.0
    };

    // Determine target canvas width and balance column/pair gaps for `flalign` and centered `align`.
    let target_width_opt = spec.display_width_px.or(ctx.column_width_px);
    let mut total_width = target_width_opt
        .unwrap_or(natural_math_block_width + tag_reserve)
        .max(natural_math_block_width)
        .max(max_intertext_width);

    // If `flalign` has display width and multiple pairs, distribute slack across pair gaps.
    let mut block_origin_x = 0.0_f64;
    if spec.env == AlignedEnvKind::FlAlign {
        let usable_w = (total_width - tag_reserve).max(natural_math_block_width);
        let slack = (usable_w - natural_math_block_width).max(0.0);
        if !pair_gap_indices.is_empty() && slack > 0.0 {
            let add_per_gap = slack / (pair_gap_indices.len() as f64);
            for &idx in &pair_gap_indices {
                col_gaps[idx] += add_per_gap;
            }
        }
        if spec.tag_side == EqNumberSide::Left && max_tag_width > 0.0 {
            block_origin_x = tag_reserve;
        }
    } else if let Some(target_w) = target_width_opt {
        total_width = target_w
            .max(natural_math_block_width)
            .max(max_intertext_width);
        // For multi-pair `align`, balance moderate slack into pair gaps (up to 1.5x natural gap)
        // and center the block horizontally inside `total_width`.
        if matches!(spec.env, AlignedEnvKind::Align | AlignedEnvKind::AlignStar)
            && !pair_gap_indices.is_empty()
        {
            let free_w = (total_width - 2.0 * tag_reserve - natural_math_block_width).max(0.0);
            if free_w > 0.0 {
                let max_extra = sanitize_dim(spec.col_pair_gap_px) * 0.5;
                let extra_each = (free_w / ((pair_gap_indices.len() + 2) as f64)).min(max_extra);
                for &idx in &pair_gap_indices {
                    col_gaps[idx] += extra_each;
                }
            }
        }
        let balanced_cols_w: f64 = col_widths.iter().sum::<f64>() + col_gaps.iter().sum::<f64>();
        let balanced_block_w = left_brace_reserve + balanced_cols_w + right_brace_reserve;
        block_origin_x = ((total_width - balanced_block_w) * 0.5).max(0.0);
        if spec.tag_side == EqNumberSide::Left && max_tag_width > 0.0 {
            block_origin_x = block_origin_x.max(tag_reserve);
        }
    } else if spec.tag_side == EqNumberSide::Left && max_tag_width > 0.0 {
        block_origin_x = tag_reserve;
    }

    // Pass 3: Solve exact column x-ranges.
    let mut columns = Vec::with_capacity(num_cols);
    let mut cursor_x = block_origin_x + left_brace_reserve;
    for (c_idx, w) in col_widths.iter().copied().enumerate() {
        let x_start = cursor_x;
        let x_end = x_start + w;
        columns.push(SolvedAlignedColumn {
            col_index: c_idx,
            align: spec.env.column_alignment(c_idx),
            max_width_px: w,
            x_start_px: x_start,
            x_end_px: x_end,
        });
        cursor_x = x_end;
        if let Some(&gap) = col_gaps.get(c_idx) {
            cursor_x += gap;
        }
    }
    let math_block_right_x = cursor_x + right_brace_reserve;
    total_width = total_width.max(math_block_right_x);
    if spec.tag_side == EqNumberSide::Right && max_tag_width > 0.0 && target_width_opt.is_none() {
        total_width = total_width.max(math_block_right_x + tag_reserve);
    }

    // Pass 4: Vertical stacking, Paint IR command emission, and tag collision drop-down.
    let mut commands = Vec::new();
    let mut solved_rows = Vec::with_capacity(measured_rows.len());
    let mut cursor_y = if brace_target_h > 0.0 {
        brace_overhang
    } else {
        0.0
    };
    let mut first_math_top: Option<f64> = None;
    let mut last_math_bottom: f64 = 0.0;

    for (idx, mr) in measured_rows.into_iter().enumerate() {
        if idx > 0 {
            cursor_y += row_gap;
        }
        let y_top = cursor_y;
        let baseline_y = y_top + mr.ascent_px;
        let row_h = mr.ascent_px + mr.descent_px;

        if let Some(prose) = mr.intertext {
            commands.push(draw_text_cmd(
                0.0,
                baseline_y,
                prose,
                ctx.text_font_family.clone(),
                tag_font_size,
                false,
                false,
                ctx.foreground,
                mr.intertext_width_px,
            ));
            let text_rect = make_rect(0.0, y_top, mr.intertext_width_px, row_h);
            solved_rows.push(SolvedAlignedRow {
                row_index: mr.row_index,
                y_top_px: y_top,
                baseline_y_px: baseline_y,
                ascent_px: mr.ascent_px,
                descent_px: mr.descent_px,
                height_px: row_h,
                cell_rects: vec![text_rect],
                resolved_tag: None,
                tag_rect: None,
                tag_overflowed: false,
                is_intertext: true,
            });
            cursor_y = y_top + row_h + mr.extra_below_px;
            continue;
        }

        if first_math_top.is_none() {
            first_math_top = Some(y_top);
        }

        let mut cell_rects = Vec::with_capacity(mr.cells.len());
        let mut row_content_left = f64::INFINITY;
        let mut row_content_right = 0.0_f64;

        for (c_idx, (bx, align_override, is_phantom)) in mr.cells.into_iter().enumerate() {
            let col = columns[c_idx];
            let effective_align = align_override.unwrap_or(col.align);
            let cell_x = match effective_align {
                MatrixColAlign::Left => col.x_start_px,
                MatrixColAlign::Center => {
                    col.x_start_px + ((col.max_width_px - bx.width) * 0.5).max(0.0)
                }
                MatrixColAlign::Right => col.x_start_px + (col.max_width_px - bx.width).max(0.0),
            };
            let cell_y = baseline_y - bx.baseline;
            if !is_phantom {
                commands.extend(emit_layout_box_cmds(&bx, cell_x, cell_y));
            }
            let rect = make_rect(cell_x, cell_y, bx.width, bx.height);
            if bx.width > 0.0 {
                row_content_left = row_content_left.min(rect.x);
                row_content_right = row_content_right.max(rect.x + rect.width);
            }
            cell_rects.push(rect);
        }

        if !row_content_left.is_finite() {
            row_content_left = block_origin_x;
            row_content_right = block_origin_x;
        }

        let mut tag_rect = None;
        let mut tag_overflowed = false;
        let mut row_bottom = y_top + row_h;

        if let Some(tag_str) = &mr.resolved_tag {
            let min_gap = sanitize_dim(spec.min_tag_gap_px);
            let tag_h = tag_font_size * 1.16;
            let (tag_x, collides) = match spec.tag_side {
                EqNumberSide::Right => {
                    let tx = (total_width - mr.tag_width_px).max(0.0);
                    let collision = row_content_right + min_gap > tx + 0.25;
                    (tx, collision)
                }
                EqNumberSide::Left => {
                    let tx = 0.0;
                    let collision = mr.tag_width_px + min_gap > row_content_left + 0.25;
                    (tx, collision)
                }
            };

            let tag_baseline_y = if collides {
                tag_overflowed = true;
                let drop_top = row_bottom + (row_gap * 0.6).max(2.0);
                row_bottom = drop_top + tag_h;
                drop_top + tag_font_size * 0.88
            } else {
                baseline_y
            };

            commands.push(draw_text_cmd(
                tag_x,
                tag_baseline_y,
                tag_str.clone(),
                ctx.text_font_family.clone(),
                tag_font_size,
                false,
                false,
                ctx.foreground,
                mr.tag_width_px,
            ));
            tag_rect = Some(make_rect(
                tag_x,
                tag_baseline_y - tag_font_size * 0.88,
                mr.tag_width_px,
                tag_h,
            ));
        }

        last_math_bottom = row_bottom;
        solved_rows.push(SolvedAlignedRow {
            row_index: mr.row_index,
            y_top_px: y_top,
            baseline_y_px: baseline_y,
            ascent_px: mr.ascent_px,
            descent_px: mr.descent_px,
            height_px: row_bottom - y_top,
            cell_rects,
            resolved_tag: mr.resolved_tag,
            tag_rect,
            tag_overflowed,
            is_intertext: false,
        });

        cursor_y = row_bottom + mr.extra_below_px;
    }

    // Pass 5: Emit extensible optical left/right curly brace for `cases` / `rcases` / `dcases`.
    let mut brace_rect = None;
    let mut actual_brace_h = 0.0;
    if (spec.env.has_left_brace() || spec.env.has_right_brace())
        && let Some(top_y) = first_math_top
    {
        let brace_top = (top_y - brace_overhang).max(0.0);
        let span_h = ((last_math_bottom - top_y) + 2.0 * brace_overhang).max(em * 1.4);
        let (kind, bx) = if spec.env.has_left_brace() {
            (DelimiterKind::LBrace, block_origin_x)
        } else {
            (DelimiterKind::RBrace, cursor_x + brace_gap)
        };
        let asm = assemble_vertical_delimiter(kind, bx, brace_top, span_h, ctx.foreground_ref());
        actual_brace_h = asm.height_px;
        brace_rect = Some(make_rect(bx, brace_top, asm.width_px, asm.height_px));
        commands.extend(emit_delimiter_cmds(&asm));
        cursor_y = cursor_y.max(brace_top + asm.height_px);
    }

    let total_height = cursor_y.max(em * 1.16);
    let math_axis_y = total_height * 0.5;

    let layer_node = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: crate::paint::BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Equation),
            id: None,
            label: Some(format!("aligned-{:?}", spec.env)),
            z_order: 0,
            editor_only: false,
        }),
        children: vec![LayerNode::leaf(commands.clone())],
    };

    AlignedSystemLayout {
        env: spec.env,
        columns,
        rows: solved_rows,
        brace_rect,
        brace_height_px: actual_brace_h,
        total_width_px: total_width,
        total_height_px: total_height,
        math_axis_y_px: math_axis_y,
        layer_node,
        commands,
    }
}

fn resolve_row_tag(
    spec: &AlignedSystemSpec,
    tag_spec: &EqTagSpec,
    auto_counter: &mut usize,
) -> Option<String> {
    match tag_spec {
        EqTagSpec::None => None,
        EqTagSpec::Explicit(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else if t.starts_with('(') && t.ends_with(')') {
                Some(t.to_string())
            } else {
                Some(format!("({t})"))
            }
        }
        EqTagSpec::SubEquation { base, sub_index } => {
            let letter = format_subequation_letter(*sub_index);
            let clean_base = base.trim().trim_start_matches('(').trim_end_matches(')');
            Some(format!("({clean_base}{letter})"))
        }
        EqTagSpec::Auto => {
            if spec.env.is_numbered() {
                let tag = spec.numbering.format_at(*auto_counter);
                *auto_counter += 1;
                Some(tag)
            } else {
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------
// LaTeX & Hancom Aligned Environment Parsers
// ---------------------------------------------------------------------------

/// Parse a LaTeX aligned environment (`\begin{align}`, `align*`, `alignat`, `flalign`,
/// `gather`, `gather*`, `cases`, `rcases`, `dcases`, `split`, `eqnarray`, `eqnarray*`)
/// into an [`AlignedSystemSpec`].
pub fn parse_latex_aligned_env(input: &str) -> Option<AlignedSystemSpec> {
    let trimmed = input.trim();
    let rest = trimmed.strip_prefix("\\begin{")?;
    let close_brace = rest.find('}')?;
    let env_name = rest[..close_brace].trim();
    let after_header = &rest[close_brace + 1..];

    let (env, body_start) = match env_name {
        "align" | "aligned" => (AlignedEnvKind::Align, after_header),
        "align*" => (AlignedEnvKind::AlignStar, after_header),
        "alignat" | "alignat*" => {
            let (pairs_str, remainder) = take_braced_arg(after_header.trim_start())?;
            let pairs = pairs_str.trim().parse::<usize>().unwrap_or(2).max(1);
            (AlignedEnvKind::AlignAt { pairs }, remainder)
        }
        "flalign" | "flalign*" => (AlignedEnvKind::FlAlign, after_header),
        "gather" | "gathered" => (AlignedEnvKind::Gather, after_header),
        "gather*" => (AlignedEnvKind::GatherStar, after_header),
        "cases" => (AlignedEnvKind::Cases, after_header),
        "rcases" => (AlignedEnvKind::RCases, after_header),
        "dcases" => (AlignedEnvKind::DCases, after_header),
        "split" => (AlignedEnvKind::Split, after_header),
        "eqnarray" => (AlignedEnvKind::EqnArray, after_header),
        "eqnarray*" => (AlignedEnvKind::EqnArrayStar, after_header),
        _ => return None,
    };

    let end_marker = format!("\\end{{{env_name}}}");
    let end_idx = body_start.rfind(&end_marker)?;
    let body = body_start[..end_idx].trim();

    let raw_rows = split_top_level_rows_latex(body);
    let mut rows = Vec::new();
    for (raw_row, extra_below_px) in raw_rows {
        let row_trimmed = raw_row.trim();
        if row_trimmed.is_empty() {
            continue;
        }
        if let Some(inter) = extract_macro_arg(row_trimmed, "\\intertext") {
            rows.push(AlignedRow::intertext(inter).with_extra_below(extra_below_px));
            continue;
        }

        let mut tag = EqTagSpec::Auto;
        let mut cleaned = row_trimmed.to_string();
        if cleaned.contains("\\nonumber") {
            tag = EqTagSpec::None;
            cleaned = cleaned.replace("\\nonumber", "");
        }
        if cleaned.contains("\\notag") {
            tag = EqTagSpec::None;
            cleaned = cleaned.replace("\\notag", "");
        }
        if let Some((tag_text, stripped)) = strip_macro_arg(&cleaned, "\\tag") {
            tag = EqTagSpec::Explicit(tag_text);
            cleaned = stripped;
        }

        let raw_cells = split_top_level_delim(&cleaned, '&');
        let cells: Vec<AlignedCell> = raw_cells
            .into_iter()
            .map(|c| AlignedCell::from_latex(&c))
            .collect();
        rows.push(
            AlignedRow::new(cells)
                .with_tag(tag)
                .with_extra_below(extra_below_px),
        );
    }

    Some(AlignedSystemSpec::new(env, rows))
}

/// Parse Hancom Equation Script v6.0 aligned blocks (`eqalign { ... }`, `pile { ... }`,
/// `lpile { ... }`, `rpile { ... }`, `cases { ... }`) into an [`AlignedSystemSpec`].
pub fn parse_hancom_aligned_env(input: &str) -> Option<AlignedSystemSpec> {
    let trimmed = input.trim();
    let lower = trimmed.to_ascii_lowercase();
    let (env, keyword_len) = if lower.starts_with("eqalign") {
        (AlignedEnvKind::HancomEqAlign, 7)
    } else if lower.starts_with("lpile") {
        (AlignedEnvKind::HancomLPile, 5)
    } else if lower.starts_with("rpile") {
        (AlignedEnvKind::HancomRPile, 5)
    } else if lower.starts_with("pile") {
        (AlignedEnvKind::HancomPile, 4)
    } else if lower.starts_with("cases") {
        (AlignedEnvKind::Cases, 5)
    } else {
        return None;
    };

    let after_kw = trimmed[keyword_len..].trim_start();
    let (body, trailing) = take_braced_arg(after_kw)?;
    if !trailing.trim().is_empty() {
        // Only hijack when the entire script is the aligned block itself.
        return None;
    }

    let raw_rows = split_top_level_delim(&body, '#');
    let mut rows = Vec::new();
    for raw_row in raw_rows {
        let rt = raw_row.trim();
        if rt.is_empty() {
            continue;
        }
        let raw_cells = split_top_level_delim(rt, '&');
        let cells: Vec<AlignedCell> = raw_cells
            .into_iter()
            .map(|c| AlignedCell::from_script(&c))
            .collect();
        rows.push(AlignedRow::new(cells));
    }
    Some(AlignedSystemSpec::new(env, rows))
}

/// Split a LaTeX environment body on top-level `\\` row separators (parsing optional `[6pt]` skip).
pub(crate) fn split_top_level_rows_latex(body: &str) -> Vec<(String, f64)> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = (depth - 1).max(0);
                i += 1;
            }
            b'\\' if depth == 0 && i + 1 < bytes.len() && bytes[i + 1] == b'\\' => {
                let segment = body[start..i].to_string();
                i += 2;
                let (extra_px, next_i) = parse_optional_skip_bracket(body, i);
                out.push((segment, extra_px));
                i = next_i;
                start = i;
            }
            _ => i += 1,
        }
    }
    if start <= body.len() {
        let tail = body[start..].to_string();
        if !tail.trim().is_empty() {
            out.push((tail, 0.0));
        }
    }
    out
}

fn parse_optional_skip_bracket(s: &str, mut idx: usize) -> (f64, usize) {
    let bytes = s.as_bytes();
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    if idx < bytes.len()
        && bytes[idx] == b'['
        && let Some(close) = s[idx + 1..].find(']')
    {
        let dim_str = s[idx + 1..idx + 1 + close].trim();
        let px = parse_tex_dimen_px(dim_str);
        return (px, idx + 1 + close + 1);
    }
    (0.0, idx)
}

fn parse_tex_dimen_px(s: &str) -> f64 {
    let lower = s.trim().to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix("pt") {
        num.trim().parse::<f64>().unwrap_or(0.0) * (96.0 / 72.0)
    } else if let Some(num) = lower.strip_suffix("px") {
        num.trim().parse::<f64>().unwrap_or(0.0)
    } else if let Some(num) = lower.strip_suffix("em") {
        num.trim().parse::<f64>().unwrap_or(0.0) * 16.0
    } else if let Some(num) = lower.strip_suffix("mm") {
        num.trim().parse::<f64>().unwrap_or(0.0) * (96.0 / 25.4)
    } else {
        lower.parse::<f64>().unwrap_or(0.0)
    }
}

/// Split `text` on top-level occurrences of `delim` outside `{ ... }` groups.
pub(crate) fn split_top_level_delim(text: &str, delim: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut prev_backslash = false;

    for ch in text.chars() {
        if prev_backslash {
            cur.push(ch);
            prev_backslash = false;
            continue;
        }
        if ch == '\\' {
            cur.push(ch);
            prev_backslash = true;
            continue;
        }
        if ch == '{' {
            depth += 1;
            cur.push(ch);
        } else if ch == '}' {
            depth = (depth - 1).max(0);
            cur.push(ch);
        } else if ch == delim && depth == 0 {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    parts.push(cur);
    parts
}

/// Extract a leading `{ ... }` balanced group, returning `(inner, remaining_slice)`.
pub(crate) fn take_braced_arg(s: &str) -> Option<(String, &str)> {
    let rest = s.strip_prefix('{')?;
    let mut depth = 1i32;
    for (byte_idx, ch) in rest.char_indices() {
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                return Some((rest[..byte_idx].to_string(), &rest[byte_idx + 1..]));
            }
        }
    }
    None
}

fn extract_macro_arg(s: &str, macro_name: &str) -> Option<String> {
    let after = s.strip_prefix(macro_name)?.trim_start();
    let (inner, _) = take_braced_arg(after)?;
    Some(inner)
}

fn strip_macro_arg(s: &str, macro_name: &str) -> Option<(String, String)> {
    let pos = s.find(macro_name)?;
    let before = &s[..pos];
    let after_macro = s[pos + macro_name.len()..].trim_start();
    let (arg, tail) = take_braced_arg(after_macro)?;
    let mut combined = String::with_capacity(before.len() + tail.len());
    combined.push_str(before);
    combined.push_str(tail);
    Some((arg, combined))
}
