//! Multi-line equation auto-breaking at top-level relation/binary operators
//! and automatic equation numbering (`(1)`, `(2.1)`) with flush-right/left alignment
//! and overflow drop-down placement.
//!
//! Pure, deterministic, 100% WASM-safe Rust with zero `unsafe` and zero `std::time`.

use crate::paint::PaintOp;
use crate::renderer::equation::render::offset_ops;
use crate::renderer::equation::visual_pro::tex_boxes::{
    MathAtomClass, MathStyle, atom_spacing, classify_eq_node, layout_node_tex, resolve_atom_classes,
};
use crate::renderer::equation::{EqFontStyle, EqLayoutBox, EqNode, parse_equation};
use crate::units::ColorRef;

const TAG_FONT_FAMILY: &str = "'STIX Two Math', 'Cambria Math', 'Noto Serif KR', serif";

/// Placement convention for the operator at which a long equation breaks across lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BreakOperatorPlacement {
    /// AMS / TeX standard: operator starts the continuation line (`a + b` / `= c + d`).
    #[default]
    StartOfNextLine,
    /// Operator stays at the end of the preceding line (`a + b +` / `c + d`).
    EndOfPrevLine,
    /// Korean / Russian textbook style: operator is repeated at end of previous and start of next line.
    RepeatOnBoth,
}

/// Configuration for automatic multi-line equation breaking.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineBreakConfig {
    /// Maximum allowed width per line in pixels (page column width).
    pub max_width_px: f64,
    /// Base font size in pixels.
    pub font_size_px: f64,
    /// Vertical gap between broken lines in pixels.
    pub line_gap_px: f64,
    /// Default continuation indent in pixels when no alignment relation is found.
    pub continuation_indent_px: f64,
    /// When `true`, align continuation lines past the first top-level relation (`=`) on line 0.
    pub align_to_first_relation: bool,
    /// Where to place the breaking operator.
    pub op_placement: BreakOperatorPlacement,
    /// Foreground color.
    pub color: ColorRef,
}

impl LineBreakConfig {
    /// Construct a standard configuration for the given column width and font size.
    pub fn new(max_width_px: f64, font_size_px: f64, color: ColorRef) -> Self {
        let sz = font_size_px.max(6.0);
        Self {
            max_width_px: max_width_px.max(40.0),
            font_size_px: sz,
            line_gap_px: sz * 0.45,
            continuation_indent_px: sz * 2.0,
            align_to_first_relation: true,
            op_placement: BreakOperatorPlacement::StartOfNextLine,
            color,
        }
    }
}

/// One laid-out line of an automatically broken equation.
#[derive(Debug, Clone)]
pub struct BrokenEquationLine {
    /// AST nodes belonging to this visual line.
    pub nodes: Vec<EqNode>,
    /// Laid-out box for this line's content.
    pub layout: EqLayoutBox,
    /// Horizontal continuation indent in pixels (`0.0` for the first line).
    pub indent_px: f64,
    /// Vertical top offset of this line inside the combined equation box.
    pub y_offset_px: f64,
    /// Operator symbol at which the break before this line occurred, if any.
    pub break_operator: Option<String>,
}

/// Complete multi-line auto-broken equation layout.
#[derive(Debug, Clone)]
pub struct BrokenEquationLayout {
    pub lines: Vec<BrokenEquationLine>,
    pub total_width_px: f64,
    pub total_height_px: f64,
    pub first_baseline_px: f64,
    pub did_wrap: bool,
    pub ops: Vec<PaintOp>,
}

/// Horizontal placement side for automatic equation numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EqNumberSide {
    /// Standard flush-right numbering (`reqno`).
    #[default]
    Right,
    /// Flush-left numbering (`leqno`).
    Left,
}

/// Numbering format for [`EqNumberCounter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqNumberStyle {
    /// Simple sequential numbering: `(1)`, `(2)`, ...
    Simple,
    /// Section-prefixed numbering: `(2.1)`, `(2.2)`, ...
    Sectioned { section: u32 },
    /// Chapter-and-section numbering: `(2.1.1)`, `(2.1.2)`, ...
    ChapterSection { chapter: u32, section: u32 },
}

/// Stateful automatic equation number counter generating `(1)`, `(2.1)`, `(2.1.3)` tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EqNumberCounter {
    style: EqNumberStyle,
    current: u32,
}

impl Default for EqNumberCounter {
    fn default() -> Self {
        Self::new()
    }
}

impl EqNumberCounter {
    /// Create a simple sequential counter starting before `(1)`.
    pub const fn new() -> Self {
        Self {
            style: EqNumberStyle::Simple,
            current: 0,
        }
    }

    /// Create a section-scoped counter starting before `(<section>.1)`.
    pub const fn with_section(section: u32) -> Self {
        Self {
            style: EqNumberStyle::Sectioned { section },
            current: 0,
        }
    }

    /// Create a chapter+section counter starting before `(<chapter>.<section>.1)`.
    pub const fn with_chapter_section(chapter: u32, section: u32) -> Self {
        Self {
            style: EqNumberStyle::ChapterSection { chapter, section },
            current: 0,
        }
    }

    /// Advance to a new section and reset the equation index to `0`.
    pub fn reset_section(&mut self, section: u32) {
        self.style = match self.style {
            EqNumberStyle::ChapterSection { chapter, .. } => {
                EqNumberStyle::ChapterSection { chapter, section }
            }
            _ => EqNumberStyle::Sectioned { section },
        };
        self.current = 0;
    }

    /// Increment and return the next formatted tag string (e.g. `"(1)"` or `"(2.1)"`).
    pub fn next_tag(&mut self) -> String {
        self.current = self.current.saturating_add(1);
        self.format_number(self.current)
    }

    /// Return the current equation index without incrementing.
    #[inline]
    pub const fn current_index(&self) -> u32 {
        self.current
    }

    fn format_number(&self, n: u32) -> String {
        match self.style {
            EqNumberStyle::Simple => format!("({n})"),
            EqNumberStyle::Sectioned { section } => format!("({section}.{n})"),
            EqNumberStyle::ChapterSection { chapter, section } => {
                format!("({chapter}.{section}.{n})")
            }
        }
    }
}

/// Configuration for numbered display equation layout with auto-break and tag overflow drop-down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NumberedEquationConfig {
    /// Total available column width in pixels.
    pub column_width_px: f64,
    /// Base math font size in pixels.
    pub font_size_px: f64,
    /// Flush-right (`Right`) or flush-left (`Left`) tag placement.
    pub side: EqNumberSide,
    /// Minimum horizontal clearance between equation content and tag before overflow drop-down.
    pub min_gap_px: f64,
    /// Vertical gap between wrapped lines (and before a dropped tag).
    pub line_gap_px: f64,
    /// Continuation indent for wrapped lines.
    pub continuation_indent_px: f64,
    /// Align continuation lines to the first top-level relation when present.
    pub align_to_first_relation: bool,
    /// Breaking operator placement mode.
    pub op_placement: BreakOperatorPlacement,
    /// Foreground color.
    pub color: ColorRef,
}

impl NumberedEquationConfig {
    /// Create a default flush-right numbered equation configuration.
    pub fn new(column_width_px: f64, font_size_px: f64, color: ColorRef) -> Self {
        let sz = font_size_px.max(6.0);
        Self {
            column_width_px: column_width_px.max(50.0),
            font_size_px: sz,
            side: EqNumberSide::Right,
            min_gap_px: sz * 0.9,
            line_gap_px: sz * 0.45,
            continuation_indent_px: sz * 2.0,
            align_to_first_relation: true,
            op_placement: BreakOperatorPlacement::StartOfNextLine,
            color,
        }
    }
}

/// Result of laying out a numbered display equation inside a column.
#[derive(Debug, Clone)]
pub struct NumberedEquationLayout {
    /// Formatted tag text (e.g. `"(1)"`, `"(2.1)"`).
    pub tag: String,
    /// Horizontal placement of the tag within `[0, column_width_px]`.
    pub tag_x: f64,
    /// Baseline vertical placement of the tag inside `equation_box`.
    pub tag_baseline_y: f64,
    /// `true` if the equation + tag would collide in the column, causing the tag to drop
    /// cleanly onto its own line below the equation.
    pub tag_dropped_below: bool,
    /// Underlying broken-line decomposition.
    pub broken: BrokenEquationLayout,
    /// Final full-column layout box containing both equation ops and tag `TextRun`.
    pub equation_box: EqLayoutBox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BreakCandidate {
    /// Token index in the top-level row where this operator sits.
    index: usize,
    /// Lower tier = stronger preference (1 = relation `=`, 2 = `+`/`-`, 3 = `×`/`·`).
    priority: u8,
}

fn operator_symbol(node: &EqNode) -> Option<String> {
    match node {
        EqNode::Symbol(s) => Some(s.clone()),
        EqNode::Rel { op, .. } => operator_symbol(op),
        EqNode::ExtArrow { .. } => Some("→".to_string()),
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. } => operator_symbol(body),
        _ => None,
    }
}

fn break_priority(node: &EqNode, resolved_class: MathAtomClass) -> Option<u8> {
    match resolved_class {
        MathAtomClass::Rel => Some(1),
        MathAtomClass::Bin => {
            let sym = operator_symbol(node);
            match sym.as_deref() {
                Some("+" | "-" | "−" | "±" | "∓") => Some(2),
                _ => Some(3),
            }
        }
        _ => None,
    }
}

fn find_top_level_break_candidates(items: &[EqNode]) -> Vec<BreakCandidate> {
    let raw_classes: Vec<MathAtomClass> = items.iter().map(classify_eq_node).collect();
    let classes = resolve_atom_classes(&raw_classes);

    let mut depth: usize = 0;
    let mut candidates = Vec::new();
    for (i, (node, &cls)) in items.iter().zip(classes.iter()).enumerate() {
        match cls {
            MathAtomClass::Open => {
                depth += 1;
                continue;
            }
            MathAtomClass::Close => {
                depth = depth.saturating_sub(1);
                continue;
            }
            _ => {}
        }
        // Only split at depth 0 and never at index 0 (nothing precedes it)
        if depth == 0
            && i > 0
            && let Some(priority) = break_priority(node, cls)
        {
            candidates.push(BreakCandidate { index: i, priority });
        }
    }
    candidates
}

/// Measure width of a contiguous slice of top-level items using TeX display atom spacing.
fn measure_slice_width(
    items: &[EqNode],
    item_widths: &[f64],
    resolved_classes: &[MathAtomClass],
    start: usize,
    end: usize,
    font_size_px: f64,
) -> f64 {
    if start >= end || end > items.len() {
        return 0.0;
    }
    let mut w = 0.0;
    for i in start..end {
        if i > start {
            w += atom_spacing(resolved_classes[i - 1], resolved_classes[i])
                .resolve_px(MathStyle::Display, font_size_px);
        }
        w += item_widths[i];
    }
    w
}

/// Break a Hancom equation script string across multiple lines to fit `config.max_width_px`.
pub fn break_equation_script(script: &str, config: &LineBreakConfig) -> BrokenEquationLayout {
    let ast = parse_equation(script);
    break_equation_lines(&ast, config)
}

/// Break an [`EqNode`] across multiple lines at top-level relation/binary operators within
/// `config.max_width_px`, applying continuation indentation and TeX math-axis layout.
pub fn break_equation_lines(node: &EqNode, config: &LineBreakConfig) -> BrokenEquationLayout {
    let full_box = layout_node_tex(
        node,
        config.font_size_px,
        MathStyle::Display,
        config.color,
        EqFontStyle::Default,
    );

    let items = match node {
        EqNode::Row(children) if children.len() >= 3 => children.as_slice(),
        _ => {
            return single_line_broken(vec![node.clone()], full_box);
        }
    };

    if full_box.width <= config.max_width_px {
        return single_line_broken(items.to_vec(), full_box);
    }

    let candidates = find_top_level_break_candidates(items);
    if candidates.is_empty() {
        return single_line_broken(items.to_vec(), full_box);
    }

    let raw_classes: Vec<MathAtomClass> = items.iter().map(classify_eq_node).collect();
    let resolved_classes = resolve_atom_classes(&raw_classes);
    let item_widths: Vec<f64> = items
        .iter()
        .map(|it| {
            layout_node_tex(
                it,
                config.font_size_px,
                MathStyle::Display,
                config.color,
                EqFontStyle::Default,
            )
            .width
        })
        .collect();

    // Optional alignment indent anchored near the first top-level relation operator on line 0
    let first_rel_indent = if config.align_to_first_relation {
        candidates.iter().find(|c| c.priority == 1).map(|rel| {
            let prefix_w = measure_slice_width(
                items,
                &item_widths,
                &resolved_classes,
                0,
                rel.index,
                config.font_size_px,
            );
            prefix_w.clamp(
                config.continuation_indent_px * 0.5,
                config.max_width_px * 0.35,
            )
        })
    } else {
        None
    };
    let cont_indent = first_rel_indent
        .unwrap_or(config.continuation_indent_px)
        .min((config.max_width_px * 0.4).max(0.0));

    // Partition `items` into line slices `(nodes, break_op_label)`
    let mut raw_lines: Vec<(Vec<EqNode>, Option<String>)> = Vec::new();
    let mut cur_start = 0usize;
    let mut pending_break_op: Option<String> = None;

    while cur_start < items.len() {
        let indent = if raw_lines.is_empty() {
            0.0
        } else {
            cont_indent
        };
        let avail = (config.max_width_px - indent).max(config.font_size_px * 2.0);
        let rem_w = measure_slice_width(
            items,
            &item_widths,
            &resolved_classes,
            cur_start,
            items.len(),
            config.font_size_px,
        );
        if rem_w <= avail {
            raw_lines.push((items[cur_start..].to_vec(), pending_break_op.take()));
            break;
        }

        // Find candidates strictly after `cur_start`
        let eligible: Vec<BreakCandidate> = candidates
            .iter()
            .copied()
            .filter(|c| c.index > cur_start)
            .collect();
        if eligible.is_empty() {
            raw_lines.push((items[cur_start..].to_vec(), pending_break_op.take()));
            break;
        }

        // Evaluate which candidates fit within `avail`, preferring best priority tier then rightmost
        let mut best_fit: Option<BreakCandidate> = None;
        for cand in &eligible {
            let end_idx = match config.op_placement {
                BreakOperatorPlacement::StartOfNextLine => cand.index,
                BreakOperatorPlacement::EndOfPrevLine | BreakOperatorPlacement::RepeatOnBoth => {
                    (cand.index + 1).min(items.len())
                }
            };
            let slice_w = measure_slice_width(
                items,
                &item_widths,
                &resolved_classes,
                cur_start,
                end_idx,
                config.font_size_px,
            );
            if slice_w <= avail {
                let replace = match best_fit {
                    None => true,
                    Some(prev) => {
                        cand.priority < prev.priority
                            || (cand.priority == prev.priority && cand.index > prev.index)
                    }
                };
                if replace {
                    best_fit = Some(*cand);
                }
            }
        }

        // Fallback: if even the first candidate overflows, break at the earliest candidate to avoid stalls
        let chosen = best_fit.unwrap_or(eligible[0]);
        let op_label = operator_symbol(&items[chosen.index]);

        match config.op_placement {
            BreakOperatorPlacement::StartOfNextLine => {
                raw_lines.push((
                    items[cur_start..chosen.index].to_vec(),
                    pending_break_op.take(),
                ));
                pending_break_op = op_label;
                cur_start = chosen.index;
            }
            BreakOperatorPlacement::EndOfPrevLine => {
                let split_end = (chosen.index + 1).min(items.len());
                raw_lines.push((
                    items[cur_start..split_end].to_vec(),
                    pending_break_op.take(),
                ));
                pending_break_op = op_label;
                cur_start = split_end;
            }
            BreakOperatorPlacement::RepeatOnBoth => {
                let split_end = (chosen.index + 1).min(items.len());
                raw_lines.push((
                    items[cur_start..split_end].to_vec(),
                    pending_break_op.take(),
                ));
                pending_break_op = op_label;
                cur_start = chosen.index;
            }
        }
    }

    // Lay out each visual line and stack vertically
    let mut lines = Vec::with_capacity(raw_lines.len());
    let mut ops = Vec::new();
    let mut y = 0.0;
    let mut max_w = 0.0_f64;
    let mut first_baseline = 0.0;

    for (line_idx, (line_nodes, break_op)) in raw_lines.into_iter().enumerate() {
        let indent = if line_idx == 0 { 0.0 } else { cont_indent };
        let row_node = if line_nodes.len() == 1 {
            line_nodes[0].clone()
        } else {
            EqNode::Row(line_nodes.clone())
        };
        let layout = layout_node_tex(
            &row_node,
            config.font_size_px,
            MathStyle::Display,
            config.color,
            EqFontStyle::Default,
        );
        if line_idx == 0 {
            first_baseline = layout.baseline;
        }
        offset_ops(&mut ops, &layout.ops, indent, y);
        max_w = max_w.max(indent + layout.width);
        let h = layout.height;
        lines.push(BrokenEquationLine {
            nodes: line_nodes,
            layout,
            indent_px: indent,
            y_offset_px: y,
            break_operator: break_op,
        });
        y += h + config.line_gap_px;
    }

    let total_height = if lines.is_empty() {
        0.0
    } else {
        (y - config.line_gap_px).max(0.0)
    };
    let did_wrap = lines.len() > 1;

    BrokenEquationLayout {
        lines,
        total_width_px: max_w,
        total_height_px: total_height,
        first_baseline_px: first_baseline,
        did_wrap,
        ops,
    }
}

fn single_line_broken(nodes: Vec<EqNode>, bx: EqLayoutBox) -> BrokenEquationLayout {
    let w = bx.width;
    let h = bx.height;
    let base = bx.baseline;
    let ops = bx.ops.clone();
    BrokenEquationLayout {
        lines: vec![BrokenEquationLine {
            nodes,
            layout: bx,
            indent_px: 0.0,
            y_offset_px: 0.0,
            break_operator: None,
        }],
        total_width_px: w,
        total_height_px: h,
        first_baseline_px: base,
        did_wrap: false,
        ops,
    }
}

/// Lay out a Hancom equation script with an equation tag (e.g. `"(1)"` or `"(2.1)"`),
/// auto-breaking long rows within the column and automatically dropping the tag to a
/// dedicated line below whenever the equation and tag would collide.
pub fn layout_numbered_equation(
    script: &str,
    tag: &str,
    config: &NumberedEquationConfig,
) -> NumberedEquationLayout {
    let ast = parse_equation(script);
    layout_numbered_equation_node(&ast, tag, config)
}

/// Lay out an [`EqNode`] with an automatic equation tag, flush-right or flush-left,
/// with overflow drop-down detection.
pub fn layout_numbered_equation_node(
    node: &EqNode,
    tag: &str,
    config: &NumberedEquationConfig,
) -> NumberedEquationLayout {
    let tag_width = (tag.chars().count().max(1) as f64 * config.font_size_px * 0.56 + 2.0).max(8.0);
    let tag_ascent = config.font_size_px * 0.88;
    let tag_height = config.font_size_px * 1.16;

    // Reserve room for inline tag when auto-breaking breakable equations
    let inline_eq_budget =
        (config.column_width_px - tag_width - config.min_gap_px).max(config.font_size_px * 3.0);

    let break_cfg = LineBreakConfig {
        max_width_px: inline_eq_budget,
        font_size_px: config.font_size_px,
        line_gap_px: config.line_gap_px,
        continuation_indent_px: config.continuation_indent_px,
        align_to_first_relation: config.align_to_first_relation,
        op_placement: config.op_placement,
        color: config.color,
    };
    let broken = break_equation_lines(node, &break_cfg);

    let col_w = config.column_width_px;
    let eq_w = broken.total_width_px;
    let eq_h = broken.total_height_px;

    let tag_x = match config.side {
        EqNumberSide::Right => (col_w - tag_width).max(0.0),
        EqNumberSide::Left => 0.0,
    };

    // Determine horizontal equation placement and whether the tag overflows inline space
    let tag_dropped_below = eq_w + tag_width + config.min_gap_px > col_w;
    let eq_x = if tag_dropped_below {
        ((col_w - eq_w) * 0.5).max(0.0)
    } else {
        let centered_x = (col_w - eq_w) * 0.5;
        match config.side {
            EqNumberSide::Right => {
                let max_eq_x = (tag_x - config.min_gap_px - eq_w).max(0.0);
                centered_x.min(max_eq_x).max(0.0)
            }
            EqNumberSide::Left => {
                let min_eq_x = tag_width + config.min_gap_px;
                centered_x.max(min_eq_x).min((col_w - eq_w).max(min_eq_x))
            }
        }
    };

    let mut ops = Vec::with_capacity(broken.ops.len() + 1);
    offset_ops(&mut ops, &broken.ops, eq_x, 0.0);

    let (tag_baseline_y, total_height) = if tag_dropped_below {
        let drop_y = eq_h + config.line_gap_px;
        (drop_y + tag_ascent, drop_y + tag_height)
    } else {
        // Vertically center the tag baseline on the equation block (or align to last line for multi-line)
        let anchor_baseline = if let Some(last) = broken.lines.last() {
            if broken.lines.len() > 1 {
                last.y_offset_px + last.layout.baseline
            } else {
                broken.first_baseline_px
            }
        } else {
            tag_ascent
        };
        (anchor_baseline, eq_h.max(tag_height))
    };

    if !tag.is_empty() {
        ops.push(PaintOp::TextRun {
            x: tag_x,
            y: tag_baseline_y,
            text: tag.to_string(),
            font_family: TAG_FONT_FAMILY.to_string(),
            font_size_px: config.font_size_px,
            bold: false,
            italic: false,
            underline: false,
            strikeout: false,
            color: config.color,
            width_px: tag_width,
        });
    }

    let equation_box = EqLayoutBox {
        width: col_w.max(eq_x + eq_w),
        height: total_height,
        baseline: broken.first_baseline_px,
        ops,
    };

    NumberedEquationLayout {
        tag: tag.to_string(),
        tag_x,
        tag_baseline_y,
        tag_dropped_below,
        broken,
        equation_box,
    }
}
