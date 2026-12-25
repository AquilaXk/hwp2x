//! Clean-room Reingold-Tilford O(N) Tidy Tree Layout for Organizational Charts.
//!
//! Implements the linear-time Buchheim-Jünger-Leipert (2002) refinement of the Reingold-Tilford
//! tidy tree algorithm extended with:
//! - Variable per-node width & height support via exact left/right half-extent contour separation
//! - Dedicated assistant node sub-bands (`OrgNodeRole::Assistant`) guaranteed never to overlap
//!   siblings, parent levels, or neighboring subtrees
//! - Top-down (`OrgOrientation::TopDown`) and Left-to-Right (`OrgOrientation::LeftRight`) modes
//! - Crisp orthogonal elbow/bus connectors and rounded node cards emitted into `SceneLayerTree`

use crate::paint::{
    BlendMode, GroupMetadata, LayerNode, PaintBrush, PaintColor, PaintCommand, PaintPlane,
    SceneLayerTree, SemanticRole, StrokeStyle, Transform2D, VectorPath,
};
use crate::renderer::shapes::smartart::{
    SmartArtTheme, connector_stroke_style, emit_centered_label, emit_rounded_box, safe_rect,
    wrap_into_scene,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Primary growth direction of an organizational hierarchy chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrgOrientation {
    #[default]
    TopDown,
    LeftRight,
}

/// Structural role of a node within an organizational chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrgNodeRole {
    #[default]
    Standard,
    Assistant,
}

/// Recursive input node describing an organizational hierarchy tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgNode {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub role: OrgNodeRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<OrgNode>,
}

impl OrgNode {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            subtitle: None,
            role: OrgNodeRole::Standard,
            width: None,
            height: None,
            color: None,
            children: Vec::new(),
        }
    }

    pub fn assistant(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            role: OrgNodeRole::Assistant,
            ..Self::new(id, label)
        }
    }

    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn with_role(mut self, role: OrgNodeRole) -> Self {
        self.role = role;
        self
    }

    pub fn with_size(mut self, width: f64, height: f64) -> Self {
        self.width = Some(width.max(12.0));
        self.height = Some(height.max(12.0));
        self
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }

    pub fn with_children(mut self, children: Vec<OrgNode>) -> Self {
        self.children = children;
        self
    }

    pub fn add_child(mut self, child: OrgNode) -> Self {
        self.children.push(child);
        self
    }
}

/// Layout configuration parameters for Reingold-Tilford organizational charts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgChartConfig {
    pub orientation: OrgOrientation,
    pub node_width: f64,
    pub node_height: f64,
    pub sibling_gap: f64,
    pub subtree_gap: f64,
    pub level_gap: f64,
    pub assistant_gap_x: f64,
    pub assistant_gap_y: f64,
    pub padding: f64,
    pub corner_radius: f64,
}

impl Default for OrgChartConfig {
    fn default() -> Self {
        Self {
            orientation: OrgOrientation::TopDown,
            node_width: 132.0,
            node_height: 52.0,
            sibling_gap: 24.0,
            subtree_gap: 38.0,
            level_gap: 44.0,
            assistant_gap_x: 24.0,
            assistant_gap_y: 16.0,
            padding: 24.0,
            corner_radius: 8.0,
        }
    }
}

/// Resolved placement of a single organizational chart node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgNodePlacement {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub role: OrgNodeRole,
    pub depth: usize,
    pub rect: RectPx,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PaintColor>,
}

/// Resolved orthogonal elbow connector linking a parent node to a child or assistant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgConnector {
    pub from_id: String,
    pub to_id: String,
    pub is_assistant: bool,
    pub points: Vec<(f64, f64)>,
}

/// Complete geometric layout output of an organizational chart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgChartLayout {
    pub nodes: Vec<OrgNodePlacement>,
    pub connectors: Vec<OrgConnector>,
    pub bounds: RectPx,
}

/// Internal arena node for the O(N) Buchheim-Jünger-Leipert Reingold-Tilford pass.
struct RtNode {
    id: String,
    label: String,
    subtitle: Option<String>,
    role: OrgNodeRole,
    color: Option<PaintColor>,
    /// Physical box width (X) and height (Y).
    width: f64,
    height: f64,
    /// Extent along the hierarchy depth axis.
    depth_span: f64,
    /// Effective half-extents along the primary breadth axis (includes assistant overhang).
    left_ext: f64,
    right_ext: f64,
    /// Total extent along the depth axis occupied by this node's attached assistants.
    assistant_band_depth: f64,

    parent: Option<usize>,
    sibling_index: usize,
    depth: usize,
    children: Vec<usize>,
    assistants: Vec<AssistantSpec>,

    // Reingold-Tilford O(N) Buchheim state:
    prelim: f64,
    modifier: f64,
    thread: Option<usize>,
    ancestor: usize,
    change: f64,
    shift: f64,
    /// Final coordinate along the primary breadth axis.
    final_breadth: f64,
}

struct AssistantSpec {
    id: String,
    label: String,
    subtitle: Option<String>,
    color: Option<PaintColor>,
    width: f64,
    height: f64,
    breadth: f64,
    depth_span: f64,
}

/// Compute a zero-overlap O(N) Reingold-Tilford layout for an organizational chart.
pub fn layout_org_chart(root: &OrgNode, config: &OrgChartConfig) -> OrgChartLayout {
    let default_w = config.node_width.max(16.0);
    let default_h = config.node_height.max(16.0);
    let sibling_gap = config.sibling_gap.max(2.0);
    let subtree_gap = config.subtree_gap.max(sibling_gap);
    let level_gap = config.level_gap.max(8.0);
    let asst_gap_x = config.assistant_gap_x.max(4.0);
    let asst_gap_y = config.assistant_gap_y.max(4.0);
    let padding = config.padding.max(0.0);

    let mut arena: Vec<RtNode> = Vec::new();
    build_arena(
        root,
        None,
        0,
        0,
        config.orientation,
        default_w,
        default_h,
        asst_gap_x,
        asst_gap_y,
        &mut arena,
    );

    if arena.is_empty() {
        return OrgChartLayout {
            nodes: Vec::new(),
            connectors: Vec::new(),
            bounds: safe_rect(0.0, 0.0, padding * 2.0, padding * 2.0),
        };
    }

    // Pass 1: Bottom-up preliminary coordinate & contour separation (O(N)).
    first_walk(0, sibling_gap, subtree_gap, &mut arena);

    // Pass 2: Top-down modifier accumulation (O(N)).
    second_walk(0, -arena[0].prelim, &mut arena);

    // Compute per-depth level spans & dedicated assistant sub-bands so no two depths
    // or assistant bands can ever overlap vertically (TopDown) or horizontally (LeftRight).
    let max_depth = arena.iter().map(|n| n.depth).max().unwrap_or(0);
    let mut level_node_span = vec![0.0_f64; max_depth + 1];
    let mut level_asst_span = vec![0.0_f64; max_depth + 1];
    for node in &arena {
        let d = node.depth;
        level_node_span[d] = level_node_span[d].max(node.depth_span);
        level_asst_span[d] = level_asst_span[d].max(node.assistant_band_depth);
    }

    let mut level_depth_origin = vec![0.0_f64; max_depth + 1];
    let mut cursor_depth = padding;
    for d in 0..=max_depth {
        level_depth_origin[d] = cursor_depth;
        cursor_depth += level_node_span[d];
        if level_asst_span[d] > 0.0 {
            cursor_depth += level_asst_span[d];
        }
        if d < max_depth {
            cursor_depth += level_gap;
        }
    }
    let total_depth_extent = cursor_depth + padding;

    // Normalize breadth coordinates so leftmost edge (including any left_ext) starts at `padding`.
    let mut min_breadth = f64::INFINITY;
    let mut max_breadth = f64::NEG_INFINITY;
    for node in &arena {
        min_breadth = min_breadth.min(node.final_breadth - node.left_ext);
        max_breadth = max_breadth.max(node.final_breadth + node.right_ext);
    }
    let breadth_shift = padding - min_breadth;
    let total_breadth_extent = (max_breadth - min_breadth).max(0.0) + padding * 2.0;

    // Materialize exact RectPx for every standard node and assistant node.
    let mut placements: Vec<OrgNodePlacement> = Vec::with_capacity(arena.len());
    let mut primary_rects: Vec<RectPx> = vec![safe_rect(0.0, 0.0, 0.0, 0.0); arena.len()];
    let mut assistant_rects: Vec<Vec<(String, RectPx)>> = vec![Vec::new(); arena.len()];

    for (idx, node) in arena.iter().enumerate() {
        let b_center = node.final_breadth + breadth_shift;
        let d_start = level_depth_origin[node.depth];
        // Center smaller nodes within their level band along the depth axis.
        let d_offset = (level_node_span[node.depth] - node.depth_span) * 0.5;
        let rect = match config.orientation {
            OrgOrientation::TopDown => safe_rect(
                b_center - node.width * 0.5,
                d_start + d_offset,
                node.width,
                node.height,
            ),
            OrgOrientation::LeftRight => safe_rect(
                d_start + d_offset,
                b_center - node.height * 0.5,
                node.width,
                node.height,
            ),
        };
        primary_rects[idx] = rect;
        placements.push(OrgNodePlacement {
            id: node.id.clone(),
            label: node.label.clone(),
            subtitle: node.subtitle.clone(),
            role: node.role,
            depth: node.depth,
            rect,
            color: node.color,
        });

        // Place attached assistant nodes cleanly inside depth `node.depth`'s dedicated assistant sub-band.
        let mut asst_depth_cursor = d_start + level_node_span[node.depth] + asst_gap_y;
        for asst in &node.assistants {
            let arect = match config.orientation {
                OrgOrientation::TopDown => safe_rect(
                    b_center + asst_gap_x,
                    asst_depth_cursor,
                    asst.width,
                    asst.height,
                ),
                OrgOrientation::LeftRight => safe_rect(
                    asst_depth_cursor,
                    b_center + asst_gap_x,
                    asst.width,
                    asst.height,
                ),
            };
            asst_depth_cursor += asst.depth_span + asst_gap_y;
            assistant_rects[idx].push((asst.id.clone(), arect));
            placements.push(OrgNodePlacement {
                id: asst.id.clone(),
                label: asst.label.clone(),
                subtitle: asst.subtitle.clone(),
                role: OrgNodeRole::Assistant,
                depth: node.depth,
                rect: arect,
                color: asst.color,
            });
        }
    }

    // Build crisp orthogonal elbow connectors for parent->assistant and parent->children edges.
    let mut connectors: Vec<OrgConnector> = Vec::new();
    for (idx, node) in arena.iter().enumerate() {
        let prect = primary_rects[idx];

        // Assistant elbow connectors off the parent's outgoing stem.
        for (asst_id, arect) in &assistant_rects[idx] {
            let pts = match config.orientation {
                OrgOrientation::TopDown => {
                    let stem_x = prect.x + prect.width * 0.5;
                    let start_y = prect.y + prect.height;
                    let mid_y = arect.y + arect.height * 0.5;
                    vec![(stem_x, start_y), (stem_x, mid_y), (arect.x, mid_y)]
                }
                OrgOrientation::LeftRight => {
                    let start_x = prect.x + prect.width;
                    let stem_y = prect.y + prect.height * 0.5;
                    let mid_x = arect.x + arect.width * 0.5;
                    vec![(start_x, stem_y), (mid_x, stem_y), (mid_x, arect.y)]
                }
            };
            connectors.push(OrgConnector {
                from_id: node.id.clone(),
                to_id: asst_id.clone(),
                is_assistant: true,
                points: pts,
            });
        }

        // Standard child orthogonal bus connectors.
        if !node.children.is_empty() {
            let child_depth = node.depth + 1;
            let bus_coord = level_depth_origin[child_depth] - level_gap * 0.5;
            for &cidx in &node.children {
                let crect = primary_rects[cidx];
                let pts = match config.orientation {
                    OrgOrientation::TopDown => {
                        let px = prect.x + prect.width * 0.5;
                        let py = prect.y + prect.height;
                        let cx = crect.x + crect.width * 0.5;
                        let cy = crect.y;
                        if (px - cx).abs() <= 1e-6 {
                            vec![(px, py), (cx, cy)]
                        } else {
                            vec![(px, py), (px, bus_coord), (cx, bus_coord), (cx, cy)]
                        }
                    }
                    OrgOrientation::LeftRight => {
                        let px = prect.x + prect.width;
                        let py = prect.y + prect.height * 0.5;
                        let cx = crect.x;
                        let cy = crect.y + crect.height * 0.5;
                        if (py - cy).abs() <= 1e-6 {
                            vec![(px, py), (cx, cy)]
                        } else {
                            vec![(px, py), (bus_coord, py), (bus_coord, cy), (cx, cy)]
                        }
                    }
                };
                connectors.push(OrgConnector {
                    from_id: node.id.clone(),
                    to_id: arena[cidx].id.clone(),
                    is_assistant: false,
                    points: pts,
                });
            }
        }
    }

    let bounds = match config.orientation {
        OrgOrientation::TopDown => safe_rect(0.0, 0.0, total_breadth_extent, total_depth_extent),
        OrgOrientation::LeftRight => safe_rect(0.0, 0.0, total_depth_extent, total_breadth_extent),
    };

    OrgChartLayout {
        nodes: placements,
        connectors,
        bounds,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_arena(
    node: &OrgNode,
    parent: Option<usize>,
    sibling_index: usize,
    depth: usize,
    orientation: OrgOrientation,
    default_w: f64,
    default_h: f64,
    asst_gap_x: f64,
    asst_gap_y: f64,
    arena: &mut Vec<RtNode>,
) -> usize {
    let idx = arena.len();
    let width = node.width.unwrap_or(default_w).max(12.0);
    let height = node.height.unwrap_or(default_h).max(12.0);
    let (breadth, depth_span) = match orientation {
        OrgOrientation::TopDown => (width, height),
        OrgOrientation::LeftRight => (height, width),
    };

    // Separate leaf assistant nodes into dedicated assistant sub-band specs.
    // Assistant nodes that themselves own subtrees are laid out as standard RT children
    // while retaining `OrgNodeRole::Assistant` styling so their subtrees also guarantee zero overlap.
    let mut assistants = Vec::new();
    let mut standard_children_refs: Vec<&OrgNode> = Vec::new();
    for child in &node.children {
        if child.role == OrgNodeRole::Assistant && child.children.is_empty() {
            let aw = child.width.unwrap_or(default_w * 0.92).max(12.0);
            let ah = child.height.unwrap_or(default_h * 0.88).max(12.0);
            let (ab, ad) = match orientation {
                OrgOrientation::TopDown => (aw, ah),
                OrgOrientation::LeftRight => (ah, aw),
            };
            assistants.push(AssistantSpec {
                id: child.id.clone(),
                label: child.label.clone(),
                subtitle: child.subtitle.clone(),
                color: child.color,
                width: aw,
                height: ah,
                breadth: ab,
                depth_span: ad,
            });
        } else {
            standard_children_refs.push(child);
        }
    }

    let max_asst_breadth = assistants.iter().map(|a| a.breadth).fold(0.0_f64, f64::max);
    let assistant_band_depth = if assistants.is_empty() {
        0.0
    } else {
        assistants.iter().map(|a| a.depth_span + asst_gap_y).sum()
    };

    let left_ext = breadth * 0.5;
    let right_ext = if assistants.is_empty() {
        breadth * 0.5
    } else {
        (breadth * 0.5).max(asst_gap_x + max_asst_breadth)
    };

    arena.push(RtNode {
        id: node.id.clone(),
        label: node.label.clone(),
        subtitle: node.subtitle.clone(),
        role: node.role,
        color: node.color,
        width,
        height,
        depth_span,
        left_ext,
        right_ext,
        assistant_band_depth,
        parent,
        sibling_index,
        depth,
        children: Vec::with_capacity(standard_children_refs.len()),
        assistants,
        prelim: 0.0,
        modifier: 0.0,
        thread: None,
        ancestor: idx,
        change: 0.0,
        shift: 0.0,
        final_breadth: 0.0,
    });

    let mut child_indices = Vec::with_capacity(standard_children_refs.len());
    for (ci, child_ref) in standard_children_refs.into_iter().enumerate() {
        let cidx = build_arena(
            child_ref,
            Some(idx),
            ci,
            depth + 1,
            orientation,
            default_w,
            default_h,
            asst_gap_x,
            asst_gap_y,
            arena,
        );
        child_indices.push(cidx);
    }
    arena[idx].children = child_indices;
    idx
}

#[inline]
fn left_sibling(arena: &[RtNode], v: usize) -> Option<usize> {
    let p = arena[v].parent?;
    let si = arena[v].sibling_index;
    if si > 0 {
        Some(arena[p].children[si - 1])
    } else {
        None
    }
}

#[inline]
fn first_sibling(arena: &[RtNode], v: usize) -> usize {
    if let Some(p) = arena[v].parent {
        arena[p].children[0]
    } else {
        v
    }
}

#[inline]
fn next_left(arena: &[RtNode], v: usize) -> Option<usize> {
    arena[v].children.first().copied().or(arena[v].thread)
}

#[inline]
fn next_right(arena: &[RtNode], v: usize) -> Option<usize> {
    arena[v].children.last().copied().or(arena[v].thread)
}

#[inline]
fn separation(
    arena: &[RtNode],
    left: usize,
    right: usize,
    sibling_gap: f64,
    subtree_gap: f64,
) -> f64 {
    let gap = if arena[left].parent == arena[right].parent {
        sibling_gap
    } else {
        subtree_gap
    };
    arena[left].right_ext + arena[right].left_ext + gap
}

fn first_walk(v: usize, sibling_gap: f64, subtree_gap: f64, arena: &mut [RtNode]) {
    if arena[v].children.is_empty() {
        if let Some(w) = left_sibling(arena, v) {
            arena[v].prelim = arena[w].prelim + separation(arena, w, v, sibling_gap, subtree_gap);
        } else {
            arena[v].prelim = 0.0;
        }
        return;
    }

    let child_count = arena[v].children.len();
    let mut default_ancestor = arena[v].children[0];
    for ci in 0..child_count {
        let w = arena[v].children[ci];
        first_walk(w, sibling_gap, subtree_gap, arena);
        default_ancestor = apportion(w, default_ancestor, sibling_gap, subtree_gap, arena);
    }
    execute_shifts(v, arena);

    let first_child = arena[v].children[0];
    let last_child = arena[v].children[child_count - 1];
    let midpoint = 0.5 * (arena[first_child].prelim + arena[last_child].prelim);

    if let Some(w) = left_sibling(arena, v) {
        arena[v].prelim = arena[w].prelim + separation(arena, w, v, sibling_gap, subtree_gap);
        arena[v].modifier = arena[v].prelim - midpoint;
    } else {
        arena[v].prelim = midpoint;
    }
}

fn apportion(
    v: usize,
    mut default_ancestor: usize,
    sibling_gap: f64,
    subtree_gap: f64,
    arena: &mut [RtNode],
) -> usize {
    let Some(w) = left_sibling(arena, v) else {
        return default_ancestor;
    };

    let mut vir = v;
    let mut vor = v;
    let mut vil = w;
    let mut vol = first_sibling(arena, v);

    let mut sir = arena[vir].modifier;
    let mut sor = arena[vor].modifier;
    let mut sil = arena[vil].modifier;
    let mut sol = arena[vol].modifier;

    while let (Some(n_vil), Some(n_vir), Some(n_vol), Some(n_vor)) = (
        next_right(arena, vil),
        next_left(arena, vir),
        next_left(arena, vol),
        next_right(arena, vor),
    ) {
        vil = n_vil;
        vir = n_vir;
        vol = n_vol;
        vor = n_vor;
        arena[vor].ancestor = v;

        let sep = separation(arena, vil, vir, sibling_gap, subtree_gap);
        let shift = (arena[vil].prelim + sil) - (arena[vir].prelim + sir) + sep;
        if shift > 0.0 {
            let anc = ancestor_of(arena, vil, v, default_ancestor);
            move_subtree(anc, v, shift, arena);
            sir += shift;
            sor += shift;
        }

        sil += arena[vil].modifier;
        sir += arena[vir].modifier;
        sol += arena[vol].modifier;
        sor += arena[vor].modifier;
    }

    if let Some(nr_vil) = next_right(arena, vil)
        && next_right(arena, vor).is_none()
    {
        arena[vor].thread = Some(nr_vil);
        arena[vor].modifier += sil - sor;
    }
    if let Some(nl_vir) = next_left(arena, vir)
        && next_left(arena, vol).is_none()
    {
        arena[vol].thread = Some(nl_vir);
        arena[vol].modifier += sir - sol;
        default_ancestor = v;
    }

    default_ancestor
}

#[inline]
fn ancestor_of(arena: &[RtNode], vil: usize, v: usize, default_ancestor: usize) -> usize {
    let cand = arena[vil].ancestor;
    if arena[cand].parent == arena[v].parent {
        cand
    } else {
        default_ancestor
    }
}

fn move_subtree(wl: usize, wr: usize, shift: f64, arena: &mut [RtNode]) {
    let subtrees = arena[wr]
        .sibling_index
        .saturating_sub(arena[wl].sibling_index)
        .max(1) as f64;
    arena[wr].change -= shift / subtrees;
    arena[wr].shift += shift;
    arena[wl].change += shift / subtrees;
    arena[wr].prelim += shift;
    arena[wr].modifier += shift;
}

fn execute_shifts(v: usize, arena: &mut [RtNode]) {
    let mut shift = 0.0;
    let mut change = 0.0;
    let child_count = arena[v].children.len();
    for ci in (0..child_count).rev() {
        let w = arena[v].children[ci];
        arena[w].prelim += shift;
        arena[w].modifier += shift;
        change += arena[w].change;
        shift += arena[w].shift + change;
    }
}

fn second_walk(v: usize, mod_sum: f64, arena: &mut [RtNode]) {
    arena[v].final_breadth = arena[v].prelim + mod_sum;
    let child_mod = mod_sum + arena[v].modifier;
    let child_count = arena[v].children.len();
    for ci in 0..child_count {
        let w = arena[v].children[ci];
        second_walk(w, child_mod, arena);
    }
}

/// Emit Paint IR v2 [`SceneLayerTree`] for a precomputed [`OrgChartLayout`].
pub fn emit_org_chart_scene(
    layout: &OrgChartLayout,
    config: &OrgChartConfig,
    theme: &SmartArtTheme,
) -> SceneLayerTree {
    let mut connector_cmds = Vec::with_capacity(layout.connectors.len());
    let conn_stroke = connector_stroke_style(theme.connector_width);
    let asst_stroke = StrokeStyle::dashed(theme.connector_width.max(1.0), vec![4.0, 3.0]);

    for conn in &layout.connectors {
        if conn.points.len() < 2 {
            continue;
        }
        let path = VectorPath::from_polygon(&conn.points, false);
        connector_cmds.push(PaintCommand::StrokePath {
            path,
            stroke: if conn.is_assistant {
                asst_stroke.clone()
            } else {
                conn_stroke.clone()
            },
            color: theme.connector_color,
        });
    }

    let mut box_cmds = Vec::with_capacity(layout.nodes.len() * 4);
    let border_stroke = StrokeStyle::solid(theme.border_width);

    for node in &layout.nodes {
        let base_color = node
            .color
            .unwrap_or_else(|| theme.color_for_index(node.depth));
        let fill_color = if node.role == OrgNodeRole::Assistant {
            base_color.lighten(0.32)
        } else {
            base_color
        };
        let stroke_color = if node.role == OrgNodeRole::Assistant {
            base_color.darken(0.12)
        } else {
            theme.border_color
        };

        // Subtle drop shadow behind each org node card.
        let shadow_rect = safe_rect(
            node.rect.x + 1.5,
            node.rect.y + 2.0,
            node.rect.width,
            node.rect.height,
        );
        emit_rounded_box(
            shadow_rect,
            config.corner_radius,
            PaintBrush::solid(PaintColor::rgba(15, 23, 42, 32)),
            None,
            &mut box_cmds,
        );

        emit_rounded_box(
            node.rect,
            config.corner_radius,
            PaintBrush::solid(fill_color),
            Some((border_stroke.clone(), stroke_color)),
            &mut box_cmds,
        );

        let text_color = theme.contrasting_text_color(fill_color);
        emit_centered_label(
            node.rect,
            &node.label,
            node.subtitle.as_deref(),
            theme,
            text_color,
            true,
            &mut box_cmds,
        );
    }

    let conn_layer = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Shape),
            label: Some("org-connectors".to_string()),
            z_order: 0,
            ..GroupMetadata::default()
        }),
        children: vec![LayerNode::leaf(connector_cmds)],
    };
    let node_layer = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Shape),
            label: Some("org-nodes".to_string()),
            z_order: 1,
            ..GroupMetadata::default()
        }),
        children: vec![LayerNode::leaf(box_cmds)],
    };

    wrap_into_scene(
        layout.bounds.width.max(1.0),
        layout.bounds.height.max(1.0),
        "smartart-org-chart",
        vec![conn_layer, node_layer],
    )
}

/// Lay out an organizational chart and emit it directly into a [`SceneLayerTree`].
pub fn render_org_chart_to_scene(
    root: &OrgNode,
    config: &OrgChartConfig,
    theme: &SmartArtTheme,
) -> (OrgChartLayout, SceneLayerTree) {
    let layout = layout_org_chart(root, config);
    let scene = emit_org_chart_scene(&layout, config, theme);
    (layout, scene)
}

/// Lay out an organizational chart and fit it cleanly inside `target_bounds` via an affine transform.
pub fn render_org_chart_in_bounds(
    root: &OrgNode,
    config: &OrgChartConfig,
    target_bounds: RectPx,
    theme: &SmartArtTheme,
) -> SceneLayerTree {
    let layout = layout_org_chart(root, config);
    let raw_scene = emit_org_chart_scene(&layout, config, theme);
    let page_w = (target_bounds.x + target_bounds.width).max(1.0);
    let page_h = (target_bounds.y + target_bounds.height).max(1.0);
    let src_w = layout.bounds.width.max(1.0);
    let src_h = layout.bounds.height.max(1.0);
    let scale = (target_bounds.width / src_w)
        .min(target_bounds.height / src_h)
        .clamp(0.05, 10.0);
    let offset_x = target_bounds.x + (target_bounds.width - src_w * scale) * 0.5;
    let offset_y = target_bounds.y + (target_bounds.height - src_h * scale) * 0.5;
    let xform =
        Transform2D::translate(offset_x, offset_y).compose(&Transform2D::scale(scale, scale));

    let inner_nodes = raw_scene
        .plane(PaintPlane::FlowContent)
        .map(|p| p.nodes.clone())
        .unwrap_or_default();

    let fitted_group = LayerNode::Group {
        transform: Some(xform),
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Shape),
            label: Some("smartart-org-chart-fitted".to_string()),
            ..GroupMetadata::default()
        }),
        children: inner_nodes,
    };

    let mut out = SceneLayerTree::new(0, page_w, page_h);
    out.push_node(PaintPlane::FlowContent, fitted_group);
    out
}
