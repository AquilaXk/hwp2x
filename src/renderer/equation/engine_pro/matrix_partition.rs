//! Partitioned, augmented, and bordered matrix layout engine.
//!
//! Supports arbitrary per-column alignments (`l`/`c`/`r`), solid/dashed/dotted/double
//! vertical and horizontal partition rules (`[A | b]`, block matrices), `bordermatrix`
//! row/column border labels outside delimiters, exact vector ellipsis dots
//! (`\cdots`, `\vdots`, `\ddots`, `\iddots`, `\hdotsfor{n}`), multi-column spans,
//! and multi-piece extensible optical outer delimiters.
//!
//! Pure Rust (Edition 2024), zero `unsafe`, zero `std::time` (100% `wasm32`-safe).

use crate::paint::{
    BorderLineStyle, GroupMetadata, LayerNode, LineCap, LineJoin, PaintCommand, SemanticRole,
    StrokeStyle,
};
use crate::renderer::equation::bridge::latex_to_ast;
use crate::renderer::equation::engine_pro::aligned_systems::{
    split_top_level_delim, split_top_level_rows_latex, take_braced_arg,
};
use crate::renderer::equation::engine_pro::{
    MathStyleContext, draw_circle_cmd, emit_delimiter_cmds, emit_layout_box_cmds, layout_expr_box,
    make_rect, sanitize_dim, stroke_line_cmd,
};
use crate::renderer::equation::visual_pro::{
    DelimiterKind, MathStyle, assemble_vertical_delimiter,
};
use crate::renderer::equation::{EqLayoutBox, EqNode, MatrixColAlign, parse_equation};
use crate::units::RectPx;

/// Visual line style for vertical and horizontal matrix partition rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PartitionRuleStyle {
    #[default]
    None,
    Solid,
    Dashed,
    Dotted,
    Double,
}

impl PartitionRuleStyle {
    /// Returns `true` if a visible rule should be drawn at this boundary.
    #[inline]
    pub const fn is_visible(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Map to Paint IR v2 [`BorderLineStyle`].
    #[inline]
    pub const fn to_border_line_style(self) -> BorderLineStyle {
        match self {
            Self::None => BorderLineStyle::None,
            Self::Solid => BorderLineStyle::Solid,
            Self::Dashed => BorderLineStyle::Dash,
            Self::Dotted => BorderLineStyle::Dot,
            Self::Double => BorderLineStyle::DoubleSlim,
        }
    }
}

/// Outer delimiter pair enclosing a matrix body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MatrixDelimiterStyle {
    None,
    Paren,
    #[default]
    Bracket,
    Brace,
    Vert,
    DoubleVert,
    Angle,
    Custom {
        left: DelimiterKind,
        right: DelimiterKind,
    },
}

impl MatrixDelimiterStyle {
    /// Resolve the left and right [`DelimiterKind`] pair, or `None` for bare arrays.
    pub const fn delimiters(self) -> Option<(DelimiterKind, DelimiterKind)> {
        match self {
            Self::None => None,
            Self::Paren => Some((DelimiterKind::LParen, DelimiterKind::RParen)),
            Self::Bracket => Some((DelimiterKind::LBracket, DelimiterKind::RBracket)),
            Self::Brace => Some((DelimiterKind::LBrace, DelimiterKind::RBrace)),
            Self::Vert => Some((DelimiterKind::Vert, DelimiterKind::Vert)),
            Self::DoubleVert => Some((DelimiterKind::DoubleVert, DelimiterKind::DoubleVert)),
            Self::Angle => Some((DelimiterKind::LAngle, DelimiterKind::RAngle)),
            Self::Custom { left, right } => Some((left, right)),
        }
    }
}

/// Geometric vector ellipsis dot pattern inside a matrix cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MatrixEllipsisKind {
    /// Horizontal centered dots (`\cdots` / `\hdots`).
    Hdots,
    /// Vertical stacked dots (`\vdots`).
    Vdots,
    /// Descending main-diagonal dots top-left to bottom-right (`\ddots`).
    Ddots,
    /// Ascending anti-diagonal dots bottom-left to top-right (`\iddots` / `\adots`).
    Iddots,
    /// Multi-column horizontal dot leader (`\hdotsfor{cols}`).
    HdotsFor { cols: usize },
}

/// Content of a single matrix cell.
#[derive(Debug, Clone, PartialEq)]
pub enum MatrixCellContent {
    Expr(EqNode),
    Script(String),
    Ellipsis(MatrixEllipsisKind),
    Empty,
    MultiColumn {
        span: usize,
        align: MatrixColAlign,
        content: Box<MatrixCellContent>,
    },
}

impl MatrixCellContent {
    /// Create a cell from a pre-parsed [`EqNode`].
    pub fn expr(node: EqNode) -> Self {
        Self::Expr(node)
    }

    /// Create a cell from a Hancom/LaTeX script snippet, recognizing ellipsis commands automatically.
    pub fn script(text: &str) -> Self {
        let t = text.trim();
        match t {
            "" => Self::Empty,
            "\\cdots" | "\\hdots" | "\\dots" | "⋯" | "cdots" => {
                Self::Ellipsis(MatrixEllipsisKind::Hdots)
            }
            "\\vdots" | "⋮" | "vdots" => Self::Ellipsis(MatrixEllipsisKind::Vdots),
            "\\ddots" | "⋱" | "ddots" => Self::Ellipsis(MatrixEllipsisKind::Ddots),
            "\\iddots" | "\\adots" | "⋰" | "iddots" => Self::Ellipsis(MatrixEllipsisKind::Iddots),
            _ => {
                if let Some(after) = t.strip_prefix("\\hdotsfor")
                    && let Some((n_str, _)) = take_braced_arg(after.trim_start())
                {
                    let cols = n_str.trim().parse::<usize>().unwrap_or(2).max(1);
                    return Self::Ellipsis(MatrixEllipsisKind::HdotsFor { cols });
                }
                Self::Script(t.to_string())
            }
        }
    }

    /// Create a geometric ellipsis cell.
    pub fn ellipsis(kind: MatrixEllipsisKind) -> Self {
        Self::Ellipsis(kind)
    }

    /// Create a multi-column spanning cell.
    pub fn multicolumn(span: usize, align: MatrixColAlign, content: MatrixCellContent) -> Self {
        Self::MultiColumn {
            span: span.max(1),
            align,
            content: Box::new(content),
        }
    }

    /// Number of logical columns occupied by this cell.
    pub fn col_span(&self) -> usize {
        match self {
            Self::Ellipsis(MatrixEllipsisKind::HdotsFor { cols }) => (*cols).max(1),
            Self::MultiColumn { span, .. } => (*span).max(1),
            _ => 1,
        }
    }
}

/// Optional outer border labels for `bordermatrix` / `kbordermatrix`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BorderLabels {
    /// Column labels aligned above each matrix column, outside the top of the delimiters.
    pub top: Vec<Option<EqNode>>,
    /// Column labels aligned below each matrix column, outside the bottom of the delimiters.
    pub bottom: Vec<Option<EqNode>>,
    /// Row labels aligned to the left of the left delimiter on each row's baseline.
    pub left: Vec<Option<EqNode>>,
    /// Row labels aligned to the right of the right delimiter on each row's baseline.
    pub right: Vec<Option<EqNode>>,
}

impl BorderLabels {
    /// Returns `true` if no border labels are present on any side.
    pub fn is_empty(&self) -> bool {
        self.top.iter().all(Option::is_none)
            && self.bottom.iter().all(Option::is_none)
            && self.left.iter().all(Option::is_none)
            && self.right.iter().all(Option::is_none)
    }
}

/// Complete specification of a partitioned, augmented, or bordered matrix.
#[derive(Debug, Clone, PartialEq)]
pub struct PartitionedMatrixSpec {
    pub rows: Vec<Vec<MatrixCellContent>>,
    /// Per-column horizontal alignment (defaults to `Center` for unspecified columns).
    pub col_aligns: Vec<MatrixColAlign>,
    /// Vertical partition rules indexed `0..=num_cols` (`0` = left edge, `k` = between col `k-1` and `k`).
    pub v_rules: Vec<PartitionRuleStyle>,
    /// Horizontal partition rules indexed `0..=num_rows` (`0` = top edge, `r` = between row `r-1` and `r`).
    pub h_rules: Vec<PartitionRuleStyle>,
    pub delimiter: MatrixDelimiterStyle,
    pub border_labels: Option<BorderLabels>,
    pub col_gap_px: f64,
    pub row_gap_px: f64,
    /// Extra padding inserted on each side of a vertical or horizontal partition rule.
    pub rule_padding_px: f64,
    /// Stroke thickness of partition rules (when `<= 0.0`, uses `ctx.rule_thickness_px()`).
    pub rule_thickness_px: f64,
    /// Dash segment length in pixels for `PartitionRuleStyle::Dashed`.
    pub dash_on_px: f64,
    /// Dash gap length in pixels for `PartitionRuleStyle::Dashed`.
    pub dash_off_px: f64,
    /// Render cells in compact `Script` style (`\begin{smallmatrix}`).
    pub small_matrix: bool,
}

impl PartitionedMatrixSpec {
    /// Construct a matrix specification with default centered columns and no partition rules.
    pub fn new(rows: Vec<Vec<MatrixCellContent>>, delimiter: MatrixDelimiterStyle) -> Self {
        Self {
            rows,
            col_aligns: Vec::new(),
            v_rules: Vec::new(),
            h_rules: Vec::new(),
            delimiter,
            border_labels: None,
            col_gap_px: 12.0,
            row_gap_px: 6.0,
            rule_padding_px: 4.5,
            rule_thickness_px: 0.0,
            dash_on_px: 4.0,
            dash_off_px: 3.0,
            small_matrix: false,
        }
    }

    /// Construct an augmented matrix `[A | b]` by joining `left_rows` and `right_rows` with
    /// a vertical partition rule of `rule_style` between the two blocks.
    pub fn augmented(
        left_rows: Vec<Vec<MatrixCellContent>>,
        right_rows: Vec<Vec<MatrixCellContent>>,
        delimiter: MatrixDelimiterStyle,
        rule_style: PartitionRuleStyle,
    ) -> Self {
        let left_cols = left_rows
            .iter()
            .map(|r| r.iter().map(MatrixCellContent::col_span).sum::<usize>())
            .max()
            .unwrap_or(0);
        let right_cols = right_rows
            .iter()
            .map(|r| r.iter().map(MatrixCellContent::col_span).sum::<usize>())
            .max()
            .unwrap_or(0);
        let total_rows = left_rows.len().max(right_rows.len());
        let mut combined = Vec::with_capacity(total_rows);
        for r in 0..total_rows {
            let mut row = Vec::with_capacity(left_cols + right_cols);
            if let Some(lr) = left_rows.get(r) {
                row.extend(lr.iter().cloned());
                let used: usize = lr.iter().map(MatrixCellContent::col_span).sum();
                for _ in used..left_cols {
                    row.push(MatrixCellContent::Empty);
                }
            } else {
                for _ in 0..left_cols {
                    row.push(MatrixCellContent::Empty);
                }
            }
            if let Some(rr) = right_rows.get(r) {
                row.extend(rr.iter().cloned());
            }
            combined.push(row);
        }
        let mut spec = Self::new(combined, delimiter);
        spec = spec.with_v_rule(left_cols, rule_style);
        spec
    }

    /// Apply a LaTeX column specification string such as `"cc|c"`, `"r:cc||l"`, or `"|l|c|r|"`.
    pub fn with_col_spec(mut self, spec_str: &str) -> Self {
        let (aligns, v_rules) = parse_column_spec(spec_str);
        self.col_aligns = aligns;
        self.v_rules = v_rules;
        self
    }

    /// Set a vertical partition rule at column boundary `boundary_idx` (`0..=num_cols`).
    pub fn with_v_rule(mut self, boundary_idx: usize, style: PartitionRuleStyle) -> Self {
        if self.v_rules.len() <= boundary_idx {
            self.v_rules
                .resize(boundary_idx + 1, PartitionRuleStyle::None);
        }
        self.v_rules[boundary_idx] = style;
        self
    }

    /// Set a horizontal partition rule at row boundary `boundary_idx` (`0..=num_rows`).
    pub fn with_h_rule(mut self, boundary_idx: usize, style: PartitionRuleStyle) -> Self {
        if self.h_rules.len() <= boundary_idx {
            self.h_rules
                .resize(boundary_idx + 1, PartitionRuleStyle::None);
        }
        self.h_rules[boundary_idx] = style;
        self
    }

    /// Attach `bordermatrix` outer row/column labels.
    pub fn with_border_labels(mut self, labels: BorderLabels) -> Self {
        self.border_labels = Some(labels);
        self
    }

    /// Enable or disable compact `smallmatrix` script-size rendering.
    pub fn with_small_matrix(mut self, small: bool) -> Self {
        self.small_matrix = small;
        if small {
            self.col_gap_px = 6.0;
            self.row_gap_px = 3.0;
        }
        self
    }
}

/// Exact geometric coordinates of an emitted vertical or horizontal partition rule.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartitionRuleGeometry {
    pub is_vertical: bool,
    pub boundary_index: usize,
    pub style: PartitionRuleStyle,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub stroke_width_px: f64,
    /// Present for [`PartitionRuleStyle::Double`] (parallel offset companion rule).
    pub secondary_line: Option<(f64, f64, f64, f64)>,
}

/// Exact center and radius of a geometric ellipsis dot emitted inside the matrix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EllipsisDot {
    pub cx: f64,
    pub cy: f64,
    pub radius: f64,
    pub kind: MatrixEllipsisKind,
    pub row: usize,
    pub col: usize,
}

/// Complete solved geometry and Paint IR v2 commands for a partitioned/bordered matrix.
#[derive(Debug, Clone)]
pub struct SolvedMatrixLayout {
    pub col_widths: Vec<f64>,
    pub col_x_offsets: Vec<f64>,
    pub row_heights: Vec<f64>,
    pub row_ascents: Vec<f64>,
    pub row_descents: Vec<f64>,
    pub row_y_offsets: Vec<f64>,
    /// Interior bounding box of the matrix cells and partition rules (between delimiters).
    pub body_rect: RectPx,
    pub left_delim_rect: Option<RectPx>,
    pub right_delim_rect: Option<RectPx>,
    pub vertical_rules: Vec<PartitionRuleGeometry>,
    pub horizontal_rules: Vec<PartitionRuleGeometry>,
    pub cell_rects: Vec<Vec<RectPx>>,
    pub top_label_rects: Vec<Option<RectPx>>,
    pub bottom_label_rects: Vec<Option<RectPx>>,
    pub left_label_rects: Vec<Option<RectPx>>,
    pub right_label_rects: Vec<Option<RectPx>>,
    pub ellipsis_dots: Vec<EllipsisDot>,
    pub total_width_px: f64,
    pub total_height_px: f64,
    pub math_axis_y_px: f64,
    pub layer_node: LayerNode,
    pub commands: Vec<PaintCommand>,
}

/// Parse a LaTeX tabular/array column specifier string (e.g. `"cc|c"`, `"r:c||l"`, `"|l.r|"`)
/// into `(col_aligns, v_rules)` where `v_rules.len() == col_aligns.len() + 1`.
///
/// Supported vertical rule tokens:
/// - `|` -> `Solid`
/// - `||` -> `Double`
/// - `:` -> `Dashed` (standard `arydshln` convention)
/// - `.` -> `Dotted`
pub fn parse_column_spec(spec_str: &str) -> (Vec<MatrixColAlign>, Vec<PartitionRuleStyle>) {
    let mut aligns = Vec::new();
    let mut v_rules = vec![PartitionRuleStyle::None];
    let chars: Vec<char> = spec_str.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        match chars[i] {
            'l' | 'L' => {
                aligns.push(MatrixColAlign::Left);
                v_rules.push(PartitionRuleStyle::None);
                i += 1;
            }
            'c' | 'C' => {
                aligns.push(MatrixColAlign::Center);
                v_rules.push(PartitionRuleStyle::None);
                i += 1;
            }
            'r' | 'R' => {
                aligns.push(MatrixColAlign::Right);
                v_rules.push(PartitionRuleStyle::None);
                i += 1;
            }
            '|' => {
                let boundary = aligns.len();
                if i + 1 < chars.len() && chars[i + 1] == '|' {
                    v_rules[boundary] = PartitionRuleStyle::Double;
                    i += 2;
                } else {
                    v_rules[boundary] = if v_rules[boundary] == PartitionRuleStyle::Solid {
                        PartitionRuleStyle::Double
                    } else {
                        PartitionRuleStyle::Solid
                    };
                    i += 1;
                }
            }
            ':' => {
                let boundary = aligns.len();
                v_rules[boundary] = PartitionRuleStyle::Dashed;
                i += 1;
            }
            '.' => {
                let boundary = aligns.len();
                v_rules[boundary] = PartitionRuleStyle::Dotted;
                i += 1;
            }
            _ => i += 1,
        }
    }
    (aligns, v_rules)
}

/// Internal measured representation of one cell in the matrix grid.
enum MeasuredCell {
    Box {
        bx: EqLayoutBox,
        span: usize,
        align_override: Option<MatrixColAlign>,
    },
    Ellipsis {
        kind: MatrixEllipsisKind,
        span: usize,
        min_w: f64,
        min_h: f64,
    },
    Empty {
        span: usize,
    },
}

impl MeasuredCell {
    fn span(&self) -> usize {
        match self {
            Self::Box { span, .. } | Self::Ellipsis { span, .. } | Self::Empty { span } => *span,
        }
    }

    fn width(&self) -> f64 {
        match self {
            Self::Box { bx, .. } => sanitize_dim(bx.width),
            Self::Ellipsis { min_w, .. } => *min_w,
            Self::Empty { .. } => 0.0,
        }
    }

    fn ascent(&self, default_asc: f64) -> f64 {
        match self {
            Self::Box { bx, .. } => bx.baseline.max(0.0),
            Self::Ellipsis { min_h, .. } => (*min_h * 0.65).max(default_asc),
            Self::Empty { .. } => default_asc,
        }
    }

    fn descent(&self, default_desc: f64) -> f64 {
        match self {
            Self::Box { bx, .. } => (bx.height - bx.baseline).max(0.0),
            Self::Ellipsis { min_h, .. } => (*min_h * 0.35).max(default_desc),
            Self::Empty { .. } => default_desc,
        }
    }
}

/// Solve full geometry and Paint IR v2 scene for a partitioned, augmented, or bordered matrix.
pub fn solve_partitioned_matrix(
    spec: &PartitionedMatrixSpec,
    ctx: &MathStyleContext,
) -> SolvedMatrixLayout {
    let cell_ctx = if spec.small_matrix {
        ctx.with_style(MathStyle::Script)
    } else {
        ctx.with_style(MathStyle::Text)
    };
    let label_ctx = ctx.with_style(MathStyle::Script);
    let em = cell_ctx.effective_font_size_px();
    let default_asc = em * 0.86;
    let default_desc = em * 0.28;
    let rule_w = if spec.rule_thickness_px > 0.0 && spec.rule_thickness_px.is_finite() {
        spec.rule_thickness_px
    } else {
        cell_ctx.rule_thickness_px()
    };
    let double_rule_sep = (rule_w * 2.4).max(2.2);

    // Pass 1: Measure every cell and compute logical row/column counts.
    let num_rows = spec.rows.len();
    let mut num_cols = spec.col_aligns.len();
    let mut measured_grid: Vec<Vec<(usize, MeasuredCell)>> = Vec::with_capacity(num_rows);

    for row in &spec.rows {
        let mut col_cursor = 0usize;
        let mut measured_row = Vec::with_capacity(row.len());
        for cell in row {
            let m = measure_matrix_cell(cell, &cell_ctx, em);
            let span = m.span();
            measured_row.push((col_cursor, m));
            col_cursor += span;
        }
        num_cols = num_cols.max(col_cursor);
        measured_grid.push(measured_row);
    }

    if let Some(labels) = &spec.border_labels {
        num_cols = num_cols.max(labels.top.len()).max(labels.bottom.len());
    }

    // Measure border labels if present.
    let mut top_label_boxes: Vec<Option<EqLayoutBox>> = vec![None; num_cols];
    let mut bottom_label_boxes: Vec<Option<EqLayoutBox>> = vec![None; num_cols];
    let mut left_label_boxes: Vec<Option<EqLayoutBox>> = vec![None; num_rows];
    let mut right_label_boxes: Vec<Option<EqLayoutBox>> = vec![None; num_rows];

    if let Some(labels) = &spec.border_labels {
        for (c, opt) in labels.top.iter().enumerate() {
            if c < num_cols
                && let Some(node) = opt
            {
                top_label_boxes[c] = Some(layout_expr_box(node, &label_ctx));
            }
        }
        for (c, opt) in labels.bottom.iter().enumerate() {
            if c < num_cols
                && let Some(node) = opt
            {
                bottom_label_boxes[c] = Some(layout_expr_box(node, &label_ctx));
            }
        }
        for (r, opt) in labels.left.iter().enumerate() {
            if r < num_rows
                && let Some(node) = opt
            {
                left_label_boxes[r] = Some(layout_expr_box(node, &label_ctx));
            }
        }
        for (r, opt) in labels.right.iter().enumerate() {
            if r < num_rows
                && let Some(node) = opt
            {
                right_label_boxes[r] = Some(layout_expr_box(node, &label_ctx));
            }
        }
    }

    // Pass 2: Solve column widths (single-column cells + border top/bottom labels first, then spans).
    let mut col_widths = vec![(em * 0.55).max(4.0); num_cols];
    for c in 0..num_cols {
        if let Some(bx) = &top_label_boxes[c] {
            col_widths[c] = col_widths[c].max(sanitize_dim(bx.width));
        }
        if let Some(bx) = &bottom_label_boxes[c] {
            col_widths[c] = col_widths[c].max(sanitize_dim(bx.width));
        }
    }
    for row in &measured_grid {
        for (col_start, m) in row {
            if m.span() == 1 && *col_start < num_cols {
                col_widths[*col_start] = col_widths[*col_start].max(m.width());
            }
        }
    }

    let col_gap = sanitize_dim(spec.col_gap_px);
    let rule_pad = sanitize_dim(spec.rule_padding_px);

    let v_rule_at = |boundary: usize| -> PartitionRuleStyle {
        spec.v_rules
            .get(boundary)
            .copied()
            .unwrap_or(PartitionRuleStyle::None)
    };
    let h_rule_at = |boundary: usize| -> PartitionRuleStyle {
        spec.h_rules
            .get(boundary)
            .copied()
            .unwrap_or(PartitionRuleStyle::None)
    };

    // Distribute multi-column span widths across covered columns.
    for row in &measured_grid {
        for (col_start, m) in row {
            let span = m.span();
            if span > 1 && *col_start < num_cols {
                let end_col = (*col_start + span).min(num_cols);
                let actual_span = end_col - *col_start;
                if actual_span == 0 {
                    continue;
                }
                let mut current_span_w: f64 = col_widths[*col_start..end_col].iter().sum();
                for boundary in (*col_start + 1)..end_col {
                    current_span_w += col_boundary_gap(
                        v_rule_at(boundary),
                        col_gap,
                        rule_pad,
                        rule_w,
                        double_rule_sep,
                    );
                }
                let needed = m.width();
                if needed > current_span_w {
                    let add_each = (needed - current_span_w) / (actual_span as f64);
                    for w in &mut col_widths[*col_start..end_col] {
                        *w += add_each;
                    }
                }
            }
        }
    }

    // Pass 3: Solve per-row ascents and descents (including left/right border labels).
    let mut row_ascents = vec![default_asc; num_rows];
    let mut row_descents = vec![default_desc; num_rows];
    let mut row_heights = vec![default_asc + default_desc; num_rows];

    for (r, row) in measured_grid.iter().enumerate() {
        let mut asc = default_asc;
        let mut desc = default_desc;
        for (_, m) in row {
            asc = asc.max(m.ascent(default_asc));
            desc = desc.max(m.descent(default_desc));
        }
        if let Some(bx) = &left_label_boxes[r] {
            asc = asc.max(bx.baseline.max(0.0));
            desc = desc.max((bx.height - bx.baseline).max(0.0));
        }
        if let Some(bx) = &right_label_boxes[r] {
            asc = asc.max(bx.baseline.max(0.0));
            desc = desc.max((bx.height - bx.baseline).max(0.0));
        }
        row_ascents[r] = asc;
        row_descents[r] = desc;
        row_heights[r] = asc + desc;
    }

    // Pass 4: Compute interior body dimensions, outer border label margins, and delimiter sizes.
    let row_gap = sanitize_dim(spec.row_gap_px);
    let inner_pad_x = (em * 0.25).clamp(3.0, 7.0);
    let inner_pad_y = (em * 0.16).clamp(2.0, 5.0);

    // Compute relative x positions inside body (starting at 0.0).
    let mut rel_col_x = Vec::with_capacity(num_cols);
    let mut rel_v_rule_x: Vec<(usize, PartitionRuleStyle, f64)> = Vec::new();
    let mut bx_cursor = inner_pad_x;

    let left_edge_rule = v_rule_at(0);
    if left_edge_rule.is_visible() {
        let rx = bx_cursor + rule_thickness_for(left_edge_rule, rule_w, double_rule_sep) * 0.5;
        rel_v_rule_x.push((0, left_edge_rule, rx));
        bx_cursor += rule_thickness_for(left_edge_rule, rule_w, double_rule_sep) + rule_pad;
    }

    for (c, &col_w) in col_widths.iter().enumerate() {
        rel_col_x.push(bx_cursor);
        bx_cursor += col_w;
        if c + 1 < num_cols {
            let boundary = c + 1;
            let rule_style = v_rule_at(boundary);
            if rule_style.is_visible() {
                let half_gap = (col_gap * 0.5).max(rule_pad);
                let rw = rule_thickness_for(rule_style, rule_w, double_rule_sep);
                let rx = bx_cursor + half_gap + rw * 0.5;
                rel_v_rule_x.push((boundary, rule_style, rx));
                bx_cursor += half_gap * 2.0 + rw;
            } else {
                bx_cursor += col_gap;
            }
        }
    }

    let right_edge_rule = v_rule_at(num_cols);
    if right_edge_rule.is_visible() {
        bx_cursor += rule_pad;
        let rw = rule_thickness_for(right_edge_rule, rule_w, double_rule_sep);
        let rx = bx_cursor + rw * 0.5;
        rel_v_rule_x.push((num_cols, right_edge_rule, rx));
        bx_cursor += rw;
    }
    let body_w = (bx_cursor + inner_pad_x).max(em * 0.8);

    // Compute relative y positions inside body (starting at 0.0).
    let mut rel_row_y = Vec::with_capacity(num_rows);
    let mut rel_h_rule_y: Vec<(usize, PartitionRuleStyle, f64)> = Vec::new();
    let mut by_cursor = inner_pad_y;

    let top_edge_rule = h_rule_at(0);
    if top_edge_rule.is_visible() {
        let rw = rule_thickness_for(top_edge_rule, rule_w, double_rule_sep);
        let ry = by_cursor + rw * 0.5;
        rel_h_rule_y.push((0, top_edge_rule, ry));
        by_cursor += rw + rule_pad;
    }

    for (r, &row_h) in row_heights.iter().enumerate() {
        rel_row_y.push(by_cursor);
        by_cursor += row_h;
        if r + 1 < num_rows {
            let boundary = r + 1;
            let rule_style = h_rule_at(boundary);
            if rule_style.is_visible() {
                let half_gap = (row_gap * 0.5).max(rule_pad);
                let rw = rule_thickness_for(rule_style, rule_w, double_rule_sep);
                let ry = by_cursor + half_gap + rw * 0.5;
                rel_h_rule_y.push((boundary, rule_style, ry));
                by_cursor += half_gap * 2.0 + rw;
            } else {
                by_cursor += row_gap;
            }
        }
    }

    let bottom_edge_rule = h_rule_at(num_rows);
    if bottom_edge_rule.is_visible() {
        by_cursor += rule_pad;
        let rw = rule_thickness_for(bottom_edge_rule, rule_w, double_rule_sep);
        let ry = by_cursor + rw * 0.5;
        rel_h_rule_y.push((num_rows, bottom_edge_rule, ry));
        by_cursor += rw;
    }
    let body_h = (by_cursor + inner_pad_y).max(em * 1.16);

    // Measure border label band heights & widths.
    let label_gap = (em * 0.28).clamp(3.0, 6.0);
    let top_band_h = top_label_boxes
        .iter()
        .flatten()
        .map(|b| sanitize_dim(b.height))
        .fold(0.0_f64, f64::max);
    let bottom_band_h = bottom_label_boxes
        .iter()
        .flatten()
        .map(|b| sanitize_dim(b.height))
        .fold(0.0_f64, f64::max);
    let left_band_w = left_label_boxes
        .iter()
        .flatten()
        .map(|b| sanitize_dim(b.width))
        .fold(0.0_f64, f64::max);
    let right_band_w = right_label_boxes
        .iter()
        .flatten()
        .map(|b| sanitize_dim(b.width))
        .fold(0.0_f64, f64::max);

    let top_offset_y = if top_band_h > 0.0 {
        top_band_h + label_gap
    } else {
        0.0
    };
    let left_offset_x = if left_band_w > 0.0 {
        left_band_w + label_gap
    } else {
        0.0
    };

    // Assemble optical delimiters spanning `body_h`.
    let delim_gap = (em * 0.14).clamp(1.5, 4.0);
    let (left_delim_asm, right_delim_asm) = if let Some((lk, rk)) = spec.delimiter.delimiters() {
        let la = assemble_vertical_delimiter(lk, 0.0, 0.0, body_h, ctx.foreground_ref());
        let ra = assemble_vertical_delimiter(rk, 0.0, 0.0, body_h, ctx.foreground_ref());
        (Some(la), Some(ra))
    } else {
        (None, None)
    };

    let left_delim_w = left_delim_asm
        .as_ref()
        .map_or(0.0, |a| a.width_px + delim_gap);
    let right_delim_w = right_delim_asm
        .as_ref()
        .map_or(0.0, |a| a.width_px + delim_gap);

    let body_x = left_offset_x + left_delim_w;
    let body_y = top_offset_y;
    let body_rect = make_rect(body_x, body_y, body_w, body_h);

    let col_x_offsets: Vec<f64> = rel_col_x.iter().map(|&rx| body_x + rx).collect();
    let row_y_offsets: Vec<f64> = rel_row_y.iter().map(|&ry| body_y + ry).collect();

    // Pass 5: Emit Paint IR v2 commands (partition rules, cells, ellipsis dots, delimiters, border labels).
    let mut commands = Vec::new();
    let mut vertical_rules = Vec::with_capacity(rel_v_rule_x.len());
    let mut horizontal_rules = Vec::with_capacity(rel_h_rule_y.len());

    // Emit vertical partition rules clipped cleanly inside body height.
    let v_y1 = body_y + inner_pad_y * 0.4;
    let v_y2 = body_y + body_h - inner_pad_y * 0.4;
    for (boundary_idx, style, rx) in rel_v_rule_x {
        let abs_x = body_x + rx;
        let geom = emit_partition_rule(
            true,
            boundary_idx,
            style,
            abs_x,
            v_y1,
            abs_x,
            v_y2,
            rule_w,
            double_rule_sep,
            spec.dash_on_px,
            spec.dash_off_px,
            ctx.foreground,
            &mut commands,
        );
        vertical_rules.push(geom);
    }

    // Emit horizontal partition rules spanning body width.
    let h_x1 = body_x + inner_pad_x * 0.4;
    let h_x2 = body_x + body_w - inner_pad_x * 0.4;
    for (boundary_idx, style, ry) in rel_h_rule_y {
        let abs_y = body_y + ry;
        let geom = emit_partition_rule(
            false,
            boundary_idx,
            style,
            h_x1,
            abs_y,
            h_x2,
            abs_y,
            rule_w,
            double_rule_sep,
            spec.dash_on_px,
            spec.dash_off_px,
            ctx.foreground,
            &mut commands,
        );
        horizontal_rules.push(geom);
    }

    // Emit matrix cells and geometric ellipsis dots.
    let mut cell_rects = Vec::with_capacity(num_rows);
    let mut ellipsis_dots = Vec::new();
    for (r, row) in measured_grid.into_iter().enumerate() {
        let row_top = row_y_offsets[r];
        let row_baseline = row_top + row_ascents[r];
        let row_h = row_heights[r];
        let mut r_rects = Vec::with_capacity(row.len());

        for (col_start, measured) in row {
            if col_start >= num_cols {
                continue;
            }
            let span = measured.span();
            let end_col = (col_start + span).min(num_cols);
            let slot_x = col_x_offsets[col_start];
            let slot_right = col_x_offsets[end_col - 1] + col_widths[end_col - 1];
            let slot_w = (slot_right - slot_x).max(0.0);

            match measured {
                MeasuredCell::Box {
                    bx, align_override, ..
                } => {
                    let col_align = align_override.unwrap_or_else(|| {
                        spec.col_aligns
                            .get(col_start)
                            .copied()
                            .unwrap_or(MatrixColAlign::Center)
                    });
                    let cx = match col_align {
                        MatrixColAlign::Left => slot_x,
                        MatrixColAlign::Center => slot_x + ((slot_w - bx.width) * 0.5).max(0.0),
                        MatrixColAlign::Right => slot_x + (slot_w - bx.width).max(0.0),
                    };
                    let cy = row_baseline - bx.baseline;
                    commands.extend(emit_layout_box_cmds(&bx, cx, cy));
                    r_rects.push(make_rect(cx, cy, bx.width, bx.height));
                }
                MeasuredCell::Ellipsis { kind, .. } => {
                    let slot_rect = make_rect(slot_x, row_top, slot_w, row_h);
                    emit_ellipsis_dots(
                        kind,
                        slot_rect,
                        row_baseline - cell_ctx.axis_height_px(),
                        em,
                        r,
                        col_start,
                        ctx.foreground,
                        &mut ellipsis_dots,
                        &mut commands,
                    );
                    r_rects.push(slot_rect);
                }
                MeasuredCell::Empty { .. } => {
                    r_rects.push(make_rect(slot_x, row_top, slot_w, row_h));
                }
            }
        }
        cell_rects.push(r_rects);
    }

    // Emit outer extensible delimiters at exact body bounds.
    let mut left_delim_rect = None;
    let mut right_delim_rect = None;
    if let Some((lk, rk)) = spec.delimiter.delimiters() {
        let l_asm =
            assemble_vertical_delimiter(lk, left_offset_x, body_y, body_h, ctx.foreground_ref());
        left_delim_rect = Some(make_rect(
            left_offset_x,
            body_y,
            l_asm.width_px,
            l_asm.height_px,
        ));
        commands.extend(emit_delimiter_cmds(&l_asm));

        let rx = body_x + body_w + delim_gap;
        let r_asm = assemble_vertical_delimiter(rk, rx, body_y, body_h, ctx.foreground_ref());
        right_delim_rect = Some(make_rect(rx, body_y, r_asm.width_px, r_asm.height_px));
        commands.extend(emit_delimiter_cmds(&r_asm));
    }

    // Emit `bordermatrix` outer labels aligned with columns and rows.
    let mut top_label_rects = vec![None; num_cols];
    for (c, opt_bx) in top_label_boxes.into_iter().enumerate() {
        if let Some(bx) = opt_bx {
            let x = col_x_offsets[c] + ((col_widths[c] - bx.width) * 0.5).max(0.0);
            let y = (top_band_h - bx.height).max(0.0);
            commands.extend(emit_layout_box_cmds(&bx, x, y));
            top_label_rects[c] = Some(make_rect(x, y, bx.width, bx.height));
        }
    }

    let bottom_y_start = body_y + body_h + label_gap;
    let mut bottom_label_rects = vec![None; num_cols];
    for (c, opt_bx) in bottom_label_boxes.into_iter().enumerate() {
        if let Some(bx) = opt_bx {
            let x = col_x_offsets[c] + ((col_widths[c] - bx.width) * 0.5).max(0.0);
            let y = bottom_y_start;
            commands.extend(emit_layout_box_cmds(&bx, x, y));
            bottom_label_rects[c] = Some(make_rect(x, y, bx.width, bx.height));
        }
    }

    let mut left_label_rects = vec![None; num_rows];
    for (r, opt_bx) in left_label_boxes.into_iter().enumerate() {
        if let Some(bx) = opt_bx {
            let x = (left_band_w - bx.width).max(0.0);
            let row_baseline = row_y_offsets[r] + row_ascents[r];
            let y = row_baseline - bx.baseline;
            commands.extend(emit_layout_box_cmds(&bx, x, y));
            left_label_rects[r] = Some(make_rect(x, y, bx.width, bx.height));
        }
    }

    let right_label_x =
        body_x + body_w + right_delim_w + if right_band_w > 0.0 { label_gap } else { 0.0 };
    let mut right_label_rects = vec![None; num_rows];
    for (r, opt_bx) in right_label_boxes.into_iter().enumerate() {
        if let Some(bx) = opt_bx {
            let row_baseline = row_y_offsets[r] + row_ascents[r];
            let y = row_baseline - bx.baseline;
            commands.extend(emit_layout_box_cmds(&bx, right_label_x, y));
            right_label_rects[r] = Some(make_rect(right_label_x, y, bx.width, bx.height));
        }
    }

    let total_width = body_x
        + body_w
        + right_delim_w
        + if right_band_w > 0.0 {
            label_gap + right_band_w
        } else {
            0.0
        };
    let total_height = body_y
        + body_h
        + if bottom_band_h > 0.0 {
            label_gap + bottom_band_h
        } else {
            0.0
        };
    let math_axis_y = body_y + body_h * 0.5;

    let layer_node = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: crate::paint::BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Equation),
            id: None,
            label: Some("partitioned-matrix".to_string()),
            z_order: 0,
            editor_only: false,
        }),
        children: vec![LayerNode::leaf(commands.clone())],
    };

    SolvedMatrixLayout {
        col_widths,
        col_x_offsets,
        row_heights,
        row_ascents,
        row_descents,
        row_y_offsets,
        body_rect,
        left_delim_rect,
        right_delim_rect,
        vertical_rules,
        horizontal_rules,
        cell_rects,
        top_label_rects,
        bottom_label_rects,
        left_label_rects,
        right_label_rects,
        ellipsis_dots,
        total_width_px: total_width,
        total_height_px: total_height,
        math_axis_y_px: math_axis_y,
        layer_node,
        commands,
    }
}

fn measure_matrix_cell(cell: &MatrixCellContent, ctx: &MathStyleContext, em: f64) -> MeasuredCell {
    match cell {
        MatrixCellContent::Expr(node) => MeasuredCell::Box {
            bx: layout_expr_box(node, ctx),
            span: 1,
            align_override: None,
        },
        MatrixCellContent::Script(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                MeasuredCell::Empty { span: 1 }
            } else {
                let node = if trimmed.contains('\\') {
                    latex_to_ast(trimmed)
                } else {
                    parse_equation(trimmed)
                };
                MeasuredCell::Box {
                    bx: layout_expr_box(&node, ctx),
                    span: 1,
                    align_override: None,
                }
            }
        }
        MatrixCellContent::Ellipsis(kind) => {
            let (span, min_w, min_h) = match *kind {
                MatrixEllipsisKind::Hdots => (1, em * 1.15, em * 0.9),
                MatrixEllipsisKind::Vdots => (1, em * 0.45, em * 1.25),
                MatrixEllipsisKind::Ddots | MatrixEllipsisKind::Iddots => (1, em * 1.15, em * 1.20),
                MatrixEllipsisKind::HdotsFor { cols } => {
                    let c = cols.max(1);
                    (c, em * (0.9 * (c as f64)), em * 0.9)
                }
            };
            MeasuredCell::Ellipsis {
                kind: *kind,
                span,
                min_w,
                min_h,
            }
        }
        MatrixCellContent::Empty => MeasuredCell::Empty { span: 1 },
        MatrixCellContent::MultiColumn {
            span,
            align,
            content,
        } => {
            let mut inner = measure_matrix_cell(content, ctx, em);
            let s = (*span).max(1);
            match &mut inner {
                MeasuredCell::Box {
                    span: sp,
                    align_override,
                    ..
                } => {
                    *sp = s;
                    *align_override = Some(*align);
                }
                MeasuredCell::Ellipsis { span: sp, .. } | MeasuredCell::Empty { span: sp } => {
                    *sp = s;
                }
            }
            inner
        }
    }
}

fn rule_thickness_for(style: PartitionRuleStyle, rule_w: f64, double_sep: f64) -> f64 {
    match style {
        PartitionRuleStyle::None => 0.0,
        PartitionRuleStyle::Double => rule_w * 2.0 + double_sep,
        PartitionRuleStyle::Solid | PartitionRuleStyle::Dashed | PartitionRuleStyle::Dotted => {
            rule_w
        }
    }
}

fn col_boundary_gap(
    style: PartitionRuleStyle,
    col_gap: f64,
    rule_pad: f64,
    rule_w: f64,
    double_sep: f64,
) -> f64 {
    if style.is_visible() {
        let half_gap = (col_gap * 0.5).max(rule_pad);
        half_gap * 2.0 + rule_thickness_for(style, rule_w, double_sep)
    } else {
        col_gap
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_partition_rule(
    is_vertical: bool,
    boundary_index: usize,
    style: PartitionRuleStyle,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    rule_w: f64,
    double_sep: f64,
    dash_on: f64,
    dash_off: f64,
    color: crate::paint::PaintColor,
    out: &mut Vec<PaintCommand>,
) -> PartitionRuleGeometry {
    let sw = sanitize_dim(rule_w).max(0.6);
    match style {
        PartitionRuleStyle::None => PartitionRuleGeometry {
            is_vertical,
            boundary_index,
            style,
            x1,
            y1,
            x2,
            y2,
            stroke_width_px: 0.0,
            secondary_line: None,
        },
        PartitionRuleStyle::Solid => {
            out.push(stroke_line_cmd(
                x1,
                y1,
                x2,
                y2,
                StrokeStyle::solid(sw),
                color,
                BorderLineStyle::Solid,
            ));
            PartitionRuleGeometry {
                is_vertical,
                boundary_index,
                style,
                x1,
                y1,
                x2,
                y2,
                stroke_width_px: sw,
                secondary_line: None,
            }
        }
        PartitionRuleStyle::Dashed => {
            let on = sanitize_dim(dash_on).max(2.0);
            let off = sanitize_dim(dash_off).max(1.5);
            out.push(stroke_line_cmd(
                x1,
                y1,
                x2,
                y2,
                StrokeStyle::dashed(sw, vec![on, off]),
                color,
                BorderLineStyle::Dash,
            ));
            PartitionRuleGeometry {
                is_vertical,
                boundary_index,
                style,
                x1,
                y1,
                x2,
                y2,
                stroke_width_px: sw,
                secondary_line: None,
            }
        }
        PartitionRuleStyle::Dotted => {
            let dot_st = StrokeStyle {
                width: sw,
                dash_array: vec![sw.max(1.0), (sw * 2.2).max(2.0)],
                dash_offset: 0.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            };
            out.push(stroke_line_cmd(
                x1,
                y1,
                x2,
                y2,
                dot_st,
                color,
                BorderLineStyle::Dot,
            ));
            PartitionRuleGeometry {
                is_vertical,
                boundary_index,
                style,
                x1,
                y1,
                x2,
                y2,
                stroke_width_px: sw,
                secondary_line: None,
            }
        }
        PartitionRuleStyle::Double => {
            let half = (double_sep + sw) * 0.5;
            let (ax1, ay1, ax2, ay2, bx1, by1, bx2, by2) = if is_vertical {
                (x1 - half, y1, x2 - half, y2, x1 + half, y1, x2 + half, y2)
            } else {
                (x1, y1 - half, x2, y2 - half, x1, y1 + half, x2, y2 + half)
            };
            out.push(stroke_line_cmd(
                ax1,
                ay1,
                ax2,
                ay2,
                StrokeStyle::solid(sw),
                color,
                BorderLineStyle::Solid,
            ));
            out.push(stroke_line_cmd(
                bx1,
                by1,
                bx2,
                by2,
                StrokeStyle::solid(sw),
                color,
                BorderLineStyle::Solid,
            ));
            PartitionRuleGeometry {
                is_vertical,
                boundary_index,
                style,
                x1: ax1,
                y1: ay1,
                x2: ax2,
                y2: ay2,
                stroke_width_px: sw,
                secondary_line: Some((bx1, by1, bx2, by2)),
            }
        }
    }
}

/// Emit crisp geometric vector circles for `\cdots`, `\vdots`, `\ddots`, `\iddots`, and `\hdotsfor`.
#[allow(clippy::too_many_arguments)]
fn emit_ellipsis_dots(
    kind: MatrixEllipsisKind,
    slot: RectPx,
    axis_y: f64,
    em: f64,
    row: usize,
    col: usize,
    color: crate::paint::PaintColor,
    dots_out: &mut Vec<EllipsisDot>,
    cmds_out: &mut Vec<PaintCommand>,
) {
    let r = (em * 0.068).clamp(0.85, 2.4);
    let mid_x = slot.x + slot.width * 0.5;
    let lo_y = slot.y + r;
    let hi_y = (slot.y + slot.height - r).max(lo_y);
    let mid_y = axis_y.clamp(lo_y, hi_y);
    let min_step = r * 2.5;
    let max_dx = (slot.width * 0.32).max(min_step);
    let max_dy = (slot.height * 0.32).max(min_step);
    let max_diag_dy = (slot.height * 0.30).max(min_step);

    let positions: Vec<(f64, f64)> = match kind {
        MatrixEllipsisKind::Hdots => {
            let dx = (em * 0.34).clamp(min_step, max_dx);
            vec![(mid_x - dx, mid_y), (mid_x, mid_y), (mid_x + dx, mid_y)]
        }
        MatrixEllipsisKind::Vdots => {
            let dy = (em * 0.34).clamp(min_step, max_dy);
            vec![(mid_x, mid_y - dy), (mid_x, mid_y), (mid_x, mid_y + dy)]
        }
        MatrixEllipsisKind::Ddots => {
            // Descending main diagonal: top-left -> center -> bottom-right.
            let dx = (em * 0.32).clamp(min_step, max_dx);
            let dy = (em * 0.30).clamp(min_step, max_diag_dy);
            vec![
                (mid_x - dx, mid_y - dy),
                (mid_x, mid_y),
                (mid_x + dx, mid_y + dy),
            ]
        }
        MatrixEllipsisKind::Iddots => {
            // Ascending anti-diagonal: bottom-left -> center -> top-right.
            let dx = (em * 0.32).clamp(min_step, max_dx);
            let dy = (em * 0.30).clamp(min_step, max_diag_dy);
            vec![
                (mid_x - dx, mid_y + dy),
                (mid_x, mid_y),
                (mid_x + dx, mid_y - dy),
            ]
        }
        MatrixEllipsisKind::HdotsFor { .. } => {
            let pad = (em * 0.25).max(r * 2.0);
            let span_w = (slot.width - 2.0 * pad).max(r * 6.0);
            let spacing = (em * 0.42).max(r * 3.2);
            let count = ((span_w / spacing).floor() as usize + 1).clamp(3, 24);
            let step = span_w / ((count - 1) as f64);
            let start_x = mid_x - span_w * 0.5;
            (0..count)
                .map(|i| (start_x + (i as f64) * step, mid_y))
                .collect()
        }
    };

    for (cx, cy) in positions {
        dots_out.push(EllipsisDot {
            cx,
            cy,
            radius: r,
            kind,
            row,
            col,
        });
        cmds_out.push(draw_circle_cmd(cx, cy, r, color));
    }
}

// ---------------------------------------------------------------------------
// LaTeX Matrix / Array / Bordermatrix Parser
// ---------------------------------------------------------------------------

/// Parse a LaTeX matrix/array environment (`\begin{array}{...}`, `pmatrix`, `bmatrix`,
/// `Bmatrix`, `vmatrix`, `Vmatrix`, `smallmatrix`, or `\bordermatrix{...}`) into a
/// [`PartitionedMatrixSpec`].
pub fn parse_latex_matrix_env(input: &str) -> Option<PartitionedMatrixSpec> {
    let trimmed = input.trim();
    if let Some(after) = trimmed.strip_prefix("\\bordermatrix") {
        return parse_bordermatrix(after.trim_start());
    }

    let rest = trimmed.strip_prefix("\\begin{")?;
    let close = rest.find('}')?;
    let env_name = rest[..close].trim();
    let after_header = &rest[close + 1..];

    let (delimiter, small_matrix, col_spec_str, body_start) = match env_name {
        "array" => {
            let (spec_str, rem) = take_braced_arg(after_header.trim_start())?;
            (MatrixDelimiterStyle::None, false, Some(spec_str), rem)
        }
        "pmatrix" | "pmatrix*" => {
            let (spec_str, rem) = parse_optional_bracket_arg(after_header.trim_start());
            (MatrixDelimiterStyle::Paren, false, spec_str, rem)
        }
        "bmatrix" | "bmatrix*" => {
            let (spec_str, rem) = parse_optional_bracket_arg(after_header.trim_start());
            (MatrixDelimiterStyle::Bracket, false, spec_str, rem)
        }
        "Bmatrix" | "Bmatrix*" => {
            let (spec_str, rem) = parse_optional_bracket_arg(after_header.trim_start());
            (MatrixDelimiterStyle::Brace, false, spec_str, rem)
        }
        "vmatrix" | "vmatrix*" => {
            let (spec_str, rem) = parse_optional_bracket_arg(after_header.trim_start());
            (MatrixDelimiterStyle::Vert, false, spec_str, rem)
        }
        "Vmatrix" | "Vmatrix*" => {
            let (spec_str, rem) = parse_optional_bracket_arg(after_header.trim_start());
            (MatrixDelimiterStyle::DoubleVert, false, spec_str, rem)
        }
        "smallmatrix" => (MatrixDelimiterStyle::Paren, true, None, after_header),
        "matrix" => (MatrixDelimiterStyle::None, false, None, after_header),
        _ => return None,
    };

    let end_marker = format!("\\end{{{env_name}}}");
    let end_idx = body_start.rfind(&end_marker)?;
    let body = body_start[..end_idx].trim();

    let raw_rows = split_top_level_rows_latex(body);
    let mut rows = Vec::new();
    let mut h_rules: Vec<(usize, PartitionRuleStyle)> = Vec::new();

    for (raw_row, _) in raw_rows {
        let mut s = raw_row.trim();
        while let Some((style, next_s)) = strip_leading_hrule(s) {
            let boundary = rows.len();
            if let Some(existing) = h_rules.iter_mut().find(|(b, _)| *b == boundary) {
                if existing.1 == PartitionRuleStyle::Solid && style == PartitionRuleStyle::Solid {
                    existing.1 = PartitionRuleStyle::Double;
                } else {
                    existing.1 = style;
                }
            } else {
                h_rules.push((boundary, style));
            }
            s = next_s.trim_start();
        }
        if s.is_empty() {
            continue;
        }
        let cells: Vec<MatrixCellContent> = split_top_level_delim(s, '&')
            .into_iter()
            .map(|c| parse_matrix_cell_token(&c))
            .collect();
        rows.push(cells);
    }

    let mut spec = PartitionedMatrixSpec::new(rows, delimiter).with_small_matrix(small_matrix);
    if let Some(cs) = col_spec_str {
        spec = spec.with_col_spec(&cs);
    }
    for (boundary, style) in h_rules {
        spec = spec.with_h_rule(boundary, style);
    }
    Some(spec)
}

fn parse_bordermatrix(after_macro: &str) -> Option<PartitionedMatrixSpec> {
    let (body, _) = take_braced_arg(after_macro)?;
    let raw_rows: Vec<String> = if body.contains("\\cr") {
        body.split("\\cr").map(str::to_string).collect()
    } else {
        split_top_level_rows_latex(&body)
            .into_iter()
            .map(|(r, _)| r)
            .collect()
    };

    let mut parsed_rows: Vec<Vec<String>> = Vec::new();
    for raw in raw_rows {
        let rt = raw.trim();
        if rt.is_empty() {
            continue;
        }
        parsed_rows.push(split_top_level_delim(rt, '&'));
    }
    if parsed_rows.len() < 2 {
        return None;
    }

    // Row 0 contains [corner_empty, col_label_0, col_label_1, ...]
    let top_labels: Vec<Option<EqNode>> = parsed_rows[0]
        .iter()
        .skip(1)
        .map(|s| {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(latex_to_ast(t))
            }
        })
        .collect();

    let mut left_labels = Vec::with_capacity(parsed_rows.len() - 1);
    let mut matrix_rows = Vec::with_capacity(parsed_rows.len() - 1);
    for row in parsed_rows.iter().skip(1) {
        let lbl = row.first().map(|s| s.trim()).unwrap_or("");
        left_labels.push(if lbl.is_empty() {
            None
        } else {
            Some(latex_to_ast(lbl))
        });
        let cells: Vec<MatrixCellContent> = row
            .iter()
            .skip(1)
            .map(|c| parse_matrix_cell_token(c))
            .collect();
        matrix_rows.push(cells);
    }

    let labels = BorderLabels {
        top: top_labels,
        bottom: Vec::new(),
        left: left_labels,
        right: Vec::new(),
    };
    Some(
        PartitionedMatrixSpec::new(matrix_rows, MatrixDelimiterStyle::Paren)
            .with_border_labels(labels),
    )
}

fn parse_optional_bracket_arg(s: &str) -> (Option<String>, &str) {
    if let Some(after) = s.strip_prefix('[')
        && let Some(end) = after.find(']')
    {
        return (Some(after[..end].to_string()), &after[end + 1..]);
    }
    (None, s)
}

fn strip_leading_hrule(s: &str) -> Option<(PartitionRuleStyle, &str)> {
    if let Some(rest) = s.strip_prefix("\\hline") {
        Some((PartitionRuleStyle::Solid, rest))
    } else if let Some(rest) = s.strip_prefix("\\hdashline") {
        Some((PartitionRuleStyle::Dashed, rest))
    } else if let Some(rest) = s.strip_prefix("\\hdottedline") {
        Some((PartitionRuleStyle::Dotted, rest))
    } else {
        None
    }
}

fn parse_matrix_cell_token(raw: &str) -> MatrixCellContent {
    let t = raw.trim();
    if let Some(after) = t.strip_prefix("\\multicolumn")
        && let Some((span_str, rem1)) = take_braced_arg(after.trim_start())
        && let Some((align_str, rem2)) = take_braced_arg(rem1.trim_start())
        && let Some((content_str, _)) = take_braced_arg(rem2.trim_start())
    {
        let span = span_str.trim().parse::<usize>().unwrap_or(1).max(1);
        let align = match align_str
            .trim()
            .chars()
            .find(|c| matches!(c, 'l' | 'c' | 'r'))
        {
            Some('l') => MatrixColAlign::Left,
            Some('r') => MatrixColAlign::Right,
            _ => MatrixColAlign::Center,
        };
        return MatrixCellContent::multicolumn(
            span,
            align,
            MatrixCellContent::script(&content_str),
        );
    }
    MatrixCellContent::script(t)
}
