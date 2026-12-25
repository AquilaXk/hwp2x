//! Commutative diagram & labeled arrow layout engine.
//!
//! Lays out 2D grids of mathematical object nodes connected by arbitrary cardinal,
//! diagonal, multi-hop, parallel-shifted, and curved Bezier morphism arrows
//! (`\rightarrow`, `\hookrightarrow`, `\twoheadrightarrow`, `\dashrightarrow`,
//! `\Rightarrow`, `\rightsquigarrow`, `\mapsto`, `=`), with:
//! - Exact ray-box clipping against source/target node rectangles
//! - Exact 2D polyline crossing detection between arrows
//! - Z-ordered whiteout masks (`crossing over`) breaking under-arrows cleanly
//! - Precision tangent-aligned arrowheads, double-heads, hooks, bars, and tails
//! - Collision-free above/below/left/right/center auto-placed script labels
//!
//! Pure Rust (Edition 2024), zero `unsafe`, zero `std::time` (100% `wasm32`-safe).

use crate::paint::{
    BorderLineStyle, GroupMetadata, LayerNode, LineCap, LineJoin, PaintColor, PaintCommand,
    SemanticRole, StrokeStyle, VectorPath,
};
use crate::renderer::equation::bridge::latex_to_ast;
use crate::renderer::equation::engine_pro::{
    MathStyleContext, emit_layout_box_cmds, fill_path_cmd, fill_rect_cmd, layout_expr_box,
    make_rect, round_stroke, sanitize_dim, stroke_line_cmd, stroke_path_cmd,
};
use crate::renderer::equation::{EqLayoutBox, EqNode, parse_equation};
use crate::units::RectPx;
use std::collections::HashMap;
use std::f64::consts::PI;

/// Shaft visual style for a commutative diagram arrow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ArrowShaftKind {
    #[default]
    Solid,
    /// Dashed morphism (`\dashrightarrow` / induced universal map).
    Dashed,
    /// Dotted morphism.
    Dotted,
    /// Parallel double shaft (`\Rightarrow` / 2-morphism / natural transformation).
    Double,
    /// Sinusoidal squiggly shaft (`\rightsquigarrow`).
    Squiggly,
    /// Identity equals bars (`=`, parallel double bars without arrowhead).
    Equals,
    /// Phantom invisible shaft (label carrier only).
    None,
}

/// Target-end arrowhead geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ArrowHeadKind {
    /// Standard TeX stealth/barbed arrowhead (`\rightarrow`).
    #[default]
    Standard,
    /// Twin offset arrowheads (`\twoheadrightarrow`, epimorphism).
    TwoHead,
    /// Upper half-barb harpoon (`\rightharpoonup`).
    HarpoonUp,
    /// Lower half-barb harpoon (`\rightharpoondown`).
    HarpoonDown,
    /// No arrowhead (e.g. equality or undirected edge).
    None,
}

/// Source-end arrow tail geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ArrowTailKind {
    #[default]
    None,
    /// Semicircular hook opening to the left of travel direction (`\hookrightarrow`).
    HookLeft,
    /// Semicircular hook opening to the right of travel direction.
    HookRight,
    /// Perpendicular bar (`\mapsto`).
    Bar,
    /// Split V-tail (`\rightarrowtail`, monomorphism).
    Tail,
    /// Opposite arrowhead at source (`\leftrightarrow`, isomorphism).
    ReverseHead,
}

/// Label placement side relative to the arrow shaft.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ArrowLabelSide {
    /// Automatically choose the optically clearest side (above for horizontal, right for vertical,
    /// convex exterior for bent curves).
    #[default]
    Auto,
    Above,
    Below,
    Left,
    Right,
    /// Centered directly on the shaft with an opaque whiteout box (`description` style).
    Center,
}

/// One mathematical object placed at `(row, col)` on the 2D diagram grid.
#[derive(Debug, Clone, PartialEq)]
pub struct DiagramNode {
    pub row: usize,
    pub col: usize,
    pub content: EqNode,
    pub color: Option<PaintColor>,
    /// Extra per-node padding around content bounding box in pixels.
    pub padding_px: f64,
}

impl DiagramNode {
    /// Construct a diagram node from a pre-parsed [`EqNode`].
    pub fn new(row: usize, col: usize, content: EqNode) -> Self {
        Self {
            row,
            col,
            content,
            color: None,
            padding_px: 4.0,
        }
    }

    /// Construct a diagram node from a Hancom/LaTeX math script string.
    pub fn from_script(row: usize, col: usize, script: &str) -> Self {
        let trimmed = script.trim();
        let node = if trimmed.contains('\\') {
            latex_to_ast(trimmed)
        } else {
            parse_equation(trimmed)
        };
        Self::new(row, col, node)
    }

    /// Override the ink color for this node.
    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }
}

/// One directed morphism arrow between two grid coordinates `(row, col)`.
#[derive(Debug, Clone, PartialEq)]
pub struct DiagramArrow {
    pub from: (usize, usize),
    pub to: (usize, usize),
    pub shaft: ArrowShaftKind,
    pub head: ArrowHeadKind,
    pub tail: ArrowTailKind,
    pub label: Option<EqNode>,
    pub label_side: ArrowLabelSide,
    /// Normalized parametric position along the arrow for label placement (clamped `0.15..=0.85`).
    pub label_pos_t: f64,
    /// Optional second label on the opposite side (e.g. above + below labels on one arrow).
    pub secondary_label: Option<(EqNode, ArrowLabelSide)>,
    /// Curve bend angle in degrees (`0.0` = straight, positive = bend left of travel, negative = right).
    pub bend_deg: f64,
    /// Parallel lateral offset in pixels perpendicular to travel (for parallel arrows `f, g`).
    pub shift_px: f64,
    /// Explicitly emit a whiteout mask under this arrow (`tikz-cd` `crossing over`).
    pub crossing_over: bool,
    pub color: Option<PaintColor>,
    /// Explicit z-order priority (higher draws on top of lower).
    pub z_priority: i32,
}

impl DiagramArrow {
    /// Standard solid `\rightarrow` from `from` to `to`.
    pub fn new(from: (usize, usize), to: (usize, usize)) -> Self {
        Self {
            from,
            to,
            shaft: ArrowShaftKind::Solid,
            head: ArrowHeadKind::Standard,
            tail: ArrowTailKind::None,
            label: None,
            label_side: ArrowLabelSide::Auto,
            label_pos_t: 0.5,
            secondary_label: None,
            bend_deg: 0.0,
            shift_px: 0.0,
            crossing_over: false,
            color: None,
            z_priority: 0,
        }
    }

    /// Hooked monomorphism arrow `\hookrightarrow`.
    pub fn hook(from: (usize, usize), to: (usize, usize)) -> Self {
        let mut a = Self::new(from, to);
        a.tail = ArrowTailKind::HookLeft;
        a
    }

    /// Two-headed epimorphism arrow `\twoheadrightarrow`.
    pub fn two_head(from: (usize, usize), to: (usize, usize)) -> Self {
        let mut a = Self::new(from, to);
        a.head = ArrowHeadKind::TwoHead;
        a
    }

    /// Dashed universal arrow `\dashrightarrow`.
    pub fn dashed(from: (usize, usize), to: (usize, usize)) -> Self {
        let mut a = Self::new(from, to);
        a.shaft = ArrowShaftKind::Dashed;
        a
    }

    /// Double-shaft 2-morphism arrow `\Rightarrow`.
    pub fn double(from: (usize, usize), to: (usize, usize)) -> Self {
        let mut a = Self::new(from, to);
        a.shaft = ArrowShaftKind::Double;
        a
    }

    /// Element-mapping `\mapsto` arrow.
    pub fn mapsto(from: (usize, usize), to: (usize, usize)) -> Self {
        let mut a = Self::new(from, to);
        a.tail = ArrowTailKind::Bar;
        a
    }

    /// Identity equality connector `=`.
    pub fn equals(from: (usize, usize), to: (usize, usize)) -> Self {
        let mut a = Self::new(from, to);
        a.shaft = ArrowShaftKind::Equals;
        a.head = ArrowHeadKind::None;
        a
    }

    pub fn with_shaft(mut self, shaft: ArrowShaftKind) -> Self {
        self.shaft = shaft;
        self
    }

    pub fn with_head(mut self, head: ArrowHeadKind) -> Self {
        self.head = head;
        self
    }

    pub fn with_tail(mut self, tail: ArrowTailKind) -> Self {
        self.tail = tail;
        self
    }

    pub fn with_label(mut self, label: EqNode, side: ArrowLabelSide) -> Self {
        self.label = Some(label);
        self.label_side = side;
        self
    }

    pub fn with_label_script(mut self, script: &str, side: ArrowLabelSide) -> Self {
        let trimmed = script.trim();
        if !trimmed.is_empty() {
            let node = if trimmed.contains('\\') {
                latex_to_ast(trimmed)
            } else {
                parse_equation(trimmed)
            };
            self.label = Some(node);
            self.label_side = side;
        }
        self
    }

    pub fn with_secondary_label(mut self, label: EqNode, side: ArrowLabelSide) -> Self {
        self.secondary_label = Some((label, side));
        self
    }

    pub fn with_bend(mut self, bend_deg: f64) -> Self {
        self.bend_deg = if bend_deg.is_finite() {
            bend_deg.clamp(-75.0, 75.0)
        } else {
            0.0
        };
        self
    }

    pub fn with_shift(mut self, shift_px: f64) -> Self {
        self.shift_px = if shift_px.is_finite() { shift_px } else { 0.0 };
        self
    }

    pub fn with_crossing_over(mut self, crossing: bool) -> Self {
        self.crossing_over = crossing;
        if crossing && self.z_priority == 0 {
            self.z_priority = 10;
        }
        self
    }

    pub fn with_z_priority(mut self, z: i32) -> Self {
        self.z_priority = z;
        self
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }
}

/// Complete specification for a 2D commutative diagram.
#[derive(Debug, Clone, PartialEq)]
pub struct CommutativeDiagramSpec {
    pub nodes: Vec<DiagramNode>,
    pub arrows: Vec<DiagramArrow>,
    /// Minimum horizontal gap between adjacent column bounding boxes in pixels.
    pub col_sep_px: f64,
    /// Minimum vertical gap between adjacent row bounding boxes in pixels.
    pub row_sep_px: f64,
    /// Extra outer padding around every node bounding box for arrow clipping.
    pub node_padding_px: f64,
    /// Shortening distance applied at both arrow ends beyond node bounds.
    pub arrow_shorten_px: f64,
    /// Stroke width of the crossing whiteout mask in pixels.
    pub whiteout_width_px: f64,
    /// Automatically detect crossing arrow pairs and emit whiteout masks under the over-arrow.
    pub auto_detect_crossings: bool,
}

impl Default for CommutativeDiagramSpec {
    fn default() -> Self {
        Self::new()
    }
}

impl CommutativeDiagramSpec {
    /// Construct an empty commutative diagram with standard typographic spacing.
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            arrows: Vec::new(),
            col_sep_px: 52.0,
            row_sep_px: 44.0,
            node_padding_px: 4.0,
            arrow_shorten_px: 4.5,
            whiteout_width_px: 7.5,
            auto_detect_crossings: true,
        }
    }

    pub fn add_node(mut self, node: DiagramNode) -> Self {
        self.nodes.push(node);
        self
    }

    pub fn add_arrow(mut self, arrow: DiagramArrow) -> Self {
        self.arrows.push(arrow);
        self
    }

    pub fn with_spacing(mut self, col_sep_px: f64, row_sep_px: f64) -> Self {
        self.col_sep_px = sanitize_dim(col_sep_px).max(16.0);
        self.row_sep_px = sanitize_dim(row_sep_px).max(16.0);
        self
    }
}

/// Recorded geometric crossing between two arrows in the diagram.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArrowCrossing {
    /// Index into `spec.arrows` of the arrow passing underneath.
    pub under_arrow_idx: usize,
    /// Index into `spec.arrows` of the arrow passing on top (receives whiteout mask).
    pub over_arrow_idx: usize,
    pub x: f64,
    pub y: f64,
    /// Parametric position `0..=1` along the under-arrow.
    pub t_under: f64,
    /// Parametric position `0..=1` along the over-arrow.
    pub t_over: f64,
}

/// Solved geometry of one positioned grid node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SolvedDiagramNode {
    pub row: usize,
    pub col: usize,
    pub rect: RectPx,
    pub center: (f64, f64),
}

/// Solved geometry of one routed, clipped, and labeled arrow.
#[derive(Debug, Clone, PartialEq)]
pub struct SolvedArrowGeometry {
    pub arrow_index: usize,
    pub start: (f64, f64),
    /// Quadratic Bezier control point (midpoint of `start` and `end` when straight).
    pub control: (f64, f64),
    pub end: (f64, f64),
    pub is_curved: bool,
    pub shaft_length_px: f64,
    /// Tangent direction angle in radians at the arrowhead tip.
    pub end_angle_rad: f64,
    pub emitted_whiteout: bool,
    pub primary_label_rect: Option<RectPx>,
    pub secondary_label_rect: Option<RectPx>,
    /// Key polygon vertices of the emitted arrowhead(s).
    pub arrowhead_points: Vec<(f64, f64)>,
}

/// Complete solved geometry and Paint IR v2 scene of a commutative diagram.
#[derive(Debug, Clone)]
pub struct SolvedDiagramLayout {
    pub rows: usize,
    pub cols: usize,
    pub nodes: Vec<SolvedDiagramNode>,
    pub arrows: Vec<SolvedArrowGeometry>,
    pub crossings: Vec<ArrowCrossing>,
    pub total_width_px: f64,
    pub total_height_px: f64,
    pub math_axis_y_px: f64,
    pub layer_node: LayerNode,
    pub commands: Vec<PaintCommand>,
}

/// Solve 2D grid coordinates, clipped arrow curves, crossings, whiteout masks, arrowheads,
/// and collision-free labels for `spec`.
pub fn solve_commutative_diagram(
    spec: &CommutativeDiagramSpec,
    ctx: &MathStyleContext,
) -> SolvedDiagramLayout {
    let em = ctx.effective_font_size_px();
    let label_ctx = ctx.for_script();
    let shaft_width = (ctx.rule_thickness_px() * 1.05).clamp(0.85, 2.2);

    // Pass 1: Measure all grid nodes and determine grid dimensions.
    let mut num_rows = 0usize;
    let mut num_cols = 0usize;
    let mut measured_nodes: Vec<(&DiagramNode, EqLayoutBox)> = Vec::with_capacity(spec.nodes.len());

    for node in &spec.nodes {
        num_rows = num_rows.max(node.row + 1);
        num_cols = num_cols.max(node.col + 1);
        let node_ctx = match node.color {
            Some(c) => ctx.with_foreground(c),
            None => ctx.clone(),
        };
        let bx = layout_expr_box(&node.content, &node_ctx);
        measured_nodes.push((node, bx));
    }

    if num_rows == 0 || num_cols == 0 {
        let empty_layer = LayerNode::semantic_group(SemanticRole::Equation, Vec::new());
        return SolvedDiagramLayout {
            rows: 0,
            cols: 0,
            nodes: Vec::new(),
            arrows: Vec::new(),
            crossings: Vec::new(),
            total_width_px: em,
            total_height_px: em,
            math_axis_y_px: em * 0.5,
            layer_node: empty_layer,
            commands: Vec::new(),
        };
    }

    // Compute per-column max widths and per-row max heights.
    let node_pad = sanitize_dim(spec.node_padding_px);
    let mut col_widths = vec![(em * 1.1).max(12.0); num_cols];
    let mut row_heights = vec![(em * 1.25).max(14.0); num_rows];

    for (node, bx) in &measured_nodes {
        let pad = node_pad.max(sanitize_dim(node.padding_px));
        col_widths[node.col] = col_widths[node.col].max(sanitize_dim(bx.width) + 2.0 * pad);
        row_heights[node.row] = row_heights[node.row].max(sanitize_dim(bx.height) + 2.0 * pad);
    }

    let col_sep = sanitize_dim(spec.col_sep_px).max(16.0);
    let row_sep = sanitize_dim(spec.row_sep_px).max(16.0);

    // Reserve small outer margin so curved/bent arrows and exterior labels never clip negative.
    let outer_margin = (em * 1.2).max(14.0);

    let mut col_centers = vec![0.0_f64; num_cols];
    let mut cx = outer_margin;
    for c in 0..num_cols {
        col_centers[c] = cx + col_widths[c] * 0.5;
        cx += col_widths[c] + col_sep;
    }
    let grid_right = cx - col_sep + outer_margin;

    let mut row_centers = vec![0.0_f64; num_rows];
    let mut cy = outer_margin;
    for r in 0..num_rows {
        row_centers[r] = cy + row_heights[r] * 0.5;
        cy += row_heights[r] + row_sep;
    }
    let grid_bottom = cy - row_sep + outer_margin;

    // Pass 2: Place nodes and record node lookup map `(row, col) -> SolvedDiagramNode`.
    let mut node_map: HashMap<(usize, usize), SolvedDiagramNode> = HashMap::new();
    let mut solved_nodes = Vec::with_capacity(measured_nodes.len());
    let mut node_commands = Vec::new();

    for (node, bx) in measured_nodes {
        let center_x = col_centers[node.col];
        let center_y = row_centers[node.row];
        let pad = node_pad.max(sanitize_dim(node.padding_px));
        let draw_x = center_x - bx.width * 0.5;
        let draw_y = center_y - bx.height * 0.5;
        node_commands.extend(emit_layout_box_cmds(&bx, draw_x, draw_y));

        let rect = make_rect(
            draw_x - pad,
            draw_y - pad,
            bx.width + 2.0 * pad,
            bx.height + 2.0 * pad,
        );
        let solved = SolvedDiagramNode {
            row: node.row,
            col: node.col,
            rect,
            center: (center_x, center_y),
        };
        node_map.insert((node.row, node.col), solved);
        solved_nodes.push(solved);
    }

    // Pass 3: Route every arrow (ray-box clip, parallel shift, quadratic Bezier bend).
    let shorten = sanitize_dim(spec.arrow_shorten_px);
    let mut routed: Vec<(usize, &DiagramArrow, SolvedArrowGeometry)> =
        Vec::with_capacity(spec.arrows.len());

    for (arrow_idx, arrow) in spec.arrows.iter().enumerate() {
        let Some(src) = node_map.get(&arrow.from) else {
            continue;
        };
        let Some(dst) = node_map.get(&arrow.to) else {
            continue;
        };
        if arrow.from == arrow.to {
            // Self-loop arrow arcing cleanly outside the node.
            let geom = route_self_loop(arrow_idx, src.rect, arrow, em);
            routed.push((arrow_idx, arrow, geom));
            continue;
        }
        let geom = route_between_nodes(arrow_idx, src, dst, arrow, shorten);
        routed.push((arrow_idx, arrow, geom));
    }

    // Pass 4: Sort routed arrows in z-order and detect 2D crossings.
    routed.sort_by_key(|(idx, arrow, _)| (arrow.z_priority, *idx));

    let ordered_geoms: Vec<SolvedArrowGeometry> =
        routed.iter().map(|(_, _, g)| g.clone()).collect();
    let raw_crossings = detect_arrow_crossings(&ordered_geoms);

    // Map sorted indices back to original `arrow_index`, ensuring crossing_over arrow is always `over`.
    let mut crossings = Vec::with_capacity(raw_crossings.len());
    let mut needs_whiteout = vec![false; routed.len()];
    for c in raw_crossings {
        let under_pos = c.under_arrow_idx;
        let over_pos = c.over_arrow_idx;
        let under_id = routed[under_pos].0;
        let over_id = routed[over_pos].0;
        if spec.auto_detect_crossings || routed[over_pos].1.crossing_over {
            needs_whiteout[over_pos] = true;
        }
        crossings.push(ArrowCrossing {
            under_arrow_idx: under_id,
            over_arrow_idx: over_id,
            x: c.x,
            y: c.y,
            t_under: c.t_under,
            t_over: c.t_over,
        });
    }
    for (pos, (_, arrow, _)) in routed.iter().enumerate() {
        if arrow.crossing_over {
            needs_whiteout[pos] = true;
        }
    }

    // Pass 5: Emit arrow layers in strict z-order: under-arrows -> whiteout mask -> over-arrows -> labels.
    let mut arrow_commands = Vec::new();
    let mut max_x = grid_right;
    let mut max_y = grid_bottom;
    let mut min_x = 0.0_f64;
    let mut min_y = 0.0_f64;

    let whiteout_w = sanitize_dim(spec.whiteout_width_px).max(shaft_width * 4.2);

    for (pos, (_, arrow, geom)) in routed.iter_mut().enumerate() {
        let arrow_color = arrow.color.unwrap_or(ctx.foreground);
        let emit_mask = needs_whiteout[pos] && arrow.shaft != ArrowShaftKind::None;
        geom.emitted_whiteout = emit_mask;

        if emit_mask {
            let mask_path =
                build_arrow_curve_path(geom.start, geom.control, geom.end, geom.is_curved);
            let mask_w = if matches!(arrow.shaft, ArrowShaftKind::Double | ArrowShaftKind::Equals) {
                whiteout_w + shaft_width * 2.5
            } else {
                whiteout_w
            };
            arrow_commands.push(stroke_path_cmd(
                mask_path,
                round_stroke(mask_w),
                ctx.whiteout_color,
            ));
        }

        // Emit shaft geometry.
        emit_arrow_shaft(arrow, geom, shaft_width, arrow_color, &mut arrow_commands);

        // Emit tail geometry.
        emit_arrow_tail(
            arrow,
            geom,
            shaft_width,
            em,
            arrow_color,
            &mut arrow_commands,
        );

        // Emit head geometry and record exact arrowhead vertices.
        let head_pts = emit_arrow_head(
            arrow,
            geom,
            shaft_width,
            em,
            arrow_color,
            &mut arrow_commands,
        );
        geom.arrowhead_points = head_pts;

        // Track bounding extents from curve control & endpoints.
        for &(px, py) in &[geom.start, geom.control, geom.end] {
            min_x = min_x.min(px - 6.0);
            min_y = min_y.min(py - 6.0);
            max_x = max_x.max(px + 6.0);
            max_y = max_y.max(py + 6.0);
        }

        // Emit primary label (collision-free from shaft).
        if let Some(lbl_node) = &arrow.label {
            let lbl_ctx = label_ctx.with_foreground(arrow_color);
            let lbox = layout_expr_box(lbl_node, &lbl_ctx);
            let rect = place_and_emit_arrow_label(
                &lbox,
                geom,
                arrow.label_side,
                arrow.label_pos_t,
                arrow.bend_deg,
                shaft_width,
                ctx.whiteout_color,
                &mut arrow_commands,
            );
            min_x = min_x.min(rect.x);
            min_y = min_y.min(rect.y);
            max_x = max_x.max(rect.x + rect.width);
            max_y = max_y.max(rect.y + rect.height);
            geom.primary_label_rect = Some(rect);
        }

        // Emit optional secondary label.
        if let Some((sec_node, sec_side)) = &arrow.secondary_label {
            let lbl_ctx = label_ctx.with_foreground(arrow_color);
            let lbox = layout_expr_box(sec_node, &lbl_ctx);
            let rect = place_and_emit_arrow_label(
                &lbox,
                geom,
                *sec_side,
                arrow.label_pos_t,
                arrow.bend_deg,
                shaft_width,
                ctx.whiteout_color,
                &mut arrow_commands,
            );
            min_x = min_x.min(rect.x);
            min_y = min_y.min(rect.y);
            max_x = max_x.max(rect.x + rect.width);
            max_y = max_y.max(rect.y + rect.height);
            geom.secondary_label_rect = Some(rect);
        }
    }

    // Shift everything cleanly if any bent curve or label extended into negative coordinates.
    let shift_x = if min_x < 0.0 { -min_x + 2.0 } else { 0.0 };
    let shift_y = if min_y < 0.0 { -min_y + 2.0 } else { 0.0 };

    let mut all_commands = Vec::with_capacity(node_commands.len() + arrow_commands.len());
    if shift_x > 0.0 || shift_y > 0.0 {
        all_commands.extend(crate::renderer::equation::engine_pro::translate_commands(
            &node_commands,
            shift_x,
            shift_y,
        ));
        all_commands.extend(crate::renderer::equation::engine_pro::translate_commands(
            &arrow_commands,
            shift_x,
            shift_y,
        ));
        for n in &mut solved_nodes {
            n.rect.x += shift_x;
            n.rect.y += shift_y;
            n.center.0 += shift_x;
            n.center.1 += shift_y;
        }
        for (_, _, g) in &mut routed {
            g.start.0 += shift_x;
            g.start.1 += shift_y;
            g.control.0 += shift_x;
            g.control.1 += shift_y;
            g.end.0 += shift_x;
            g.end.1 += shift_y;
            for pt in &mut g.arrowhead_points {
                pt.0 += shift_x;
                pt.1 += shift_y;
            }
            if let Some(r) = &mut g.primary_label_rect {
                r.x += shift_x;
                r.y += shift_y;
            }
            if let Some(r) = &mut g.secondary_label_rect {
                r.x += shift_x;
                r.y += shift_y;
            }
        }
        for c in &mut crossings {
            c.x += shift_x;
            c.y += shift_y;
        }
    } else {
        all_commands.extend(node_commands);
        all_commands.extend(arrow_commands);
    }

    let total_width = (max_x + shift_x).max(em);
    let total_height = (max_y + shift_y).max(em);
    let math_axis_y = total_height * 0.5;

    let final_arrows: Vec<SolvedArrowGeometry> = routed.into_iter().map(|(_, _, g)| g).collect();

    let layer_node = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: crate::paint::BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Equation),
            id: None,
            label: Some("commutative-diagram".to_string()),
            z_order: 0,
            editor_only: false,
        }),
        children: vec![LayerNode::leaf(all_commands.clone())],
    };

    SolvedDiagramLayout {
        rows: num_rows,
        cols: num_cols,
        nodes: solved_nodes,
        arrows: final_arrows,
        crossings,
        total_width_px: total_width,
        total_height_px: total_height,
        math_axis_y_px: math_axis_y,
        layer_node,
        commands: all_commands,
    }
}

/// Detect all interior 2D geometric crossings among routed arrows (straight or curved).
///
/// The arrow with higher slice index is recorded as `over_arrow_idx`, matching paint z-order.
pub fn detect_arrow_crossings(arrows: &[SolvedArrowGeometry]) -> Vec<ArrowCrossing> {
    const SAMPLES: usize = 16;
    let polylines: Vec<Vec<(f64, f64, f64)>> = arrows
        .iter()
        .map(|g| sample_arrow_polyline(g, SAMPLES))
        .collect();

    let mut crossings = Vec::new();
    for (i, poly_i) in polylines.iter().enumerate() {
        for (j, poly_j) in polylines.iter().enumerate().skip(i + 1) {
            if let Some((x, y, ti, tj)) = find_first_polyline_crossing(poly_i, poly_j) {
                crossings.push(ArrowCrossing {
                    under_arrow_idx: i,
                    over_arrow_idx: j,
                    x,
                    y,
                    t_under: ti,
                    t_over: tj,
                });
            }
        }
    }
    crossings
}

fn sample_arrow_polyline(g: &SolvedArrowGeometry, steps: usize) -> Vec<(f64, f64, f64)> {
    let n = if g.is_curved { steps.max(4) } else { 1 };
    let mut pts = Vec::with_capacity(n + 1);
    for k in 0..=n {
        let t = (k as f64) / (n as f64);
        let (x, y) = eval_quad_point(g.start, g.control, g.end, t);
        pts.push((x, y, t));
    }
    pts
}

fn find_first_polyline_crossing(
    poly_a: &[(f64, f64, f64)],
    poly_b: &[(f64, f64, f64)],
) -> Option<(f64, f64, f64, f64)> {
    for a_seg in poly_a.windows(2) {
        let p0 = (a_seg[0].0, a_seg[0].1);
        let p1 = (a_seg[1].0, a_seg[1].1);
        for b_seg in poly_b.windows(2) {
            let q0 = (b_seg[0].0, b_seg[0].1);
            let q1 = (b_seg[1].0, b_seg[1].1);
            if let Some((u, v, x, y)) = segment_intersection(p0, p1, q0, q1) {
                let ta = a_seg[0].2 + u * (a_seg[1].2 - a_seg[0].2);
                let tb = b_seg[0].2 + v * (b_seg[1].2 - b_seg[0].2);
                // Ignore shared endpoints near source/target nodes.
                if (0.04..=0.96).contains(&ta) && (0.04..=0.96).contains(&tb) {
                    return Some((x, y, ta, tb));
                }
            }
        }
    }
    None
}

/// Exact 2D segment-segment intersection returning `(u, v, x, y)` when segments strictly cross.
fn segment_intersection(
    p0: (f64, f64),
    p1: (f64, f64),
    q0: (f64, f64),
    q1: (f64, f64),
) -> Option<(f64, f64, f64, f64)> {
    let rx = p1.0 - p0.0;
    let ry = p1.1 - p0.1;
    let sx = q1.0 - q0.0;
    let sy = q1.1 - q0.1;
    let denom = rx * sy - ry * sx;
    if denom.abs() <= 1e-9 {
        return None;
    }
    let qpx = q0.0 - p0.0;
    let qpy = q0.1 - p0.1;
    let u = (qpx * sy - qpy * sx) / denom;
    let v = (qpx * ry - qpy * rx) / denom;
    if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
        Some((u, v, p0.0 + u * rx, p0.1 + u * ry))
    } else {
        None
    }
}

fn route_between_nodes(
    arrow_idx: usize,
    src: &SolvedDiagramNode,
    dst: &SolvedDiagramNode,
    arrow: &DiagramArrow,
    shorten: f64,
) -> SolvedArrowGeometry {
    let dx = dst.center.0 - src.center.0;
    let dy = dst.center.1 - src.center.1;
    let chord_len = dx.hypot(dy).max(1e-6);
    let ux = dx / chord_len;
    let uy = dy / chord_len;
    // Left-of-travel unit normal in screen Y-down coordinates: `(uy, -ux)`.
    let nx = uy;
    let ny = -ux;

    // Apply optional lateral parallel shift.
    let shift = arrow.shift_px;
    let s_anchor = (src.center.0 + nx * shift, src.center.1 + ny * shift);
    let d_anchor = (dst.center.0 + nx * shift, dst.center.1 + ny * shift);

    let is_curved = arrow.bend_deg.abs() > 0.25;
    let bend_rad = arrow.bend_deg.to_radians();

    // Compute outgoing and incoming launch angles (tilted by `bend_rad` for curved arrows).
    let base_angle = uy.atan2(ux);
    let out_angle = base_angle - bend_rad;
    let in_angle = base_angle + PI + bend_rad;

    let start = clip_ray_to_rect(
        s_anchor,
        (out_angle.cos(), out_angle.sin()),
        src.rect,
        shorten,
    );
    let end = clip_ray_to_rect(
        d_anchor,
        (in_angle.cos(), in_angle.sin()),
        dst.rect,
        shorten,
    );

    let seg_dx = end.0 - start.0;
    let seg_dy = end.1 - start.1;
    let seg_len = seg_dx.hypot(seg_dy).max(1.0);
    let mid = (0.5 * (start.0 + end.0), 0.5 * (start.1 + end.1));

    let control = if is_curved {
        let sux = seg_dx / seg_len;
        let suy = seg_dy / seg_len;
        let snx = suy;
        let sny = -sux;
        let offset = (seg_len * 0.5) * (bend_rad * 0.5).tan();
        (mid.0 + snx * offset, mid.1 + sny * offset)
    } else {
        mid
    };

    let (tan_x, tan_y) = if is_curved {
        (end.0 - control.0, end.1 - control.1)
    } else {
        (seg_dx, seg_dy)
    };
    let end_angle_rad = tan_y.atan2(tan_x);

    // Approximate quadratic Bezier arc length cleanly via 8-segment chord sum when curved.
    let shaft_length_px = if is_curved {
        let mut len = 0.0;
        let mut prev = start;
        for step in 1..=8 {
            let t = (step as f64) / 8.0;
            let p = eval_quad_point(start, control, end, t);
            len += (p.0 - prev.0).hypot(p.1 - prev.1);
            prev = p;
        }
        len
    } else {
        seg_len
    };

    SolvedArrowGeometry {
        arrow_index: arrow_idx,
        start,
        control,
        end,
        is_curved,
        shaft_length_px,
        end_angle_rad,
        emitted_whiteout: false,
        primary_label_rect: None,
        secondary_label_rect: None,
        arrowhead_points: Vec::new(),
    }
}

fn route_self_loop(
    arrow_idx: usize,
    rect: RectPx,
    arrow: &DiagramArrow,
    em: f64,
) -> SolvedArrowGeometry {
    let cx = rect.x + rect.width * 0.5;
    let top_y = rect.y - 2.0;
    let span = (rect.width * 0.35).clamp(5.0, em);
    let loop_h = (em * 1.4).max(18.0);
    let sign = if arrow.bend_deg < 0.0 { 1.0 } else { -1.0 };
    let y_base = if sign < 0.0 {
        top_y
    } else {
        rect.y + rect.height + 2.0
    };
    let start = (cx - span, y_base);
    let end = (cx + span, y_base);
    let control = (cx, y_base + sign * loop_h);
    let end_angle_rad = (end.1 - control.1).atan2(end.0 - control.0);

    SolvedArrowGeometry {
        arrow_index: arrow_idx,
        start,
        control,
        end,
        is_curved: true,
        shaft_length_px: (2.0 * span).hypot(loop_h),
        end_angle_rad,
        emitted_whiteout: false,
        primary_label_rect: None,
        secondary_label_rect: None,
        arrowhead_points: Vec::new(),
    }
}

/// Ray-box intersection from `origin` along unit direction `dir` leaving `rect`, extended by `shorten`.
fn clip_ray_to_rect(origin: (f64, f64), dir: (f64, f64), rect: RectPx, shorten: f64) -> (f64, f64) {
    let min_x = rect.x;
    let max_x = rect.x + rect.width;
    let min_y = rect.y;
    let max_y = rect.y + rect.height;

    let mut t_exit = f64::INFINITY;
    if dir.0.abs() > 1e-9 {
        let tx = if dir.0 > 0.0 {
            (max_x - origin.0) / dir.0
        } else {
            (min_x - origin.0) / dir.0
        };
        if tx >= 0.0 {
            t_exit = t_exit.min(tx);
        }
    }
    if dir.1.abs() > 1e-9 {
        let ty = if dir.1 > 0.0 {
            (max_y - origin.1) / dir.1
        } else {
            (min_y - origin.1) / dir.1
        };
        if ty >= 0.0 {
            t_exit = t_exit.min(ty);
        }
    }
    if !t_exit.is_finite() {
        t_exit = 0.0;
    }
    let t_total = t_exit + shorten;
    (origin.0 + dir.0 * t_total, origin.1 + dir.1 * t_total)
}

fn eval_quad_point(p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), t: f64) -> (f64, f64) {
    let mt = 1.0 - t;
    (
        mt * mt * p0.0 + 2.0 * mt * t * p1.0 + t * t * p2.0,
        mt * mt * p0.1 + 2.0 * mt * t * p1.1 + t * t * p2.1,
    )
}

fn eval_quad_tangent(p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), t: f64) -> (f64, f64) {
    let mt = 1.0 - t;
    let tx = 2.0 * mt * (p1.0 - p0.0) + 2.0 * t * (p2.0 - p1.0);
    let ty = 2.0 * mt * (p1.1 - p0.1) + 2.0 * t * (p2.1 - p1.1);
    let len = tx.hypot(ty).max(1e-9);
    (tx / len, ty / len)
}

fn build_arrow_curve_path(
    start: (f64, f64),
    control: (f64, f64),
    end: (f64, f64),
    is_curved: bool,
) -> VectorPath {
    let mut p = VectorPath::new();
    p.move_to(start.0, start.1);
    if is_curved {
        p.quad_to(control.0, control.1, end.0, end.1);
    } else {
        p.line_to(end.0, end.1);
    }
    p
}

fn offset_curve_endpoints(
    start: (f64, f64),
    control: (f64, f64),
    end: (f64, f64),
    offset_px: f64,
) -> ((f64, f64), (f64, f64), (f64, f64)) {
    let (t0x, t0y) = eval_quad_tangent(start, control, end, 0.0);
    let (t5x, t5y) = eval_quad_tangent(start, control, end, 0.5);
    let (t1x, t1y) = eval_quad_tangent(start, control, end, 1.0);
    let s = (start.0 + t0y * offset_px, start.1 - t0x * offset_px);
    let c = (control.0 + t5y * offset_px, control.1 - t5x * offset_px);
    let e = (end.0 + t1y * offset_px, end.1 - t1x * offset_px);
    (s, c, e)
}

fn emit_arrow_shaft(
    arrow: &DiagramArrow,
    geom: &SolvedArrowGeometry,
    sw: f64,
    color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    if arrow.shaft == ArrowShaftKind::None {
        return;
    }

    // Retract shaft end slightly behind arrowhead tip so stroke never pokes through tip.
    let retract = if arrow.head != ArrowHeadKind::None {
        match arrow.shaft {
            ArrowShaftKind::Double => sw * 2.4,
            _ => sw * 1.2,
        }
    } else {
        0.0
    };
    let (end_tx, end_ty) = eval_quad_tangent(geom.start, geom.control, geom.end, 1.0);
    let shaft_end = (geom.end.0 - end_tx * retract, geom.end.1 - end_ty * retract);

    match arrow.shaft {
        ArrowShaftKind::Solid => {
            if geom.is_curved {
                let p = build_arrow_curve_path(geom.start, geom.control, shaft_end, true);
                out.push(stroke_path_cmd(p, round_stroke(sw), color));
            } else {
                out.push(stroke_line_cmd(
                    geom.start.0,
                    geom.start.1,
                    shaft_end.0,
                    shaft_end.1,
                    round_stroke(sw),
                    color,
                    BorderLineStyle::Solid,
                ));
            }
        }
        ArrowShaftKind::Dashed => {
            let st = StrokeStyle {
                width: sw,
                dash_array: vec![(sw * 4.0).max(4.0), (sw * 2.8).max(3.0)],
                dash_offset: 0.0,
                cap: LineCap::Butt,
                join: LineJoin::Round,
                miter_limit: 4.0,
            };
            let p = build_arrow_curve_path(geom.start, geom.control, shaft_end, geom.is_curved);
            out.push(stroke_path_cmd(p, st, color));
        }
        ArrowShaftKind::Dotted => {
            let st = StrokeStyle {
                width: sw,
                dash_array: vec![sw.max(1.0), (sw * 2.4).max(2.5)],
                dash_offset: 0.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            };
            let p = build_arrow_curve_path(geom.start, geom.control, shaft_end, geom.is_curved);
            out.push(stroke_path_cmd(p, st, color));
        }
        ArrowShaftKind::Double | ArrowShaftKind::Equals => {
            let half_sep = (sw * 1.65).max(1.8);
            let target_end = if arrow.shaft == ArrowShaftKind::Equals {
                geom.end
            } else {
                shaft_end
            };
            let (s1, c1, e1) =
                offset_curve_endpoints(geom.start, geom.control, target_end, half_sep);
            let (s2, c2, e2) =
                offset_curve_endpoints(geom.start, geom.control, target_end, -half_sep);
            let p1 = build_arrow_curve_path(s1, c1, e1, geom.is_curved);
            let p2 = build_arrow_curve_path(s2, c2, e2, geom.is_curved);
            out.push(stroke_path_cmd(p1, round_stroke(sw * 0.92), color));
            out.push(stroke_path_cmd(p2, round_stroke(sw * 0.92), color));
        }
        ArrowShaftKind::Squiggly => {
            let wave_amp = (sw * 1.9).clamp(1.6, 3.2);
            let half_wavelength = (sw * 3.8).clamp(3.6, 6.5);
            let steps = ((geom.shaft_length_px / half_wavelength).round() as usize).clamp(3, 40);
            let mut p = VectorPath::new();
            p.move_to(geom.start.0, geom.start.1);
            for k in 0..steps {
                let t0 = (k as f64) / (steps as f64);
                let t1 = ((k + 1) as f64) / (steps as f64);
                let tm = 0.5 * (t0 + t1);
                let (mx, my) = eval_quad_point(geom.start, geom.control, shaft_end, tm);
                let (tx, ty) = eval_quad_tangent(geom.start, geom.control, shaft_end, tm);
                let (ex, ey) = eval_quad_point(geom.start, geom.control, shaft_end, t1);
                let sign = if k.is_multiple_of(2) { 1.0 } else { -1.0 };
                let cx = mx + ty * wave_amp * sign;
                let cy = my - tx * wave_amp * sign;
                p.quad_to(cx, cy, ex, ey);
            }
            out.push(stroke_path_cmd(p, round_stroke(sw), color));
        }
        ArrowShaftKind::None => {}
    }
}

fn emit_arrow_tail(
    arrow: &DiagramArrow,
    geom: &SolvedArrowGeometry,
    sw: f64,
    em: f64,
    color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    let (tx, ty) = eval_quad_tangent(geom.start, geom.control, geom.end, 0.0);
    // Left-of-travel unit normal `(ty, -tx)`.
    let nx = ty;
    let ny = -tx;
    let tail_sz = (em * 0.24).clamp(3.0, 6.5);

    match arrow.tail {
        ArrowTailKind::None => {}
        ArrowTailKind::Bar => {
            let x1 = geom.start.0 + nx * tail_sz;
            let y1 = geom.start.1 + ny * tail_sz;
            let x2 = geom.start.0 - nx * tail_sz;
            let y2 = geom.start.1 - ny * tail_sz;
            out.push(stroke_line_cmd(
                x1,
                y1,
                x2,
                y2,
                round_stroke(sw),
                color,
                BorderLineStyle::Solid,
            ));
        }
        ArrowTailKind::HookLeft | ArrowTailKind::HookRight => {
            let sign = if arrow.tail == ArrowTailKind::HookLeft {
                1.0
            } else {
                -1.0
            };
            let r = (tail_sz * 0.55).clamp(1.8, 3.8);
            // Semicircle curving away from travel direction then back onto shaft start.
            let p0 = geom.start;
            let p_end = (p0.0 + nx * (2.0 * r * sign), p0.1 + ny * (2.0 * r * sign));
            let c1 = (p0.0 - tx * (1.35 * r), p0.1 - ty * (1.35 * r));
            let c2 = (p_end.0 - tx * (1.35 * r), p_end.1 - ty * (1.35 * r));
            let mut p = VectorPath::new();
            p.move_to(p0.0, p0.1)
                .cubic_to(c1.0, c1.1, c2.0, c2.1, p_end.0, p_end.1);
            out.push(stroke_path_cmd(p, round_stroke(sw), color));
        }
        ArrowTailKind::Tail => {
            // Split V-tail pointing forward into the shaft (`>--->`).
            let wing_len = tail_sz * 1.1;
            let half_w = tail_sz * 0.72;
            let apex = (
                geom.start.0 + tx * wing_len * 0.5,
                geom.start.1 + ty * wing_len * 0.5,
            );
            let w1 = (
                geom.start.0 - tx * wing_len * 0.5 + nx * half_w,
                geom.start.1 - ty * wing_len * 0.5 + ny * half_w,
            );
            let w2 = (
                geom.start.0 - tx * wing_len * 0.5 - nx * half_w,
                geom.start.1 - ty * wing_len * 0.5 - ny * half_w,
            );
            let mut p = VectorPath::new();
            p.move_to(w1.0, w1.1)
                .line_to(apex.0, apex.1)
                .line_to(w2.0, w2.1);
            out.push(stroke_path_cmd(p, round_stroke(sw), color));
        }
        ArrowTailKind::ReverseHead => {
            let head_len = (em * 0.34).clamp(4.5, 9.0);
            let head_half_w = head_len * 0.45;
            let _ = emit_single_arrowhead(
                geom.start,
                (-tx, -ty),
                head_len,
                head_half_w,
                arrow.shaft == ArrowShaftKind::Double,
                sw,
                color,
                out,
            );
        }
    }
}

fn emit_arrow_head(
    arrow: &DiagramArrow,
    geom: &SolvedArrowGeometry,
    sw: f64,
    em: f64,
    color: PaintColor,
    out: &mut Vec<PaintCommand>,
) -> Vec<(f64, f64)> {
    if arrow.head == ArrowHeadKind::None || arrow.shaft == ArrowShaftKind::Equals {
        return Vec::new();
    }
    let (tx, ty) = eval_quad_tangent(geom.start, geom.control, geom.end, 1.0);
    let is_double = arrow.shaft == ArrowShaftKind::Double;
    let head_len = if is_double {
        (em * 0.42).clamp(5.5, 11.0)
    } else {
        (em * 0.36).clamp(4.8, 9.5)
    };
    let head_half_w = if is_double {
        head_len * 0.56
    } else {
        head_len * 0.44
    };

    match arrow.head {
        ArrowHeadKind::Standard => emit_single_arrowhead(
            geom.end,
            (tx, ty),
            head_len,
            head_half_w,
            is_double,
            sw,
            color,
            out,
        ),
        ArrowHeadKind::TwoHead => {
            let mut pts = emit_single_arrowhead(
                geom.end,
                (tx, ty),
                head_len,
                head_half_w,
                is_double,
                sw,
                color,
                out,
            );
            let back = (
                geom.end.0 - tx * head_len * 0.68,
                geom.end.1 - ty * head_len * 0.68,
            );
            pts.extend(emit_single_arrowhead(
                back,
                (tx, ty),
                head_len,
                head_half_w,
                is_double,
                sw,
                color,
                out,
            ));
            pts
        }
        ArrowHeadKind::HarpoonUp | ArrowHeadKind::HarpoonDown => {
            let sign = if arrow.head == ArrowHeadKind::HarpoonUp {
                1.0
            } else {
                -1.0
            };
            let nx = ty * sign;
            let ny = -tx * sign;
            let wing = (
                geom.end.0 - tx * head_len + nx * head_half_w,
                geom.end.1 - ty * head_len + ny * head_half_w,
            );
            let mut p = VectorPath::new();
            p.move_to(geom.end.0, geom.end.1).line_to(wing.0, wing.1);
            out.push(stroke_path_cmd(p, round_stroke(sw), color));
            vec![geom.end, wing]
        }
        ArrowHeadKind::None => Vec::new(),
    }
}

/// Emit one precision barbed arrowhead (filled stealth for single shafts, crisp chevron for double).
#[allow(clippy::too_many_arguments)]
fn emit_single_arrowhead(
    tip: (f64, f64),
    dir: (f64, f64),
    len: f64,
    half_w: f64,
    is_double_chevron: bool,
    sw: f64,
    color: PaintColor,
    out: &mut Vec<PaintCommand>,
) -> Vec<(f64, f64)> {
    let (tx, ty) = dir;
    let nx = ty;
    let ny = -tx;

    let left_wing = (
        tip.0 - tx * len + nx * half_w,
        tip.1 - ty * len + ny * half_w,
    );
    let right_wing = (
        tip.0 - tx * len - nx * half_w,
        tip.1 - ty * len - ny * half_w,
    );

    if is_double_chevron {
        let mut p = VectorPath::new();
        p.move_to(left_wing.0, left_wing.1)
            .line_to(tip.0, tip.1)
            .line_to(right_wing.0, right_wing.1);
        out.push(stroke_path_cmd(p, round_stroke(sw * 1.05), color));
        vec![left_wing, tip, right_wing]
    } else {
        let notch = (tip.0 - tx * (len * 0.72), tip.1 - ty * (len * 0.72));
        let mut p = VectorPath::new();
        p.move_to(tip.0, tip.1)
            .line_to(left_wing.0, left_wing.1)
            .line_to(notch.0, notch.1)
            .line_to(right_wing.0, right_wing.1)
            .close();
        out.push(fill_path_cmd(p, color));
        vec![tip, left_wing, notch, right_wing]
    }
}

/// Place a label cleanly beside or centered on an arrow without intersecting the shaft.
#[allow(clippy::too_many_arguments)]
fn place_and_emit_arrow_label(
    lbox: &EqLayoutBox,
    geom: &SolvedArrowGeometry,
    side: ArrowLabelSide,
    pos_t: f64,
    bend_deg: f64,
    shaft_width: f64,
    whiteout_color: PaintColor,
    out: &mut Vec<PaintCommand>,
) -> RectPx {
    let t = if pos_t.is_finite() {
        pos_t.clamp(0.15, 0.85)
    } else {
        0.5
    };
    let anchor = eval_quad_point(geom.start, geom.control, geom.end, t);
    let (tx, ty) = eval_quad_tangent(geom.start, geom.control, geom.end, t);
    // Left-of-travel normal `(ty, -tx)` and right-of-travel normal `(-ty, tx)`.
    let left_n = (ty, -tx);
    let right_n = (-ty, tx);

    let w = sanitize_dim(lbox.width);
    let h = sanitize_dim(lbox.height);

    if side == ArrowLabelSide::Center {
        let pad = 2.5;
        let rect = make_rect(
            anchor.0 - w * 0.5 - pad,
            anchor.1 - h * 0.5 - pad,
            w + 2.0 * pad,
            h + 2.0 * pad,
        );
        out.push(fill_rect_cmd(rect, whiteout_color));
        out.extend(emit_layout_box_cmds(
            lbox,
            anchor.0 - w * 0.5,
            anchor.1 - h * 0.5,
        ));
        return rect;
    }

    // Choose unit normal pointing to the desired side.
    let normal = match side {
        ArrowLabelSide::Above => {
            // Prefer the normal with negative Y (upward in screen coordinates).
            if left_n.1 <= right_n.1 {
                left_n
            } else {
                right_n
            }
        }
        ArrowLabelSide::Below => {
            if left_n.1 >= right_n.1 {
                left_n
            } else {
                right_n
            }
        }
        ArrowLabelSide::Left => {
            if left_n.0 <= right_n.0 {
                left_n
            } else {
                right_n
            }
        }
        ArrowLabelSide::Right => {
            if left_n.0 >= right_n.0 {
                left_n
            } else {
                right_n
            }
        }
        ArrowLabelSide::Auto => {
            if bend_deg.abs() > 0.25 {
                // Place on convex exterior of bent curve.
                if bend_deg > 0.0 { left_n } else { right_n }
            } else if tx.abs() >= ty.abs() {
                // Predominantly horizontal: place above (y < 0).
                if left_n.1 <= right_n.1 {
                    left_n
                } else {
                    right_n
                }
            } else {
                // Predominantly vertical: place to the right (x > 0).
                if left_n.0 >= right_n.0 {
                    left_n
                } else {
                    right_n
                }
            }
        }
        ArrowLabelSide::Center => unreachable!(),
    };

    // Exact support distance of axis-aligned box `(w, h)` along `normal` guarantees zero shaft collision.
    let support_dist = 0.5 * (w * normal.0.abs() + h * normal.1.abs());
    let clearance = (shaft_width * 1.5 + 3.5).max(4.5);
    let dist = support_dist + clearance;
    let center_x = anchor.0 + normal.0 * dist;
    let center_y = anchor.1 + normal.1 * dist;
    let draw_x = center_x - w * 0.5;
    let draw_y = center_y - h * 0.5;

    out.extend(emit_layout_box_cmds(lbox, draw_x, draw_y));
    make_rect(draw_x, draw_y, w, h)
}
