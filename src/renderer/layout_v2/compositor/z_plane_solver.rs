//! Deterministic topological + numeric z-order solver and 2D spatial overlap/occlusion culler.
//!
//! Responsibilities:
//! - Maps floating object wrap placements (`BehindText`, `InFrontOfText`, `Square`, `Tight`,
//!   `TopAndBottom`, `Through`) onto canonical 12-plane [`CompositionPlane`] targets.
//! - Flattens nested shape groups (both inline `children` trees and `parent_group_id` graphs)
//!   with affine transform composition, opacity multiplication, clip propagation, and group
//!   container z-order/plane inheritance.
//! - Resolves intra-plane ordering constraints using a deterministic Kahn min-heap topological
//!   sorter keyed by `(plane, effective_z, anchor, id)` with deterministic cycle-breaking.
//! - Runs an X-axis sweepline AABB overlap detector (`O((N + K) log N)` on sparse pages) and an
//!   exact 2D opaque-occluder union coverage solver (X-coordinate compression + vertical interval
//!   sweep) to eliminate fully occluded lower objects before Paint IR emission.

use crate::paint::{BlendMode, ClipShape, PaintBrush, PaintCommand, SemanticRole, Transform2D};
use crate::renderer::layout_v2::compositor::{
    CompositionPlane, rect_area, rect_bottom, rect_contains_rect, rect_intersect, rect_is_empty,
    rect_is_valid, rect_px, rect_right,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

/// Floating object text-wrap classification determining default plane routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FloatWrapPlacement {
    /// Drawn behind body text (`CompositionPlane::BodyBehindFloats`).
    BehindText,
    /// Drawn in front of body text (`CompositionPlane::BodyFrontFloats`).
    #[default]
    InFrontOfText,
    /// Square text wrap participating alongside body text (`CompositionPlane::BodyTextAndTables`
    /// or `BodyFrontFloats` when elevated).
    Square,
    /// Tight contour text wrap (`CompositionPlane::BodyTextAndTables`).
    Tight,
    /// Top-and-bottom exclusive horizontal band wrap (`CompositionPlane::BodyTextAndTables`).
    TopAndBottom,
    /// Through-contour text wrap (`CompositionPlane::BodyTextAndTables`).
    Through,
}

impl FloatWrapPlacement {
    /// Default 12-plane target for this wrap placement when no explicit override is given.
    pub const fn default_plane(self) -> CompositionPlane {
        match self {
            Self::BehindText => CompositionPlane::BodyBehindFloats,
            Self::InFrontOfText => CompositionPlane::BodyFrontFloats,
            Self::Square | Self::Tight | Self::TopAndBottom | Self::Through => {
                CompositionPlane::BodyTextAndTables
            }
        }
    }

    /// True if this placement floats above or below text without displacing body line boxes.
    pub const fn is_non_displacing_overlay(self) -> bool {
        matches!(self, Self::BehindText | Self::InFrontOfText)
    }
}

/// Logical document anchor position used for deterministic tie-breaking when z-orders match.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub struct AnchorOrder {
    pub paragraph_index: u32,
    pub run_index: u32,
    pub char_offset: u32,
    pub sequence_in_anchor: u32,
}

impl AnchorOrder {
    pub const fn new(
        paragraph_index: u32,
        run_index: u32,
        char_offset: u32,
        sequence_in_anchor: u32,
    ) -> Self {
        Self {
            paragraph_index,
            run_index,
            char_offset,
            sequence_in_anchor,
        }
    }
}

/// Semantic origin of an explicit topological ordering constraint between two floating items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConstraintReason {
    #[default]
    ExplicitDependency,
    GroupContainment,
    CaptionFollowsTarget,
    ConnectorFollowsEndpoint,
    CalloutAboveAnchor,
}

/// Directed constraint requiring `before_id` to paint strictly before `after_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZOrderConstraint {
    pub before_id: u64,
    pub after_id: u64,
    #[serde(default)]
    pub reason: ConstraintReason,
}

impl ZOrderConstraint {
    pub const fn new(before_id: u64, after_id: u64, reason: ConstraintReason) -> Self {
        Self {
            before_id,
            after_id,
            reason,
        }
    }
}

/// Input floating object or shape group container submitted to [`ZPlaneSolver`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FloatingObjectInput {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_group_id: Option<u64>,
    #[serde(default)]
    pub is_group_container: bool,
    #[serde(default)]
    pub local_z: i32,
    /// When `true` and attached to a parent group, inherits the parent group's base z-order
    /// and plane while ordering relative to siblings via `local_z`.
    #[serde(default = "default_true")]
    pub inherit_parent_z: bool,
    #[serde(default)]
    pub wrap_placement: FloatWrapPlacement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plane_override: Option<CompositionPlane>,
    #[serde(default)]
    pub anchor: AnchorOrder,
    pub bounds: RectPx,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_transform: Option<Transform2D>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<ClipShape>,
    #[serde(default = "default_opacity_one")]
    pub opacity: f32,
    #[serde(default)]
    pub blend_mode: BlendMode,
    /// Optional explicit opaque coverage rectangle in local coordinates. When `None`, the solver
    /// inspects `commands` to infer opaque solid fills automatically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cover_rect: Option<RectPx>,
    #[serde(default)]
    pub commands: Vec<PaintCommand>,
    /// Nested child shapes owned directly by this container.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<FloatingObjectInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<SemanticRole>,
    #[serde(default)]
    pub editor_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

const fn default_true() -> bool {
    true
}

const fn default_opacity_one() -> f32 {
    1.0
}

impl FloatingObjectInput {
    /// Construct a leaf floating object with sensible defaults.
    pub fn new(
        id: u64,
        wrap_placement: FloatWrapPlacement,
        local_z: i32,
        bounds: RectPx,
        commands: Vec<PaintCommand>,
    ) -> Self {
        Self {
            id,
            parent_group_id: None,
            is_group_container: false,
            local_z,
            inherit_parent_z: true,
            wrap_placement,
            plane_override: None,
            anchor: AnchorOrder::default(),
            bounds,
            local_transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            opaque_cover_rect: None,
            commands,
            children: Vec::new(),
            role: Some(SemanticRole::Shape),
            editor_only: false,
            label: None,
        }
    }

    /// Construct a group container node holding child shapes.
    pub fn group(
        id: u64,
        wrap_placement: FloatWrapPlacement,
        local_z: i32,
        bounds: RectPx,
        children: Vec<FloatingObjectInput>,
    ) -> Self {
        Self {
            id,
            parent_group_id: None,
            is_group_container: true,
            local_z,
            inherit_parent_z: true,
            wrap_placement,
            plane_override: None,
            anchor: AnchorOrder::default(),
            bounds,
            local_transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            opaque_cover_rect: None,
            commands: Vec::new(),
            children,
            role: Some(SemanticRole::Shape),
            editor_only: false,
            label: None,
        }
    }

    pub fn with_anchor(mut self, anchor: AnchorOrder) -> Self {
        self.anchor = anchor;
        self
    }

    pub fn with_parent(mut self, parent_group_id: u64) -> Self {
        self.parent_group_id = Some(parent_group_id);
        self
    }

    pub fn with_transform(mut self, transform: Transform2D) -> Self {
        self.local_transform = Some(transform);
        self
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    pub fn with_blend_mode(mut self, blend_mode: BlendMode) -> Self {
        self.blend_mode = blend_mode;
        self
    }

    pub fn with_plane_override(mut self, plane: CompositionPlane) -> Self {
        self.plane_override = Some(plane);
        self
    }

    pub fn with_opaque_cover_rect(mut self, rect: RectPx) -> Self {
        self.opaque_cover_rect = Some(rect);
        self
    }

    pub fn with_clip(mut self, clip: ClipShape) -> Self {
        self.clip = Some(clip);
        self
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }
}

/// Flattened, z-ordered, occlusion-evaluated floating item ready for Paint IR emission.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedFloatItem {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_group_id: Option<u64>,
    pub nesting_depth: usize,
    pub plane: CompositionPlane,
    /// Composite hierarchical z-key: `(group_z << 32) | local_z` or direct `local_z` for roots.
    pub effective_z: i64,
    pub group_z: i32,
    pub local_z: i32,
    pub anchor: AnchorOrder,
    pub world_bounds: RectPx,
    pub world_transform: Transform2D,
    pub effective_opacity: f32,
    pub blend_mode: BlendMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<ClipShape>,
    /// Axis-aligned opaque rectangle in world coordinates, if this item can occlude lower items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_rect: Option<RectPx>,
    pub occluded: bool,
    /// ID of the primary upper occluder if culled (for multi-occluder unions, the first coverer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occluded_by: Option<u64>,
    pub commands: Vec<PaintCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<SemanticRole>,
    pub editor_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Pair of resolved floating items whose world AABBs spatially overlap.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlapPair {
    pub lower_id: u64,
    pub upper_id: u64,
    pub intersection: RectPx,
    pub overlap_ratio_lower: f64,
}

/// Telemetry from [`ZPlaneSolver::solve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZPlaneSolverStats {
    pub total_input_nodes: usize,
    pub flattened_leaf_nodes: usize,
    pub max_group_depth: usize,
    pub constraints_applied: usize,
    pub cycles_broken: usize,
    pub overlap_pairs_detected: usize,
    pub occluded_items_culled: usize,
    pub opaque_occluders_evaluated: usize,
    pub estimated_commands_saved: usize,
}

/// Complete output of [`ZPlaneSolver::solve`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZPlaneSolution {
    /// All resolved items in final deterministic back-to-front paint order.
    pub items: Vec<ResolvedFloatItem>,
    /// IDs of items marked `occluded == true`.
    pub culled_ids: Vec<u64>,
    /// All spatially overlapping item pairs discovered by the 2D sweepline.
    pub overlap_pairs: Vec<OverlapPair>,
    pub stats: ZPlaneSolverStats,
    /// Any cyclic constraint edges `(before_id, after_id)` broken deterministically.
    pub broken_cycle_edges: Vec<(u64, u64)>,
    /// IDs of items referencing a missing or cyclic `parent_group_id`.
    pub unresolved_parents: Vec<u64>,
}

impl ZPlaneSolution {
    /// Iterate over visible (non-occluded) resolved items in paint order.
    pub fn visible_items(&self) -> impl Iterator<Item = &ResolvedFloatItem> {
        self.items.iter().filter(|item| !item.occluded)
    }
}

/// Configuration for [`ZPlaneSolver`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZPlaneSolverConfig {
    pub enable_occlusion_culling: bool,
    /// Geometric tolerance (in px) when testing whether occluders cover a target AABB.
    pub occlusion_eps_px: f64,
    /// Minimum covered area ratio (`0.0..=1.0`) required to consider an item occluded.
    /// Defaults to `0.9999` (exact full coverage within floating-point tolerance).
    pub occlusion_coverage_threshold: f64,
    /// Maximum allowed shape group nesting depth to guard against malformed cyclic hierarchies.
    pub max_group_depth: usize,
    /// Whether an opaque object on a higher [`CompositionPlane`] may occlude an object on a lower
    /// floating plane.
    pub allow_cross_plane_occlusion: bool,
}

impl Default for ZPlaneSolverConfig {
    fn default() -> Self {
        Self {
            enable_occlusion_culling: true,
            occlusion_eps_px: 1e-4,
            occlusion_coverage_threshold: 0.999_9,
            max_group_depth: 32,
            allow_cross_plane_occlusion: true,
        }
    }
}

/// Deterministic floating-plane z-order and 2D spatial occlusion solver.
#[derive(Debug, Clone, Default)]
pub struct ZPlaneSolver {
    config: ZPlaneSolverConfig,
}

impl ZPlaneSolver {
    pub fn new(config: ZPlaneSolverConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &ZPlaneSolverConfig {
        &self.config
    }

    /// Flatten nested shape groups, topologically + numerically sort all drawable items,
    /// detect 2D overlaps via X-sweepline, and cull fully occluded opaque-covered items.
    pub fn solve(
        &self,
        inputs: &[FloatingObjectInput],
        constraints: &[ZOrderConstraint],
    ) -> ZPlaneSolution {
        let mut solution = ZPlaneSolution::default();
        if inputs.is_empty() {
            return solution;
        }

        // Phase 1: Flatten inline children + parent_group_id hierarchy with inheritance.
        let mut flattened = self.flatten_hierarchy(inputs, &mut solution);
        solution.stats.flattened_leaf_nodes = flattened.len();
        if flattened.is_empty() {
            return solution;
        }

        // Phase 2: Deterministic topological + numeric z-order sort via Kahn min-heap.
        flattened = self.topological_z_sort(flattened, constraints, &mut solution);

        // Phase 3: 2D sweepline overlap detection.
        solution.overlap_pairs = detect_overlaps_sweepline(&flattened);
        solution.stats.overlap_pairs_detected = solution.overlap_pairs.len();

        // Phase 4: Front-to-back exact 2D opaque occluder union elimination.
        if self.config.enable_occlusion_culling {
            self.run_occlusion_culling(&mut flattened, &mut solution);
        }

        solution.items = flattened;
        solution
    }

    /// Flatten both inline `children` trees and flat `parent_group_id` references into a flat
    /// list of drawable [`ResolvedFloatItem`]s with fully composed transforms, clips, opacities,
    /// planes, and inherited group z-orders.
    fn flatten_hierarchy(
        &self,
        inputs: &[FloatingObjectInput],
        solution: &mut ZPlaneSolution,
    ) -> Vec<ResolvedFloatItem> {
        // First expand inline `children` into an indexed table of nodes with explicit parent links.
        let mut flat_nodes: Vec<FlatNodeRecord<'_>> = Vec::new();
        let mut id_to_idx: BTreeMap<u64, usize> = BTreeMap::new();

        fn collect_inline<'a>(
            node: &'a FloatingObjectInput,
            inline_parent: Option<u64>,
            out: &mut Vec<FlatNodeRecord<'a>>,
            id_map: &mut BTreeMap<u64, usize>,
        ) {
            let parent_id = node.parent_group_id.or(inline_parent);
            let idx = out.len();
            out.push(FlatNodeRecord {
                input: node,
                parent_id,
            });
            id_map.entry(node.id).or_insert(idx);
            for child in &node.children {
                collect_inline(child, Some(node.id), out, id_map);
            }
        }

        for item in inputs {
            collect_inline(item, None, &mut flat_nodes, &mut id_to_idx);
        }
        solution.stats.total_input_nodes = flat_nodes.len();

        // Resolve ancestry chain for each node (detecting missing parents & cycles safely).
        let mut resolved_items = Vec::new();
        let mut unresolved_set: BTreeSet<u64> = BTreeSet::new();

        for (idx, record) in flat_nodes.iter().enumerate() {
            let node = record.input;
            // Pure group containers with no direct commands do not emit a leaf item themselves.
            if node.is_group_container && node.commands.is_empty() {
                continue;
            }

            // Walk upward to root, recording chain [root, ..., parent, self].
            let mut chain_indices: Vec<usize> = vec![idx];
            let mut visited: BTreeSet<usize> = BTreeSet::new();
            visited.insert(idx);

            let mut cur_parent = record.parent_id;
            while let Some(pid) = cur_parent {
                if chain_indices.len() > self.config.max_group_depth {
                    unresolved_set.insert(node.id);
                    break;
                }
                if let Some(&pidx) = id_to_idx.get(&pid) {
                    if !visited.insert(pidx) {
                        // Cycle in parent_group_id chain — break deterministically.
                        unresolved_set.insert(node.id);
                        break;
                    }
                    chain_indices.push(pidx);
                    cur_parent = flat_nodes[pidx].parent_id;
                } else {
                    unresolved_set.insert(node.id);
                    break;
                }
            }
            chain_indices.reverse();

            let depth = chain_indices.len().saturating_sub(1);
            if depth > solution.stats.max_group_depth {
                solution.stats.max_group_depth = depth;
            }

            let root_record = flat_nodes[chain_indices[0]].input;
            let root_group_id = if depth > 0 {
                Some(root_record.id)
            } else {
                None
            };

            // Compose transform, opacity, blend mode, clip, plane, and effective z top-down.
            let mut world_transform = Transform2D::identity();
            let mut effective_opacity: f32 = 1.0;
            let mut effective_blend = BlendMode::Normal;
            let mut effective_clip: Option<ClipShape> = None;
            let mut inherited_plane = root_record
                .plane_override
                .unwrap_or_else(|| root_record.wrap_placement.default_plane());
            let mut inherited_group_z = root_record.local_z;
            let mut inherited_anchor = root_record.anchor;
            let mut any_editor_only = false;

            for &cidx in &chain_indices {
                let cnode = flat_nodes[cidx].input;
                if let Some(t) = cnode.local_transform
                    && t.is_finite()
                {
                    world_transform = world_transform.compose(&t);
                }
                let op = if cnode.opacity.is_finite() {
                    cnode.opacity.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                effective_opacity = (effective_opacity * op).clamp(0.0, 1.0);
                if cnode.blend_mode != BlendMode::Normal {
                    effective_blend = cnode.blend_mode;
                }
                if let Some(ref clip) = cnode.clip {
                    effective_clip = Some(intersect_or_replace_clip(effective_clip.as_ref(), clip));
                }
                if cnode.editor_only {
                    any_editor_only = true;
                }
                if cidx == idx {
                    // Leaf node: override plane/z only if it does not inherit from parent group.
                    if depth == 0 || !cnode.inherit_parent_z {
                        inherited_plane = cnode
                            .plane_override
                            .unwrap_or_else(|| cnode.wrap_placement.default_plane());
                        inherited_group_z = cnode.local_z;
                        inherited_anchor = cnode.anchor;
                    } else if let Some(explicit_plane) = cnode.plane_override {
                        inherited_plane = explicit_plane;
                    }
                }
            }

            let world_bounds = if rect_is_valid(node.bounds) {
                world_transform.transform_rect(node.bounds)
            } else {
                rect_px(0.0, 0.0, 0.0, 0.0)
            };

            let effective_z = if depth > 0 && node.inherit_parent_z {
                pack_hierarchical_z(inherited_group_z, node.local_z)
            } else {
                pack_hierarchical_z(node.local_z, 0)
            };

            let anchor = if depth > 0 && node.inherit_parent_z {
                AnchorOrder {
                    paragraph_index: inherited_anchor.paragraph_index,
                    run_index: inherited_anchor.run_index,
                    char_offset: inherited_anchor.char_offset,
                    sequence_in_anchor: node.anchor.sequence_in_anchor,
                }
            } else {
                node.anchor
            };

            // Determine axis-aligned opaque cover rectangle if this item is fully opaque.
            let opaque_rect = compute_opaque_cover_rect(
                node,
                &world_transform,
                effective_opacity,
                effective_blend,
                effective_clip.as_ref(),
            );

            resolved_items.push(ResolvedFloatItem {
                id: node.id,
                root_group_id,
                nesting_depth: depth,
                plane: inherited_plane,
                effective_z,
                group_z: inherited_group_z,
                local_z: node.local_z,
                anchor,
                world_bounds,
                world_transform,
                effective_opacity,
                blend_mode: effective_blend,
                clip: effective_clip,
                opaque_rect,
                occluded: false,
                occluded_by: None,
                commands: node.commands.clone(),
                role: node.role,
                editor_only: any_editor_only,
                label: node.label.clone(),
            });
        }

        solution.unresolved_parents = unresolved_set.into_iter().collect();
        resolved_items
    }

    /// Deterministic Kahn min-heap topological sort preserving 12-plane total order and
    /// breaking ties via `(plane, effective_z, anchor, id)`.
    fn topological_z_sort(
        &self,
        items: Vec<ResolvedFloatItem>,
        constraints: &[ZOrderConstraint],
        solution: &mut ZPlaneSolution,
    ) -> Vec<ResolvedFloatItem> {
        let n = items.len();
        let mut id_to_idx: BTreeMap<u64, usize> = BTreeMap::new();
        for (idx, item) in items.iter().enumerate() {
            id_to_idx.entry(item.id).or_insert(idx);
        }

        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut indegree: Vec<usize> = vec![0; n];
        let mut edge_set: BTreeSet<(usize, usize)> = BTreeSet::new();

        for c in constraints {
            if c.before_id == c.after_id {
                continue;
            }
            let (Some(&u), Some(&v)) = (id_to_idx.get(&c.before_id), id_to_idx.get(&c.after_id))
            else {
                continue;
            };
            // Constraints are strictly intra-plane so canonical 12-plane hierarchy is inviolable.
            if items[u].plane != items[v].plane {
                continue;
            }
            if edge_set.insert((u, v)) {
                adj[u].push(v);
                indegree[v] += 1;
                solution.stats.constraints_applied += 1;
            }
        }

        let make_key = |idx: usize| -> TopoSortKey {
            let item = &items[idx];
            TopoSortKey {
                plane: item.plane.index(),
                effective_z: item.effective_z,
                anchor: item.anchor,
                id: item.id,
                idx,
            }
        };

        let mut ready: BinaryHeap<Reverse<TopoSortKey>> = BinaryHeap::new();
        for (idx, &deg) in indegree.iter().enumerate() {
            if deg == 0 {
                ready.push(Reverse(make_key(idx)));
            }
        }

        let mut emitted = vec![false; n];
        let mut order: Vec<usize> = Vec::with_capacity(n);

        while order.len() < n {
            if let Some(Reverse(key)) = ready.pop() {
                if emitted[key.idx] {
                    continue;
                }
                emitted[key.idx] = true;
                order.push(key.idx);
                for &next in &adj[key.idx] {
                    if !emitted[next] {
                        indegree[next] = indegree[next].saturating_sub(1);
                        if indegree[next] == 0 {
                            ready.push(Reverse(make_key(next)));
                        }
                    }
                }
            } else {
                // Remaining nodes contain at least one directed cycle.
                // Pick the unemitted node with minimum canonical key and break its incoming edges.
                let pick = (0..n)
                    .filter(|&i| !emitted[i])
                    .min_by_key(|&i| make_key(i))
                    .expect("unemitted node must exist");

                for (u, edges) in adj.iter().enumerate() {
                    if !emitted[u] && edges.contains(&pick) {
                        solution
                            .broken_cycle_edges
                            .push((items[u].id, items[pick].id));
                        solution.stats.cycles_broken += 1;
                    }
                }
                indegree[pick] = 0;
                ready.push(Reverse(make_key(pick)));
            }
        }

        let mut slots: Vec<Option<ResolvedFloatItem>> = items.into_iter().map(Some).collect();
        let mut sorted = Vec::with_capacity(n);
        for idx in order {
            if let Some(item) = slots[idx].take() {
                sorted.push(item);
            }
        }
        sorted
    }

    /// Front-to-back exact 2D opaque occlusion culling using X-coordinate compression + vertical
    /// interval union coverage testing.
    fn run_occlusion_culling(
        &self,
        items: &mut [ResolvedFloatItem],
        solution: &mut ZPlaneSolution,
    ) {
        let eps = self.config.occlusion_eps_px.max(0.0);
        let threshold = self.config.occlusion_coverage_threshold.clamp(0.5, 1.0);

        // Active opaque occluders already placed above (in front of) the current item.
        let mut active_occluders: Vec<OccluderEntry> = Vec::new();
        let mut culled_ids: Vec<u64> = Vec::new();

        // Traverse strictly from front-most (highest index) to back-most (index 0).
        for idx in (0..items.len()).rev() {
            let target_bounds = items[idx].world_bounds;
            let target_plane = items[idx].plane;

            if !rect_is_empty(target_bounds) && !active_occluders.is_empty() {
                // Fast path: check if any single upper occluder fully contains `target_bounds`.
                let mut single_coverer: Option<u64> = None;
                let mut intersecting_occluders: Vec<(u64, RectPx)> = Vec::new();

                for occ in &active_occluders {
                    if !self.config.allow_cross_plane_occlusion && occ.plane != target_plane {
                        continue;
                    }
                    if rect_contains_rect(occ.rect, target_bounds, eps) {
                        single_coverer = Some(occ.id);
                        break;
                    }
                    if let Some(inter) = rect_intersect(occ.rect, target_bounds) {
                        intersecting_occluders.push((occ.id, inter));
                    }
                }

                if let Some(occ_id) = single_coverer {
                    items[idx].occluded = true;
                    items[idx].occluded_by = Some(occ_id);
                    culled_ids.push(items[idx].id);
                    solution.stats.occluded_items_culled += 1;
                    solution.stats.estimated_commands_saved += items[idx].commands.len();
                    continue;
                }

                // Multi-occluder union coverage path via exact 2D sweepline rectangle union area.
                if intersecting_occluders.len() >= 2 {
                    let target_area = rect_area(target_bounds);
                    if target_area > 1e-12 {
                        let rects: Vec<RectPx> =
                            intersecting_occluders.iter().map(|(_, r)| *r).collect();
                        let covered_area = union_area_sweepline(&rects);
                        if covered_area / target_area >= threshold {
                            items[idx].occluded = true;
                            items[idx].occluded_by = Some(intersecting_occluders[0].0);
                            culled_ids.push(items[idx].id);
                            solution.stats.occluded_items_culled += 1;
                            solution.stats.estimated_commands_saved += items[idx].commands.len();
                            continue;
                        }
                    }
                }
            }

            // Not occluded — if this item itself carries an opaque axis-aligned rectangle, add it
            // to the active occluder set for lower items.
            if let Some(occ_rect) = items[idx].opaque_rect
                && !rect_is_empty(occ_rect)
            {
                active_occluders.push(OccluderEntry {
                    id: items[idx].id,
                    plane: target_plane,
                    rect: occ_rect,
                });
                solution.stats.opaque_occluders_evaluated += 1;
            }
        }

        culled_ids.reverse();
        solution.culled_ids = culled_ids;
    }
}

#[derive(Debug, Clone, Copy)]
struct FlatNodeRecord<'a> {
    input: &'a FloatingObjectInput,
    parent_id: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TopoSortKey {
    plane: usize,
    effective_z: i64,
    anchor: AnchorOrder,
    id: u64,
    idx: usize,
}

#[derive(Debug, Clone, Copy)]
struct OccluderEntry {
    id: u64,
    plane: CompositionPlane,
    rect: RectPx,
}

/// X-axis sweepline AABB overlap detector returning every spatially overlapping `(lower, upper)`
/// pair in deterministic order.
pub fn detect_overlaps_sweepline(items: &[ResolvedFloatItem]) -> Vec<OverlapPair> {
    #[derive(Debug, Clone, Copy)]
    struct SweepEvent {
        x: f64,
        is_end: bool,
        idx: usize,
    }

    let mut events: Vec<SweepEvent> = Vec::with_capacity(items.len() * 2);
    for (idx, item) in items.iter().enumerate() {
        if rect_is_empty(item.world_bounds) {
            continue;
        }
        events.push(SweepEvent {
            x: item.world_bounds.x,
            is_end: false,
            idx,
        });
        events.push(SweepEvent {
            x: rect_right(item.world_bounds),
            is_end: true,
            idx,
        });
    }

    // Sort by X ascending; process END events before START events at identical X so touching
    // boxes (zero-width overlap) do not produce spurious overlap pairs.
    events.sort_by(|a, b| {
        a.x.total_cmp(&b.x)
            .then_with(|| b.is_end.cmp(&a.is_end))
            .then_with(|| a.idx.cmp(&b.idx))
    });

    let mut active: BTreeSet<usize> = BTreeSet::new();
    let mut pairs: Vec<OverlapPair> = Vec::new();

    for ev in events {
        if ev.is_end {
            active.remove(&ev.idx);
        } else {
            let cur_rect = items[ev.idx].world_bounds;
            for &other_idx in &active {
                let other_rect = items[other_idx].world_bounds;
                if let Some(inter) = rect_intersect(cur_rect, other_rect) {
                    let (lower_idx, upper_idx) = if other_idx < ev.idx {
                        (other_idx, ev.idx)
                    } else {
                        (ev.idx, other_idx)
                    };
                    let lower_area = rect_area(items[lower_idx].world_bounds);
                    let ratio = if lower_area > 1e-12 {
                        (rect_area(inter) / lower_area).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    pairs.push(OverlapPair {
                        lower_id: items[lower_idx].id,
                        upper_id: items[upper_idx].id,
                        intersection: inter,
                        overlap_ratio_lower: ratio,
                    });
                }
            }
            active.insert(ev.idx);
        }
    }

    pairs.sort_by(|a, b| {
        a.lower_id
            .cmp(&b.lower_id)
            .then(a.upper_id.cmp(&b.upper_id))
    });
    pairs
}

/// Exact 2D area of the union of axis-aligned rectangles via X-slab sweepline and 1D Y-interval
/// merging (`O(M^2 log M)` worst-case, fast and exact for small-to-medium occluder sets).
pub fn union_area_sweepline(rects: &[RectPx]) -> f64 {
    if rects.is_empty() {
        return 0.0;
    }

    let mut xs: Vec<f64> = Vec::with_capacity(rects.len() * 2);
    for &r in rects {
        if !rect_is_empty(r) {
            xs.push(r.x);
            xs.push(rect_right(r));
        }
    }
    if xs.len() < 2 {
        return 0.0;
    }

    xs.sort_by(f64::total_cmp);
    // Deduplicate nearly identical X coordinates.
    let mut unique_xs: Vec<f64> = Vec::with_capacity(xs.len());
    for x in xs {
        if unique_xs.last().is_none_or(|&prev| (x - prev).abs() > 1e-9) {
            unique_xs.push(x);
        }
    }

    let mut total_area = 0.0;
    let mut y_intervals: Vec<(f64, f64)> = Vec::new();

    for slab in unique_xs.windows(2) {
        let x0 = slab[0];
        let x1 = slab[1];
        let dx = x1 - x0;
        if dx <= 1e-12 {
            continue;
        }
        let x_mid = 0.5 * (x0 + x1);
        y_intervals.clear();

        for &r in rects {
            if !rect_is_empty(r) && r.x <= x_mid && rect_right(r) >= x_mid {
                y_intervals.push((r.y, rect_bottom(r)));
            }
        }
        if y_intervals.is_empty() {
            continue;
        }

        y_intervals.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let mut covered_y = 0.0;
        let mut cur_y0 = y_intervals[0].0;
        let mut cur_y1 = y_intervals[0].1;
        for &(y0, y1) in &y_intervals[1..] {
            if y0 <= cur_y1 {
                if y1 > cur_y1 {
                    cur_y1 = y1;
                }
            } else {
                covered_y += cur_y1 - cur_y0;
                cur_y0 = y0;
                cur_y1 = y1;
            }
        }
        covered_y += cur_y1 - cur_y0;
        total_area += dx * covered_y;
    }

    total_area
}

/// Check whether `transform` preserves axis-aligned rectangles (translation, scaling, 90° steps).
fn is_axis_aligned_transform(m: &Transform2D) -> bool {
    const EPS: f64 = 1e-9;
    let unrotated = m.b.abs() <= EPS && m.c.abs() <= EPS;
    let right_angle = m.a.abs() <= EPS && m.d.abs() <= EPS;
    (unrotated || right_angle) && m.determinant().abs() > EPS
}

/// Infer or transform an item's axis-aligned opaque cover rectangle if it can act as an occluder.
fn compute_opaque_cover_rect(
    node: &FloatingObjectInput,
    world_transform: &Transform2D,
    effective_opacity: f32,
    effective_blend: BlendMode,
    effective_clip: Option<&ClipShape>,
) -> Option<RectPx> {
    if effective_opacity < 1.0 - 1e-5 || effective_blend != BlendMode::Normal {
        return None;
    }
    if !is_axis_aligned_transform(world_transform) {
        return None;
    }

    let local_opaque = if let Some(explicit) = node.opaque_cover_rect {
        if rect_is_empty(explicit) {
            None
        } else {
            Some(explicit)
        }
    } else {
        infer_largest_opaque_fill_rect(&node.commands)
    }?;

    let mut world_opaque = world_transform.transform_rect(local_opaque);
    if let Some(clip) = effective_clip {
        match clip {
            ClipShape::Rect(cr) => {
                world_opaque = rect_intersect(world_opaque, *cr)?;
            }
            // Non-rectangular clips shrink corners; conservatively disable occlusion unless exact.
            ClipShape::RoundedRect { .. } | ClipShape::VectorPath { .. } => {
                return None;
            }
        }
    }

    if rect_is_empty(world_opaque) {
        None
    } else {
        Some(world_opaque)
    }
}

/// Scan a leaf command slice for the largest fully opaque axis-aligned `FillRect` not nested
/// inside an opacity/clip/transform block.
fn infer_largest_opaque_fill_rect(commands: &[PaintCommand]) -> Option<RectPx> {
    let mut clip_depth: usize = 0;
    let mut opacity_depth: usize = 0;
    let mut save_depth: usize = 0;
    let mut best: Option<(f64, RectPx)> = None;

    for cmd in commands {
        match cmd {
            PaintCommand::Save => save_depth += 1,
            PaintCommand::Restore => save_depth = save_depth.saturating_sub(1),
            PaintCommand::PushClip { .. } => clip_depth += 1,
            PaintCommand::PopClip => clip_depth = clip_depth.saturating_sub(1),
            PaintCommand::PushOpacity { .. } => opacity_depth += 1,
            PaintCommand::PopOpacity => opacity_depth = opacity_depth.saturating_sub(1),
            PaintCommand::FillRect { rect, brush }
                if clip_depth == 0
                    && opacity_depth == 0
                    && save_depth == 0
                    && is_brush_fully_opaque(brush)
                    && !rect_is_empty(*rect) =>
            {
                let area = rect_area(*rect);
                let replace = best.is_none_or(|(best_a, _)| area > best_a);
                if replace {
                    best = Some((area, *rect));
                }
            }
            _ => {}
        }
    }

    best.map(|(_, r)| r)
}

/// Determine whether a [`PaintBrush`] covers every pixel with alpha == 255.
fn is_brush_fully_opaque(brush: &PaintBrush) -> bool {
    match brush {
        PaintBrush::Solid(c) => c.a == 255,
        PaintBrush::LinearGradient { stops, .. }
        | PaintBrush::RadialGradient { stops, .. }
        | PaintBrush::ConicalGradient { stops, .. }
        | PaintBrush::SquareGradient { stops, .. } => {
            !stops.is_empty() && stops.iter().all(|s| s.color.a == 255)
        }
        PaintBrush::HatchPattern { bg, .. } => bg.is_some_and(|c| c.a == 255),
        PaintBrush::ImagePattern { .. } => false,
    }
}

/// Combine parent and child clips; intersects directly when both are axis-aligned `ClipShape::Rect`.
fn intersect_or_replace_clip(parent: Option<&ClipShape>, child: &ClipShape) -> ClipShape {
    match (parent, child) {
        (Some(ClipShape::Rect(pr)), ClipShape::Rect(cr)) => {
            if let Some(inter) = rect_intersect(*pr, *cr) {
                ClipShape::Rect(inter)
            } else {
                ClipShape::Rect(rect_px(pr.x, pr.y, 0.0, 0.0))
            }
        }
        _ => child.clone(),
    }
}

/// Pack `(group_z, local_z)` into a strictly order-preserving 64-bit signed key such that
/// `pack_hierarchical_z(g1, l1) < pack_hierarchical_z(g2, l2)` iff `(g1, l1) < (g2, l2)`.
pub const fn pack_hierarchical_z(group_z: i32, local_z: i32) -> i64 {
    let hi = (group_z as i64) << 32;
    let lo = ((local_z as i64) - (i32::MIN as i64)) & 0xFFFF_FFFF;
    hi | lo
}

/// Convenience helper for ordering floating items by numeric z-order when building test scenes.
pub fn compare_resolved_order(a: &ResolvedFloatItem, b: &ResolvedFloatItem) -> Ordering {
    a.plane
        .index()
        .cmp(&b.plane.index())
        .then(a.effective_z.cmp(&b.effective_z))
        .then(a.anchor.cmp(&b.anchor))
        .then(a.id.cmp(&b.id))
}
