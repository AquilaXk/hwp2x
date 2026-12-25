//! Multi-master-page inheritance chains (`Base Master -> Chapter Master -> Page Override`),
//! duplex `Odd`/`Even`/`First`/`Last` master slot resolution, Hancom `PageHidingFlags`
//! suppression, and canonical 4-plane z-layered Paint IR v2 (`SceneLayerTree`) emission
//! (Wave 17, 100% WASM-safe).

use crate::model::{MasterPageTarget, PageHidingFlags};
use crate::paint::{
    BlendMode, ClipShape, GroupMetadata, LayerNode, PaintCommand, PaintPlane, SceneLayerTree,
    SemanticRole, Transform2D, ZOrderCompileStats, ZOrderCompiler,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Upper bound on master-page parent chain hops to prevent runaway chains.
pub const MAX_MASTER_INHERITANCE_DEPTH: usize = 32;

/// Stable identifier for a named master page definition (e.g. `"base"`, `"chapter-a"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MasterId(pub String);

impl MasterId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for MasterId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

impl From<String> for MasterId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// Duplex and positional page-matching slot for a master element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MasterPageSlot {
    /// Applies to every page.
    #[default]
    All,
    /// Applies to 1-based odd (recto) pages: 1, 3, 5, ...
    Odd,
    /// Applies to 1-based even (verso) pages: 2, 4, 6, ...
    Even,
    /// Applies only to the first page of the active section/chapter (`section_page_index == 0`).
    First,
    /// Applies only to the final page of the active section/chapter.
    Last,
    /// Applies only to an exact 1-based document page number.
    SpecificPage(usize),
}

impl MasterPageSlot {
    /// Convert from core document IR [`MasterPageTarget`].
    pub const fn from_model_target(target: MasterPageTarget) -> Self {
        match target {
            MasterPageTarget::Both => Self::All,
            MasterPageTarget::Even => Self::Even,
            MasterPageTarget::Odd => Self::Odd,
            MasterPageTarget::LastPage => Self::Last,
            MasterPageTarget::OptionalPage(n) => Self::SpecificPage(n as usize),
        }
    }

    /// Evaluate whether this slot activates on `ctx`.
    pub fn matches(self, ctx: &MasterPageContext) -> bool {
        match self {
            Self::All => true,
            Self::Odd => ctx.is_odd(),
            Self::Even => ctx.is_even(),
            Self::First => ctx.is_first(),
            Self::Last => ctx.is_last(),
            Self::SpecificPage(target_1_based) => ctx.page_number_1_based() == target_1_based,
        }
    }
}

/// Page context supplied when resolving master chains and emitting a 4-plane [`SceneLayerTree`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MasterPageContext {
    /// 0-based document page index.
    pub page_index: usize,
    /// 0-based page index within the current chapter/section (`0` = first page of section).
    pub section_page_index: usize,
    /// Total pages in the document.
    pub total_pages: usize,
    /// Total pages in the current chapter/section.
    pub section_total_pages: usize,
    pub width_px: f64,
    pub height_px: f64,
    pub revision: u64,
}

impl MasterPageContext {
    /// Create a context where document pages and section pages coincide.
    pub const fn for_document_page(
        page_index: usize,
        total_pages: usize,
        width_px: f64,
        height_px: f64,
    ) -> Self {
        Self {
            page_index,
            section_page_index: page_index,
            total_pages,
            section_total_pages: total_pages,
            width_px,
            height_px,
            revision: 0,
        }
    }

    #[inline]
    pub const fn page_number_1_based(&self) -> usize {
        self.page_index + 1
    }

    #[inline]
    pub const fn is_even(&self) -> bool {
        self.page_number_1_based().is_multiple_of(2)
    }

    #[inline]
    pub const fn is_odd(&self) -> bool {
        !self.is_even()
    }

    #[inline]
    pub const fn is_first(&self) -> bool {
        self.section_page_index == 0
    }

    #[inline]
    pub const fn is_last(&self) -> bool {
        self.section_total_pages > 0 && self.section_page_index + 1 == self.section_total_pages
    }
}

/// Functional role of a master element, determining its default z-plane, semantic role,
/// and interaction with Hancom [`PageHidingFlags`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MasterElementRole {
    #[default]
    BackgroundFill,
    Watermark,
    Header,
    Footer,
    PageNumber,
    RunningFrame,
    OverlayChrome,
    Custom {
        plane: PaintPlane,
        role: Option<SemanticRole>,
    },
}

impl MasterElementRole {
    /// Canonical default [`PaintPlane`] for this master element role.
    pub const fn default_plane(self) -> PaintPlane {
        match self {
            Self::BackgroundFill | Self::Watermark | Self::RunningFrame => {
                PaintPlane::MasterBackground
            }
            Self::Header | Self::Footer | Self::PageNumber | Self::OverlayChrome => {
                PaintPlane::PageForeground
            }
            Self::Custom { plane, .. } => plane,
        }
    }

    /// Optional [`SemanticRole`] for PDF/UA & SVG `data-role` tagging.
    pub const fn semantic_role(self) -> Option<SemanticRole> {
        match self {
            Self::BackgroundFill => None,
            Self::Watermark => Some(SemanticRole::Watermark),
            Self::Header => Some(SemanticRole::Header),
            Self::Footer | Self::PageNumber => Some(SemanticRole::Footer),
            Self::RunningFrame | Self::OverlayChrome => Some(SemanticRole::Shape),
            Self::Custom { role, .. } => role,
        }
    }

    /// Check whether Hancom per-page [`PageHidingFlags`] suppress this role.
    pub const fn is_hidden_by(self, hiding: PageHidingFlags) -> bool {
        if hiding.hide_master_page {
            return true;
        }
        match self {
            Self::BackgroundFill => hiding.hide_fill,
            Self::Header => hiding.hide_header,
            Self::Footer => hiding.hide_footer,
            Self::PageNumber => hiding.hide_page_num,
            Self::RunningFrame => hiding.hide_border,
            Self::Watermark | Self::OverlayChrome | Self::Custom { .. } => false,
        }
    }
}

/// Single keyed visual element owned by a master definition or page-local override.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MasterElement {
    /// Unique element key within an inheritance chain (e.g. `"page-bg"`, `"running-header"`).
    /// Child masters or page overrides sharing the same key replace the inherited element.
    pub key: String,
    #[serde(default)]
    pub slot: MasterPageSlot,
    #[serde(default)]
    pub role: MasterElementRole,
    /// Optional explicit z-plane override (e.g. Hancom `master_front` -> `FloatOverlay`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plane_override: Option<PaintPlane>,
    #[serde(default)]
    pub z_order: i32,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub blend_mode: BlendMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<Transform2D>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<ClipShape>,
    #[serde(default)]
    pub editor_only: bool,
    /// When `true`, child masters and page overrides cannot replace or suppress this element
    /// unless `force_override_locked` is explicitly enabled.
    #[serde(default)]
    pub locked: bool,
    pub commands: Vec<PaintCommand>,
}

fn default_opacity() -> f32 {
    1.0
}

impl MasterElement {
    pub fn new(
        key: impl Into<String>,
        role: MasterElementRole,
        commands: Vec<PaintCommand>,
    ) -> Self {
        Self {
            key: key.into(),
            slot: MasterPageSlot::All,
            role,
            plane_override: None,
            z_order: 0,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            transform: None,
            clip: None,
            editor_only: false,
            locked: false,
            commands,
        }
    }

    pub fn with_slot(mut self, slot: MasterPageSlot) -> Self {
        self.slot = slot;
        self
    }

    pub fn with_plane(mut self, plane: PaintPlane) -> Self {
        self.plane_override = Some(plane);
        self
    }

    /// Promote this master element in front of flow content (`PaintPlane::FloatOverlay`),
    /// matching Hancom `master_front` ("send master page to front").
    pub fn in_front(mut self) -> Self {
        self.plane_override = Some(PaintPlane::FloatOverlay);
        self
    }

    pub fn with_z_order(mut self, z_order: i32) -> Self {
        self.z_order = z_order;
        self
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self
    }

    pub fn with_blend_mode(mut self, blend_mode: BlendMode) -> Self {
        self.blend_mode = blend_mode;
        self
    }

    pub fn locked(mut self) -> Self {
        self.locked = true;
        self
    }

    /// Resolve effective destination [`PaintPlane`].
    #[inline]
    pub const fn effective_plane(&self) -> PaintPlane {
        match self.plane_override {
            Some(p) => p,
            None => self.role.default_plane(),
        }
    }

    /// Convert this element into a semantic Paint IR v2 [`LayerNode`].
    pub fn to_layer_node(&self, source_label: &str) -> LayerNode {
        let meta = GroupMetadata {
            role: self.role.semantic_role(),
            id: Some(self.key.clone()),
            label: Some(format!("{source_label}:{}", self.key)),
            z_order: self.z_order,
            editor_only: self.editor_only,
        };
        let needs_isolation =
            (self.opacity - 1.0).abs() > 1e-6 || self.blend_mode != BlendMode::Normal;
        LayerNode::Group {
            transform: self.transform,
            clip: self.clip.clone(),
            opacity: self.opacity,
            blend_mode: self.blend_mode,
            isolation: needs_isolation,
            metadata: Some(meta),
            children: vec![LayerNode::leaf(self.commands.clone())],
        }
    }
}

/// Reusable master page definition that may inherit from a parent master.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MasterDefinition {
    pub id: MasterId,
    /// Optional parent master forming an inheritance chain (`Base -> Chapter -> SubChapter`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<MasterId>,
    pub name: String,
    #[serde(default)]
    pub elements: Vec<MasterElement>,
    /// Inherited element keys explicitly suppressed by this child master.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suppressed_keys: Vec<String>,
    /// When `true` (Hancom `replace_base`), discard non-locked inherited ancestor elements
    /// before applying this master's own elements.
    #[serde(default)]
    pub replace_parent_all: bool,
}

impl MasterDefinition {
    pub fn new(id: impl Into<MasterId>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            parent: None,
            name: name.into(),
            elements: Vec::new(),
            suppressed_keys: Vec::new(),
            replace_parent_all: false,
        }
    }

    pub fn extending(mut self, parent: impl Into<MasterId>) -> Self {
        self.parent = Some(parent.into());
        self
    }

    pub fn with_element(mut self, element: MasterElement) -> Self {
        self.elements.push(element);
        self
    }

    pub fn suppressing(mut self, key: impl Into<String>) -> Self {
        self.suppressed_keys.push(key.into());
        self
    }

    pub fn replace_parent_all(mut self, replace: bool) -> Self {
        self.replace_parent_all = replace;
        self
    }
}

/// Page-level master assignment, Hancom suppression flags, and element overrides.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageMasterOverride {
    pub assigned_master: MasterId,
    #[serde(default)]
    pub hiding: PageHidingFlags,
    /// Specific inherited master element keys suppressed on this page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suppressed_keys: Vec<String>,
    /// Page-local elements that either override a matching inherited key or append new chrome.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_elements: Vec<MasterElement>,
    /// Allow overriding/suppressing elements marked `locked: true` in ancestor masters.
    #[serde(default)]
    pub force_override_locked: bool,
}

impl PageMasterOverride {
    pub fn new(assigned_master: impl Into<MasterId>) -> Self {
        Self {
            assigned_master: assigned_master.into(),
            hiding: PageHidingFlags::default(),
            suppressed_keys: Vec::new(),
            extra_elements: Vec::new(),
            force_override_locked: false,
        }
    }

    pub fn with_hiding(mut self, hiding: PageHidingFlags) -> Self {
        self.hiding = hiding;
        self
    }

    pub fn suppressing(mut self, key: impl Into<String>) -> Self {
        self.suppressed_keys.push(key.into());
        self
    }

    pub fn with_override_element(mut self, element: MasterElement) -> Self {
        self.extra_elements.push(element);
        self
    }

    pub fn force_override_locked(mut self, force: bool) -> Self {
        self.force_override_locked = force;
        self
    }
}

/// Resolved ancestor chain ordered strictly from root Base Master down to Leaf Master.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedInheritanceChain {
    pub ancestors_base_to_leaf: Vec<MasterId>,
    pub cycle_detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_parent: Option<MasterId>,
}

/// Provenance-annotated resolved master element ready for scene graph emission.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedMasterElement {
    pub element: MasterElement,
    /// Master ID that supplied the final element (`None` = supplied by `PageMasterOverride`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_master: Option<MasterId>,
    /// Ancestor master ID whose element was replaced by this override, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overridden_from: Option<MasterId>,
    pub resolved_plane: PaintPlane,
}

/// Output of resolving a master inheritance chain + page override for a single page context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedMasterLayerSet {
    pub inheritance_chain: Vec<MasterId>,
    pub cycle_detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_parent: Option<MasterId>,
    pub elements: Vec<ResolvedMasterElement>,
    pub suppressed_keys: Vec<String>,
    pub locked_rejections: Vec<String>,
}

/// Complete 4-plane composed Paint IR v2 scene tree combining resolved master layers with page content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposedMasterScene {
    pub tree: SceneLayerTree,
    pub inheritance_chain: Vec<MasterId>,
    pub resolved_element_keys: Vec<String>,
    pub suppressed_element_keys: Vec<String>,
    pub locked_rejections: Vec<String>,
    pub cycle_detected: bool,
    /// Node count emitted per canonical plane `[MasterBackground, FlowContent, FloatOverlay, PageForeground]`.
    pub plane_node_counts: [usize; 4],
    pub compile_stats: ZOrderCompileStats,
}

/// Deterministic registry of master page definitions supporting multi-level inheritance,
/// duplex slot resolution, and 4-plane Paint IR v2 composition.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MasterRegistry {
    masters: BTreeMap<MasterId, MasterDefinition>,
}

impl MasterRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, def: MasterDefinition) {
        self.masters.insert(def.id.clone(), def);
    }

    pub fn get(&self, id: &MasterId) -> Option<&MasterDefinition> {
        self.masters.get(id)
    }

    pub fn len(&self) -> usize {
        self.masters.len()
    }

    pub fn is_empty(&self) -> bool {
        self.masters.is_empty()
    }

    /// Resolve the inheritance chain `Base Master -> ... -> Leaf Master` starting from `leaf_id`.
    /// Detects parent cycles and missing ancestor IDs cleanly without panicking.
    pub fn resolve_inheritance_chain(&self, leaf_id: &MasterId) -> ResolvedInheritanceChain {
        let mut leaf_to_base: Vec<MasterId> = Vec::new();
        let mut visited: BTreeSet<MasterId> = BTreeSet::new();
        let mut cycle_detected = false;
        let mut missing_parent: Option<MasterId> = None;

        let mut current = Some(leaf_id.clone());
        while let Some(id) = current {
            if leaf_to_base.len() >= MAX_MASTER_INHERITANCE_DEPTH {
                cycle_detected = true;
                break;
            }
            if !visited.insert(id.clone()) {
                cycle_detected = true;
                break;
            }
            let Some(def) = self.masters.get(&id) else {
                missing_parent = Some(id);
                break;
            };
            leaf_to_base.push(id);
            current = def.parent.clone();
        }

        leaf_to_base.reverse();
        ResolvedInheritanceChain {
            ancestors_base_to_leaf: leaf_to_base,
            cycle_detected,
            missing_parent,
        }
    }

    /// Resolve all active master elements for `ctx` by walking `Base Master -> Chapter Master ->
    /// ... -> Page Override`, filtering duplex `Odd`/`Even`/`First`/`Last` slots and applying
    /// `suppressed_keys`, `replace_parent_all`, `locked` guards, and Hancom `PageHidingFlags`.
    pub fn resolve_page_elements(
        &self,
        ctx: &MasterPageContext,
        page_override: &PageMasterOverride,
    ) -> ResolvedMasterLayerSet {
        let chain = self.resolve_inheritance_chain(&page_override.assigned_master);
        let mut ordered_keys: Vec<String> = Vec::new();
        let mut active: BTreeMap<String, ResolvedMasterElement> = BTreeMap::new();
        let mut suppressed: BTreeSet<String> = BTreeSet::new();
        let mut locked_rejections: Vec<String> = Vec::new();

        // 1. Walk Base Master -> Chapter Master -> ... -> Leaf Master.
        for master_id in &chain.ancestors_base_to_leaf {
            let Some(def) = self.masters.get(master_id) else {
                continue;
            };

            if def.replace_parent_all {
                let to_drop: Vec<String> = active
                    .iter()
                    .filter(|(_, entry)| !entry.element.locked)
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in to_drop {
                    active.remove(&k);
                    suppressed.insert(k);
                }
            }

            for key in &def.suppressed_keys {
                if let Some(existing) = active.get(key) {
                    if existing.element.locked {
                        locked_rejections.push(key.clone());
                    } else {
                        active.remove(key);
                        suppressed.insert(key.clone());
                    }
                } else {
                    suppressed.insert(key.clone());
                }
            }

            for el in &def.elements {
                if !el.slot.matches(ctx) {
                    continue;
                }
                apply_master_element(
                    el,
                    Some(master_id.clone()),
                    false,
                    &mut ordered_keys,
                    &mut active,
                    &mut suppressed,
                    &mut locked_rejections,
                );
            }
        }

        // 2. Apply page-level suppressions and override elements.
        for key in &page_override.suppressed_keys {
            if let Some(existing) = active.get(key) {
                if existing.element.locked && !page_override.force_override_locked {
                    locked_rejections.push(key.clone());
                } else {
                    active.remove(key);
                    suppressed.insert(key.clone());
                }
            } else {
                suppressed.insert(key.clone());
            }
        }

        for el in &page_override.extra_elements {
            if !el.slot.matches(ctx) {
                continue;
            }
            apply_master_element(
                el,
                None,
                page_override.force_override_locked,
                &mut ordered_keys,
                &mut active,
                &mut suppressed,
                &mut locked_rejections,
            );
        }

        // 3. Apply Hancom `PageHidingFlags` filter deterministically while preserving insertion order.
        let mut final_elements = Vec::new();
        for key in &ordered_keys {
            let Some(resolved) = active.remove(key) else {
                continue;
            };
            // Page-local explicit overrides are still honored if not globally hidden, while
            // inherited master elements obey `PageHidingFlags` strictly.
            if resolved.source_master.is_some()
                && resolved.element.role.is_hidden_by(page_override.hiding)
            {
                suppressed.insert(key.clone());
                continue;
            }
            if resolved.source_master.is_none()
                && page_override.hiding.hide_master_page
                && matches!(
                    resolved.element.role,
                    MasterElementRole::BackgroundFill | MasterElementRole::RunningFrame
                )
            {
                suppressed.insert(key.clone());
                continue;
            }
            final_elements.push(resolved);
        }

        ResolvedMasterLayerSet {
            inheritance_chain: chain.ancestors_base_to_leaf,
            cycle_detected: chain.cycle_detected,
            missing_parent: chain.missing_parent,
            elements: final_elements,
            suppressed_keys: suppressed.into_iter().collect(),
            locked_rejections,
        }
    }

    /// Resolve master layers and compile all 4 canonical z-ordered planes (`MasterBackground`,
    /// `FlowContent`, `FloatOverlay`, `PageForeground`) into a Paint IR v2 [`SceneLayerTree`]
    /// via [`ZOrderCompiler`].
    pub fn compose_scene_tree(
        &self,
        ctx: &MasterPageContext,
        page_override: &PageMasterOverride,
        body_flow_nodes: Vec<LayerNode>,
        float_overlay_nodes: Vec<LayerNode>,
        foreground_nodes: Vec<LayerNode>,
    ) -> ComposedMasterScene {
        let resolved = self.resolve_page_elements(ctx, page_override);
        let mut compiler = ZOrderCompiler::new();
        let mut resolved_element_keys = Vec::with_capacity(resolved.elements.len());

        // Emit resolved master elements into their target z-planes (preserving master z_order).
        for entry in &resolved.elements {
            resolved_element_keys.push(entry.element.key.clone());
            let source_label = entry
                .source_master
                .as_ref()
                .map_or("page-override", MasterId::as_str);
            let node = entry.element.to_layer_node(source_label);
            compiler.push(entry.resolved_plane, entry.element.z_order, node);
        }

        // Emit primary body flow content onto `PaintPlane::FlowContent`.
        for node in body_flow_nodes {
            let z = node.z_order();
            compiler.push(PaintPlane::FlowContent, z, node);
        }

        // Emit floating overlays onto `PaintPlane::FloatOverlay`.
        for node in float_overlay_nodes {
            let z = node.z_order();
            compiler.push(PaintPlane::FloatOverlay, z, node);
        }

        // Emit page foreground chrome / editor markers onto `PaintPlane::PageForeground`.
        for node in foreground_nodes {
            let z = node.z_order();
            compiler.push(PaintPlane::PageForeground, z, node);
        }

        let w = if ctx.width_px.is_finite() && ctx.width_px > 0.0 {
            ctx.width_px
        } else {
            1.0
        };
        let h = if ctx.height_px.is_finite() && ctx.height_px > 0.0 {
            ctx.height_px
        } else {
            1.0
        };

        let (mut tree, compile_stats) = compiler.compile_into_tree(ctx.page_index, w, h);
        tree.revision = ctx.revision;

        let mut plane_node_counts = [0usize; 4];
        for plane in PaintPlane::ALL {
            plane_node_counts[plane.index()] =
                tree.plane(plane).map_or(0, |layer| layer.nodes.len());
        }

        ComposedMasterScene {
            tree,
            inheritance_chain: resolved.inheritance_chain,
            resolved_element_keys,
            suppressed_element_keys: resolved.suppressed_keys,
            locked_rejections: resolved.locked_rejections,
            cycle_detected: resolved.cycle_detected,
            plane_node_counts,
            compile_stats,
        }
    }
}

fn apply_master_element(
    el: &MasterElement,
    source_master: Option<MasterId>,
    force_override_locked: bool,
    ordered_keys: &mut Vec<String>,
    active: &mut BTreeMap<String, ResolvedMasterElement>,
    suppressed: &mut BTreeSet<String>,
    locked_rejections: &mut Vec<String>,
) {
    if let Some(existing) = active.get(&el.key) {
        if existing.element.locked && !force_override_locked {
            locked_rejections.push(el.key.clone());
            return;
        }
        let prev_source = existing.source_master.clone();
        suppressed.remove(&el.key);
        active.insert(
            el.key.clone(),
            ResolvedMasterElement {
                element: el.clone(),
                source_master,
                overridden_from: prev_source,
                resolved_plane: el.effective_plane(),
            },
        );
    } else {
        if !ordered_keys.iter().any(|k| k == &el.key) {
            ordered_keys.push(el.key.clone());
        }
        suppressed.remove(&el.key);
        active.insert(
            el.key.clone(),
            ResolvedMasterElement {
                element: el.clone(),
                source_master,
                overridden_from: None,
                resolved_plane: el.effective_plane(),
            },
        );
    }
}
