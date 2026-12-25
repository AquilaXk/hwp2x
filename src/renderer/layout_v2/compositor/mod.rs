//! Multi-Layer Page Compositor & Floating-Plane Solver for Layout Engine v2.
//!
//! Orchestrates 12 canonical z-ordered [`CompositionPlane`]s with a `u16` bitmask visibility
//! filter ([`PlaneVisibilityMask`]), deterministic topological + numeric floating-plane solving
//! and 2D opaque occlusion culling ([`z_plane_solver`]), full marginalia composition for
//! footnotes, endnotes, collision-free margin memos (`메모`) with Bezier leader connectors, line
//! numbers, and revision bars (`변경 추적 세로선`) ([`marginalia`]), Hancom page borders,
//! tiled/stretched background fills, diagonal/tiled watermarks, and security copy-prevention
//! dot-pattern stamps ([`page_decor`]), and hierarchical clip-stack compilation with exact
//! axis-aligned rect collapse and off-page culling ([`clip_pipeline`]).

pub mod clip_pipeline;
pub mod marginalia;
pub mod page_decor;
pub mod z_plane_solver;

#[cfg(test)]
mod tests;

pub use clip_pipeline::{
    ClipPipelineConfig, ClipScope, ClipScopeKind, ClipStackCompiler, CompositorStats,
    SceneEmitTarget, StackBalanceReport, command_bounding_box, intersect_rect_chain,
    prune_empty_state_pairs, verify_command_stream_balance,
};
pub use marginalia::{
    EndnoteAreaSpec, FootnoteAreaSpec, FootnoteContinuationPacket, FootnoteEntry, FootnoteLine,
    FootnotePlacementMode, FootnoteSeparatorSpec, FootnoteSeparatorWidth, FootnoteSplitOutcome,
    LineNumberEntry, LineNumberGutterSpec, LineNumberRestartMode, LineNumberSide, MarginMemoItem,
    MarginMemoSpec, MarginaliaLayoutResult, MarginaliaSpec, MemoSide, MergedRevisionBar,
    PlacedMemoBox, RevisionBarSide, RevisionBarSpan, RevisionBarSpec, RevisionKind,
    build_memo_leader_path, compose_marginalia, emit_separator_rule, merge_revision_spans,
    solve_memo_stacking, split_footnotes_for_page,
};
pub use page_decor::{
    BackgroundImageSpec, BorderShadowSpec, CornerJoinMode, DotPatternKind, PageBackgroundFill,
    PageBorderEdge, PageBorderOffsets, PageBorderSet, PageDecorAnchor, PageDecorApplyTo,
    PageDecorResult, PageDecorSpec, PageFillScope, SecurityDotPatternSpec, WatermarkContent,
    WatermarkLayer, WatermarkLayout, WatermarkSpec, compose_page_decor,
    compute_background_image_tiles, emit_page_borders, emit_security_dot_pattern,
    emit_watermark_spec, resolve_border_rect, resolve_fill_rect,
};
pub use z_plane_solver::{
    AnchorOrder, ConstraintReason, FloatWrapPlacement, FloatingObjectInput, OverlapPair,
    ResolvedFloatItem, ZOrderConstraint, ZPlaneSolution, ZPlaneSolver, ZPlaneSolverConfig,
    ZPlaneSolverStats, compare_resolved_order, detect_overlaps_sweepline, pack_hierarchical_z,
    union_area_sweepline,
};

use crate::paint::{
    BlendMode, BorderLineStyle, LinkAnnotation, PaintBrush, PaintColor, PaintCommand, PaintPlane,
    PaintValidationReport, RenderProfile, ResourceArena, SceneLayerTree, SemanticRole, StrokeStyle,
    TextDecorations, validate_scene_tree,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Stride separating adjacent 12-plane z-order bands inside shared Paint IR v2 [`PaintPlane`]s.
const PLANE_Z_STRIDE: i32 = 100_000;

/// Twelve canonical z-ordered page composition planes from back-most (`0`) to front-most (`11`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
#[serde(rename_all = "camelCase")]
pub enum CompositionPlane {
    PaperBackground = 0,
    PageBorderFill = 1,
    MasterBehind = 2,
    WatermarkBehind = 3,
    BodyBehindFloats = 4,
    BodyTextAndTables = 5,
    FootnoteEndnoteArea = 6,
    BodyFrontFloats = 7,
    HeaderFooterFront = 8,
    MarginAnnotations = 9,
    WatermarkFront = 10,
    CropBleedMarks = 11,
}

impl CompositionPlane {
    /// Total number of canonical composition planes.
    pub const COUNT: usize = 12;

    /// All 12 composition planes in strict back-to-front paint order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::PaperBackground,
        Self::PageBorderFill,
        Self::MasterBehind,
        Self::WatermarkBehind,
        Self::BodyBehindFloats,
        Self::BodyTextAndTables,
        Self::FootnoteEndnoteArea,
        Self::BodyFrontFloats,
        Self::HeaderFooterFront,
        Self::MarginAnnotations,
        Self::WatermarkFront,
        Self::CropBleedMarks,
    ];

    /// Zero-based canonical plane index (`0..=11`).
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Single-bit mask (`1 << index`) for [`PlaneVisibilityMask`].
    pub const fn bit(self) -> u16 {
        1u16 << (self as u8)
    }

    /// Convert from canonical index `0..=11`.
    pub const fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::PaperBackground),
            1 => Some(Self::PageBorderFill),
            2 => Some(Self::MasterBehind),
            3 => Some(Self::WatermarkBehind),
            4 => Some(Self::BodyBehindFloats),
            5 => Some(Self::BodyTextAndTables),
            6 => Some(Self::FootnoteEndnoteArea),
            7 => Some(Self::BodyFrontFloats),
            8 => Some(Self::HeaderFooterFront),
            9 => Some(Self::MarginAnnotations),
            10 => Some(Self::WatermarkFront),
            11 => Some(Self::CropBleedMarks),
            _ => None,
        }
    }

    /// Map this 12-plane layer into its canonical Paint IR v2 4-plane [`PaintPlane`].
    ///
    /// Ordering within a shared [`PaintPlane`] is preserved monotonically via [`plane_base_z`].
    pub const fn to_paint_plane(self) -> PaintPlane {
        match self {
            Self::PaperBackground
            | Self::PageBorderFill
            | Self::MasterBehind
            | Self::WatermarkBehind
            | Self::BodyBehindFloats => PaintPlane::MasterBackground,
            Self::BodyTextAndTables | Self::FootnoteEndnoteArea => PaintPlane::FlowContent,
            Self::BodyFrontFloats => PaintPlane::FloatOverlay,
            Self::HeaderFooterFront
            | Self::MarginAnnotations
            | Self::WatermarkFront
            | Self::CropBleedMarks => PaintPlane::PageForeground,
        }
    }

    /// Default Paint IR v2 [`SemanticRole`] for groups emitted on this plane.
    pub const fn semantic_role(self) -> Option<SemanticRole> {
        match self {
            Self::PaperBackground | Self::PageBorderFill | Self::CropBleedMarks => None,
            Self::MasterBehind => Some(SemanticRole::Header),
            Self::WatermarkBehind | Self::WatermarkFront => Some(SemanticRole::Watermark),
            Self::BodyBehindFloats | Self::BodyFrontFloats => Some(SemanticRole::Shape),
            Self::BodyTextAndTables => Some(SemanticRole::Paragraph),
            Self::FootnoteEndnoteArea => Some(SemanticRole::Footnote),
            Self::HeaderFooterFront => Some(SemanticRole::Header),
            Self::MarginAnnotations => Some(SemanticRole::TrackChange),
        }
    }

    /// Stable machine-readable identifier for this plane.
    pub const fn label(self) -> &'static str {
        match self {
            Self::PaperBackground => "paper-background",
            Self::PageBorderFill => "page-border-fill",
            Self::MasterBehind => "master-behind",
            Self::WatermarkBehind => "watermark-behind",
            Self::BodyBehindFloats => "body-behind-floats",
            Self::BodyTextAndTables => "body-text-and-tables",
            Self::FootnoteEndnoteArea => "footnote-endnote-area",
            Self::BodyFrontFloats => "body-front-floats",
            Self::HeaderFooterFront => "header-footer-front",
            Self::MarginAnnotations => "margin-annotations",
            Self::WatermarkFront => "watermark-front",
            Self::CropBleedMarks => "crop-bleed-marks",
        }
    }

    pub const fn is_background(self) -> bool {
        (self as u8) <= (Self::BodyBehindFloats as u8)
    }

    pub const fn is_foreground(self) -> bool {
        (self as u8) >= (Self::BodyFrontFloats as u8)
    }

    pub const fn is_print_furniture(self) -> bool {
        matches!(self, Self::CropBleedMarks | Self::HeaderFooterFront)
    }
}

/// Canonical monotonic z-order base for `plane` inside its target Paint IR v2 [`PaintPlane`].
pub const fn plane_base_z(plane: CompositionPlane) -> i32 {
    (plane.index() as i32) * PLANE_Z_STRIDE
}

/// 12-bit visibility filter (`u16`) controlling which [`CompositionPlane`]s are emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PlaneVisibilityMask(pub u16);

impl PlaneVisibilityMask {
    /// Bitmask enabling all 12 canonical composition planes (`0x0FFF`).
    pub const ALL_MASK: u16 = (1u16 << CompositionPlane::COUNT) - 1;

    pub const fn all() -> Self {
        Self(Self::ALL_MASK)
    }

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn from_bits(bits: u16) -> Self {
        Self(bits & Self::ALL_MASK)
    }

    pub const fn bits(self) -> u16 {
        self.0 & Self::ALL_MASK
    }

    pub const fn is_visible(self, plane: CompositionPlane) -> bool {
        (self.0 & plane.bit()) != 0
    }

    pub fn enable(&mut self, plane: CompositionPlane) {
        self.0 = (self.0 | plane.bit()) & Self::ALL_MASK;
    }

    pub fn disable(&mut self, plane: CompositionPlane) {
        self.0 &= !plane.bit();
    }

    pub const fn with(self, plane: CompositionPlane) -> Self {
        Self((self.0 | plane.bit()) & Self::ALL_MASK)
    }

    pub const fn without(self, plane: CompositionPlane) -> Self {
        Self(self.0 & !plane.bit())
    }

    pub const fn union(self, other: Self) -> Self {
        Self((self.0 | other.0) & Self::ALL_MASK)
    }

    pub const fn intersect(self, other: Self) -> Self {
        Self((self.0 & other.0) & Self::ALL_MASK)
    }

    pub const fn count_visible(self) -> u32 {
        (self.0 & Self::ALL_MASK).count_ones()
    }

    pub fn visible_planes(self) -> Vec<CompositionPlane> {
        CompositionPlane::ALL
            .into_iter()
            .filter(|&p| self.is_visible(p))
            .collect()
    }

    /// Visibility preset showing only paper background and body/footnote flow planes.
    pub const fn body_only() -> Self {
        Self(
            CompositionPlane::PaperBackground.bit()
                | CompositionPlane::BodyTextAndTables.bit()
                | CompositionPlane::FootnoteEndnoteArea.bit(),
        )
    }

    /// Visibility preset suppressing both behind and front watermark planes.
    pub const fn without_watermarks() -> Self {
        Self::all()
            .without(CompositionPlane::WatermarkBehind)
            .without(CompositionPlane::WatermarkFront)
    }

    /// Visibility preset suppressing margin annotations (memos, line numbers, revision bars).
    pub const fn without_annotations() -> Self {
        Self::all().without(CompositionPlane::MarginAnnotations)
    }

    /// Visibility preset suppressing prepress crop/bleed marks.
    pub const fn without_crop_marks() -> Self {
        Self::all().without(CompositionPlane::CropBleedMarks)
    }
}

impl Default for PlaneVisibilityMask {
    fn default() -> Self {
        Self::all()
    }
}

/// Page margin geometry in CSS pixels (96 DPI).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageMarginsPx {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
    pub header: f64,
    pub footer: f64,
    pub gutter: f64,
}

impl Default for PageMarginsPx {
    fn default() -> Self {
        Self::default_a4()
    }
}

impl PageMarginsPx {
    /// Standard Hancom A4 margins (~20mm top/bottom, ~30mm left/right, ~15mm header/footer).
    pub const fn default_a4() -> Self {
        Self {
            top: 75.6,
            right: 113.4,
            bottom: 75.6,
            left: 113.4,
            header: 56.7,
            footer: 56.7,
            gutter: 0.0,
        }
    }

    /// Primary body content rectangle inside top/bottom/left/right margins + header/footer/gutter.
    pub fn content_rect(&self, page_width_px: f64, page_height_px: f64) -> RectPx {
        let x = (self.left + self.gutter)
            .max(0.0)
            .min(page_width_px.max(0.0));
        let y = (self.top + self.header)
            .max(0.0)
            .min(page_height_px.max(0.0));
        let right = (page_width_px - self.right.max(0.0)).max(x);
        let bottom = (page_height_px - (self.bottom + self.footer).max(0.0)).max(y);
        rect_px(x, y, (right - x).max(0.0), (bottom - y).max(0.0))
    }

    /// Header band rectangle sitting between `top` margin and body content top.
    pub fn header_rect(&self, page_width_px: f64) -> RectPx {
        let x = (self.left + self.gutter)
            .max(0.0)
            .min(page_width_px.max(0.0));
        let right = (page_width_px - self.right.max(0.0)).max(x);
        rect_px(
            x,
            self.top.max(0.0),
            (right - x).max(0.0),
            self.header.max(0.0),
        )
    }

    /// Footer band rectangle sitting between body content bottom and `page_height - bottom`.
    pub fn footer_rect(&self, page_width_px: f64, page_height_px: f64) -> RectPx {
        let x = (self.left + self.gutter)
            .max(0.0)
            .min(page_width_px.max(0.0));
        let right = (page_width_px - self.right.max(0.0)).max(x);
        let y = (page_height_px - self.bottom.max(0.0) - self.footer.max(0.0)).max(0.0);
        rect_px(x, y, (right - x).max(0.0), self.footer.max(0.0))
    }
}

/// Prepress crop, bleed, registration, and slug mark configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CropBleedSpec {
    pub enabled: bool,
    /// Trim inset from outer media box edge in CSS px (bleed allowance).
    pub bleed_px: f64,
    pub mark_length_px: f64,
    pub mark_gap_px: f64,
    pub stroke_width_px: f64,
    pub color: PaintColor,
    pub registration_marks: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug_text: Option<String>,
}

impl Default for CropBleedSpec {
    fn default() -> Self {
        Self {
            enabled: false,
            bleed_px: 12.0,
            mark_length_px: 10.0,
            mark_gap_px: 2.0,
            stroke_width_px: 0.5,
            color: PaintColor::BLACK,
            registration_marks: true,
            slug_text: None,
        }
    }
}

/// Pre-authored command batch targeting a specific [`CompositionPlane`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaneCommandBatch {
    pub id: String,
    pub plane: CompositionPlane,
    #[serde(default)]
    pub z_order: i32,
    #[serde(default)]
    pub clip_scopes: Vec<ClipScope>,
    #[serde(default = "default_opacity_one")]
    pub opacity: f32,
    #[serde(default)]
    pub blend_mode: BlendMode,
    #[serde(default)]
    pub editor_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<SemanticRole>,
    #[serde(default)]
    pub commands: Vec<PaintCommand>,
}

const fn default_opacity_one() -> f32 {
    1.0
}

impl PlaneCommandBatch {
    pub fn new(
        id: impl Into<String>,
        plane: CompositionPlane,
        commands: Vec<PaintCommand>,
    ) -> Self {
        Self {
            id: id.into(),
            plane,
            z_order: 0,
            clip_scopes: Vec::new(),
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            editor_only: false,
            role: plane.semantic_role(),
            commands,
        }
    }

    pub fn with_z_order(mut self, z_order: i32) -> Self {
        self.z_order = z_order;
        self
    }

    pub fn with_clip_scopes(mut self, clip_scopes: Vec<ClipScope>) -> Self {
        self.clip_scopes = clip_scopes;
        self
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    pub fn with_editor_only(mut self, editor_only: bool) -> Self {
        self.editor_only = editor_only;
        self
    }
}

/// Complete declarative specification for composing one page into Paint IR v2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageCompositionSpec {
    pub page_index: usize,
    #[serde(default)]
    pub revision: u64,
    pub width_px: f64,
    pub height_px: f64,
    #[serde(default)]
    pub margins: PageMarginsPx,
    pub paper_color: PaintColor,
    #[serde(default)]
    pub profile: RenderProfile,
    #[serde(default)]
    pub visibility_mask: PlaneVisibilityMask,
    #[serde(default = "default_true")]
    pub enable_occlusion_culling: bool,
    #[serde(default = "default_true")]
    pub enable_offpage_culling: bool,
    #[serde(default = "default_true")]
    pub collapse_clips: bool,
    #[serde(default = "default_clip_tol")]
    pub clip_tolerance_px: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop_bleed: Option<CropBleedSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_decor: Option<PageDecorSpec>,
    #[serde(default)]
    pub marginalia: MarginaliaSpec,
    #[serde(default)]
    pub floating_items: Vec<FloatingObjectInput>,
    #[serde(default)]
    pub z_constraints: Vec<ZOrderConstraint>,
    #[serde(default)]
    pub plane_batches: Vec<PlaneCommandBatch>,
    #[serde(default)]
    pub links: Vec<LinkAnnotation>,
}

const fn default_true() -> bool {
    true
}

const fn default_clip_tol() -> f64 {
    1e-6
}

impl PageCompositionSpec {
    /// Create a specification for an arbitrary page size in CSS pixels.
    pub fn new(page_index: usize, width_px: f64, height_px: f64) -> Self {
        Self {
            page_index,
            revision: 0,
            width_px,
            height_px,
            margins: PageMarginsPx::default_a4(),
            paper_color: PaintColor::WHITE,
            profile: RenderProfile::Screen,
            visibility_mask: PlaneVisibilityMask::all(),
            enable_occlusion_culling: true,
            enable_offpage_culling: true,
            collapse_clips: true,
            clip_tolerance_px: 1e-6,
            crop_bleed: None,
            page_decor: None,
            marginalia: MarginaliaSpec::default(),
            floating_items: Vec::new(),
            z_constraints: Vec::new(),
            plane_batches: Vec::new(),
            links: Vec::new(),
        }
    }

    /// Create a standard A4 page specification (`793.7 x 1122.5 px` at 96 DPI).
    pub fn a4(page_index: usize) -> Self {
        Self::new(page_index, 793.7, 1122.5)
    }

    pub fn with_visibility_mask(mut self, mask_bits: u16) -> Self {
        self.visibility_mask = PlaneVisibilityMask::from_bits(mask_bits);
        self
    }

    pub fn with_profile(mut self, profile: RenderProfile) -> Self {
        self.profile = profile;
        self
    }

    pub fn with_margins(mut self, margins: PageMarginsPx) -> Self {
        self.margins = margins;
        self
    }

    pub fn with_page_decor(mut self, decor: PageDecorSpec) -> Self {
        self.page_decor = Some(decor);
        self
    }

    pub fn with_marginalia(mut self, marginalia: MarginaliaSpec) -> Self {
        self.marginalia = marginalia;
        self
    }

    pub fn with_crop_bleed(mut self, crop_bleed: CropBleedSpec) -> Self {
        self.crop_bleed = Some(crop_bleed);
        self
    }

    pub fn add_floating_object(&mut self, obj: FloatingObjectInput) -> &mut Self {
        self.floating_items.push(obj);
        self
    }

    pub fn add_z_constraint(&mut self, constraint: ZOrderConstraint) -> &mut Self {
        self.z_constraints.push(constraint);
        self
    }

    pub fn add_plane_batch(&mut self, batch: PlaneCommandBatch) -> &mut Self {
        self.plane_batches.push(batch);
        self
    }

    pub fn add_link(&mut self, link: LinkAnnotation) -> &mut Self {
        self.links.push(link);
        self
    }
}

/// Per-plane composition telemetry summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaneLayerSummary {
    pub plane: CompositionPlane,
    pub visible: bool,
    pub input_commands: usize,
    pub emitted_commands: usize,
    pub culled_commands: usize,
    pub occluder_culled_items: usize,
    pub clips_emitted: usize,
    pub clips_collapsed: usize,
}

/// Diagnostic category emitted during page composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompositorDiagnosticKind {
    InvalidPageDimensions,
    CyclicZDependencyBroken,
    UnresolvedParentGroup,
    FootnoteOverflowDeferred,
    ClipStackAutoRepaired,
}

/// Non-fatal diagnostic emitted by [`PageCompositor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompositorDiagnostic {
    pub kind: CompositorDiagnosticKind,
    pub page_index: usize,
    pub message: String,
}

/// Complete composed page containing the validated Paint IR v2 [`SceneLayerTree`],
/// per-plane telemetry, z-plane solution, marginalia layout, and footnote continuation packet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposedPage {
    pub page_index: usize,
    pub width_px: f64,
    pub height_px: f64,
    pub scene: SceneLayerTree,
    pub stats: CompositorStats,
    pub plane_summaries: Vec<PlaneLayerSummary>,
    pub z_solution: ZPlaneSolution,
    pub marginalia_layout: MarginaliaLayoutResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footnote_overflow: Option<FootnoteContinuationPacket>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CompositorDiagnostic>,
}

impl ComposedPage {
    /// Validate the composed [`SceneLayerTree`] using Paint IR v2 [`validate_scene_tree`].
    pub fn validate(&self, resources: Option<&ResourceArena>) -> PaintValidationReport {
        validate_scene_tree(&self.scene, resources)
    }

    /// Look up telemetry summary for a specific [`CompositionPlane`].
    pub fn plane_summary(&self, plane: CompositionPlane) -> Option<&PlaneLayerSummary> {
        self.plane_summaries.iter().find(|s| s.plane == plane)
    }

    /// True if no diagnostics were recorded during composition.
    pub fn is_clean(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// Multi-layer page compositor orchestrating all 12 canonical [`CompositionPlane`]s.
#[derive(Debug, Clone)]
pub struct PageCompositor {
    z_solver_config: ZPlaneSolverConfig,
    max_clip_depth: usize,
}

impl Default for PageCompositor {
    fn default() -> Self {
        Self::new()
    }
}

impl PageCompositor {
    pub fn new() -> Self {
        Self {
            z_solver_config: ZPlaneSolverConfig::default(),
            max_clip_depth: 32,
        }
    }

    pub fn with_z_solver_config(mut self, config: ZPlaneSolverConfig) -> Self {
        self.z_solver_config = config;
        self
    }

    pub fn with_max_clip_depth(mut self, max_clip_depth: usize) -> Self {
        self.max_clip_depth = max_clip_depth.clamp(1, 64);
        self
    }

    /// Compose a single [`PageCompositionSpec`] into a validated [`ComposedPage`].
    pub fn compose(&self, spec: &PageCompositionSpec) -> ComposedPage {
        let mut diagnostics: Vec<CompositorDiagnostic> = Vec::new();

        let width_px = if spec.width_px.is_finite() && spec.width_px >= 0.0 {
            spec.width_px
        } else {
            diagnostics.push(CompositorDiagnostic {
                kind: CompositorDiagnosticKind::InvalidPageDimensions,
                page_index: spec.page_index,
                message: format!("sanitized invalid width_px {}", spec.width_px),
            });
            0.0
        };
        let height_px = if spec.height_px.is_finite() && spec.height_px >= 0.0 {
            spec.height_px
        } else {
            diagnostics.push(CompositorDiagnostic {
                kind: CompositorDiagnosticKind::InvalidPageDimensions,
                page_index: spec.page_index,
                message: format!("sanitized invalid height_px {}", spec.height_px),
            });
            0.0
        };

        let mut scene = SceneLayerTree::new(spec.page_index, width_px, height_px);
        scene.revision = spec.revision;
        scene.profile = spec.profile;
        scene.links = spec.links.clone();

        // Phase 1: Floating-plane topological/numeric z-order & 2D occlusion solver.
        let mut solver_cfg = self.z_solver_config;
        solver_cfg.enable_occlusion_culling = spec.enable_occlusion_culling;
        let z_solver = ZPlaneSolver::new(solver_cfg);
        let z_solution = z_solver.solve(&spec.floating_items, &spec.z_constraints);

        if !z_solution.broken_cycle_edges.is_empty() {
            diagnostics.push(CompositorDiagnostic {
                kind: CompositorDiagnosticKind::CyclicZDependencyBroken,
                page_index: spec.page_index,
                message: format!(
                    "broke {} cyclic z-order constraint edge(s)",
                    z_solution.broken_cycle_edges.len()
                ),
            });
        }
        if !z_solution.unresolved_parents.is_empty() {
            diagnostics.push(CompositorDiagnostic {
                kind: CompositorDiagnosticKind::UnresolvedParentGroup,
                page_index: spec.page_index,
                message: format!(
                    "{} floating object(s) referenced missing or cyclic parent groups",
                    z_solution.unresolved_parents.len()
                ),
            });
        }

        // Phase 2: Page decoration (borders, background fills/images, watermarks, security dots).
        let decor_result = spec.page_decor.as_ref().map(|decor| {
            compose_page_decor(spec.page_index, width_px, height_px, &spec.margins, decor)
        });

        // Phase 3: Marginalia (footnotes, endnotes, collision-free memos, line numbers, rev bars).
        let marginalia_layout = compose_marginalia(
            spec.page_index,
            width_px,
            height_px,
            &spec.margins,
            &spec.marginalia,
        );
        let footnote_overflow = marginalia_layout.continuation_packet.clone();
        if let Some(ref pkt) = footnote_overflow {
            diagnostics.push(CompositorDiagnostic {
                kind: CompositorDiagnosticKind::FootnoteOverflowDeferred,
                page_index: spec.page_index,
                message: format!(
                    "deferred {} footnote entry(s) ({} line(s)) to next page",
                    pkt.entries.len(),
                    pkt.remaining_line_count()
                ),
            });
        }

        // Phase 4: Build crop/bleed marks if enabled.
        let mut crop_commands: Vec<PaintCommand> = Vec::new();
        if let Some(ref crop_spec) = spec.crop_bleed
            && crop_spec.enabled
        {
            emit_crop_bleed_marks(width_px, height_px, crop_spec, &mut crop_commands);
        }

        // Phase 5: Emit all 12 CompositionPlanes in strict ascending order `0..=11`.
        let mut total_stats = CompositorStats {
            occluder_culled_items: z_solution.stats.occluded_items_culled,
            ..CompositorStats::default()
        };
        let mut plane_summaries: Vec<PlaneLayerSummary> =
            Vec::with_capacity(CompositionPlane::COUNT);

        let base_clip_cfg = ClipPipelineConfig {
            page_bounds: rect_px(0.0, 0.0, width_px, height_px),
            collapse_axis_aligned: spec.collapse_clips,
            cull_offpage_commands: spec.enable_offpage_culling,
            cull_empty_clip_subtrees: true,
            clip_epsilon_px: spec.clip_tolerance_px.max(0.0),
            max_clip_depth: self.max_clip_depth.max(1),
        };

        for plane in CompositionPlane::ALL {
            total_stats.total_planes_evaluated += 1;
            let visible = spec.visibility_mask.is_visible(plane);

            let plane_occluded_count = z_solution
                .items
                .iter()
                .filter(|item| item.plane == plane && item.occluded)
                .count();

            if !visible {
                total_stats.hidden_planes += 1;
                plane_summaries.push(PlaneLayerSummary {
                    plane,
                    visible: false,
                    input_commands: 0,
                    emitted_commands: 0,
                    culled_commands: 0,
                    occluder_culled_items: plane_occluded_count,
                    clips_emitted: 0,
                    clips_collapsed: 0,
                });
                continue;
            }

            total_stats.visible_planes += 1;
            let mut compiler = ClipStackCompiler::new(base_clip_cfg);
            let mut sub_z: i32 = 0;

            // Built-in plane producers first (in canonical sub-order).
            match plane {
                CompositionPlane::PaperBackground => {
                    if spec.paper_color.a > 0 && width_px > 0.0 && height_px > 0.0 {
                        let target = SceneEmitTarget::new(plane, sub_z).with_label("paper-sheet");
                        sub_z += 1;
                        let paper_cmd = PaintCommand::FillRect {
                            rect: rect_px(0.0, 0.0, width_px, height_px),
                            brush: PaintBrush::Solid(spec.paper_color),
                        };
                        compiler.emit_into_scene_tree(&mut scene, target, &[], &[paper_cmd]);
                    }
                }
                CompositionPlane::PageBorderFill => {
                    if let Some(ref decor) = decor_result
                        && !decor.border_fill_commands.is_empty()
                    {
                        let target =
                            SceneEmitTarget::new(plane, sub_z).with_label("page-border-fill");
                        sub_z += 1;
                        compiler.emit_into_scene_tree(
                            &mut scene,
                            target,
                            &[],
                            &decor.border_fill_commands,
                        );
                    }
                }
                CompositionPlane::WatermarkBehind => {
                    if let Some(ref decor) = decor_result
                        && !decor.watermark_behind_commands.is_empty()
                    {
                        let target =
                            SceneEmitTarget::new(plane, sub_z).with_label("watermark-behind");
                        sub_z += 1;
                        compiler.emit_into_scene_tree(
                            &mut scene,
                            target,
                            &[],
                            &decor.watermark_behind_commands,
                        );
                    }
                }
                CompositionPlane::FootnoteEndnoteArea => {
                    if !marginalia_layout.footnote_endnote_commands.is_empty() {
                        let target =
                            SceneEmitTarget::new(plane, sub_z).with_label("footnote-endnote-area");
                        sub_z += 1;
                        compiler.emit_into_scene_tree(
                            &mut scene,
                            target,
                            &[],
                            &marginalia_layout.footnote_endnote_commands,
                        );
                    }
                }
                CompositionPlane::MarginAnnotations => {
                    if !marginalia_layout.margin_annotation_commands.is_empty() {
                        let target =
                            SceneEmitTarget::new(plane, sub_z).with_label("margin-annotations");
                        sub_z += 1;
                        compiler.emit_into_scene_tree(
                            &mut scene,
                            target,
                            &[],
                            &marginalia_layout.margin_annotation_commands,
                        );
                    }
                }
                CompositionPlane::WatermarkFront => {
                    if let Some(ref decor) = decor_result
                        && !decor.watermark_front_commands.is_empty()
                    {
                        let target =
                            SceneEmitTarget::new(plane, sub_z).with_label("watermark-front");
                        sub_z += 1;
                        compiler.emit_into_scene_tree(
                            &mut scene,
                            target,
                            &[],
                            &decor.watermark_front_commands,
                        );
                    }
                }
                CompositionPlane::CropBleedMarks => {
                    if !crop_commands.is_empty() {
                        let target =
                            SceneEmitTarget::new(plane, sub_z).with_label("crop-bleed-marks");
                        sub_z += 1;
                        compiler.emit_into_scene_tree(&mut scene, target, &[], &crop_commands);
                    }
                }
                CompositionPlane::MasterBehind
                | CompositionPlane::BodyBehindFloats
                | CompositionPlane::BodyTextAndTables
                | CompositionPlane::BodyFrontFloats
                | CompositionPlane::HeaderFooterFront => {}
            }

            // Pre-authored plane batches sorted deterministically by (z_order, insertion_index).
            let mut matching_batches: Vec<(usize, &PlaneCommandBatch)> = spec
                .plane_batches
                .iter()
                .enumerate()
                .filter(|(_, b)| b.plane == plane)
                .collect();
            matching_batches.sort_by_key(|(idx, b)| (b.z_order, *idx));

            for (_, batch) in matching_batches {
                if batch.commands.is_empty() {
                    continue;
                }
                let mut target = SceneEmitTarget::new(plane, sub_z)
                    .with_id(batch.id.clone())
                    .with_label(batch.id.clone())
                    .with_editor_only(batch.editor_only);
                target.opacity = batch.opacity;
                target.blend_mode = batch.blend_mode;
                target.metadata.role = batch.role.or_else(|| plane.semantic_role());
                sub_z += 1;

                compiler.emit_into_scene_tree(
                    &mut scene,
                    target,
                    &batch.clip_scopes,
                    &batch.commands,
                );
            }

            // Visible (non-occluded) resolved floating items belonging to this plane, already
            // sorted in final deterministic topological + numeric z-order.
            for item in z_solution
                .items
                .iter()
                .filter(|item| item.plane == plane && !item.occluded)
            {
                if item.commands.is_empty() {
                    continue;
                }
                let mut target = SceneEmitTarget::new(plane, sub_z)
                    .with_id(format!("float-{}", item.id))
                    .with_editor_only(item.editor_only);
                if let Some(ref lbl) = item.label {
                    target.metadata.label = Some(lbl.clone());
                }
                target.metadata.role = item.role.or_else(|| plane.semantic_role());
                target.transform = if item.world_transform.is_identity() {
                    None
                } else {
                    Some(item.world_transform)
                };
                target.opacity = item.effective_opacity;
                target.blend_mode = item.blend_mode;
                sub_z += 1;

                let scopes: Vec<ClipScope> = item
                    .clip
                    .as_ref()
                    .map(|c| vec![ClipScope::shape(ClipScopeKind::Shape(item.id), c.clone())])
                    .unwrap_or_default();

                compiler.emit_into_scene_tree(&mut scene, target, &scopes, &item.commands);
            }

            let plane_stats = compiler.take_stats();
            if plane_stats.unbalanced_clips_repaired > 0 {
                diagnostics.push(CompositorDiagnostic {
                    kind: CompositorDiagnosticKind::ClipStackAutoRepaired,
                    page_index: spec.page_index,
                    message: format!(
                        "repaired {} unbalanced state directive(s) on plane {}",
                        plane_stats.unbalanced_clips_repaired,
                        plane.label()
                    ),
                });
            }

            plane_summaries.push(PlaneLayerSummary {
                plane,
                visible: true,
                input_commands: plane_stats.input_commands,
                emitted_commands: plane_stats.emitted_commands,
                culled_commands: plane_stats.offpage_culled_commands
                    + plane_stats.empty_clip_culled_commands,
                occluder_culled_items: plane_occluded_count,
                clips_emitted: plane_stats.clips_emitted,
                clips_collapsed: plane_stats.clips_collapsed + plane_stats.redundant_clips_elided,
            });
            total_stats.merge(&plane_stats);
        }

        ComposedPage {
            page_index: spec.page_index,
            width_px,
            height_px,
            scene,
            stats: total_stats,
            plane_summaries,
            z_solution,
            marginalia_layout,
            footnote_overflow,
            diagnostics,
        }
    }

    /// Compose a sequence of pages, automatically propagating [`FootnoteContinuationPacket`]s
    /// from page `i` onto page `i + 1`.
    pub fn compose_document(&self, specs: &[PageCompositionSpec]) -> Vec<ComposedPage> {
        let mut results = Vec::with_capacity(specs.len());
        let mut pending_carryover: Option<FootnoteContinuationPacket> = None;

        for spec in specs {
            if pending_carryover.is_some() && spec.marginalia.footnotes.carryover.is_none() {
                let mut adjusted = spec.clone();
                adjusted.marginalia.footnotes.carryover = pending_carryover.take();
                let composed = self.compose(&adjusted);
                pending_carryover = composed.footnote_overflow.clone();
                results.push(composed);
            } else {
                let composed = self.compose(spec);
                pending_carryover = composed.footnote_overflow.clone();
                results.push(composed);
            }
        }

        results
    }
}

/// Emit prepress crop marks, registration crosshairs, and optional slug text onto
/// [`CompositionPlane::CropBleedMarks`].
pub fn emit_crop_bleed_marks(
    page_width_px: f64,
    page_height_px: f64,
    spec: &CropBleedSpec,
    out: &mut Vec<PaintCommand>,
) {
    if !spec.enabled || page_width_px <= 10.0 || page_height_px <= 10.0 {
        return;
    }
    let bleed = spec
        .bleed_px
        .clamp(4.0, (page_width_px.min(page_height_px) * 0.25).max(4.0));
    let len = spec.mark_length_px.clamp(3.0, bleed);
    let gap = spec.mark_gap_px.clamp(0.5, bleed * 0.5);
    let stroke = StrokeStyle::solid(spec.stroke_width_px.max(0.25));
    let color = spec.color;

    let trim_l = bleed;
    let trim_t = bleed;
    let trim_r = page_width_px - bleed;
    let trim_b = page_height_px - bleed;

    let push_line = |x1: f64, y1: f64, x2: f64, y2: f64, out: &mut Vec<PaintCommand>| {
        out.push(PaintCommand::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            stroke: stroke.clone(),
            color,
            border_style: BorderLineStyle::Solid,
        });
    };

    // 4 corner crop marks (2 orthogonal hairlines per corner).
    let corners = [
        (trim_l, trim_t, -1.0, -1.0),
        (trim_r, trim_t, 1.0, -1.0),
        (trim_l, trim_b, -1.0, 1.0),
        (trim_r, trim_b, 1.0, 1.0),
    ];
    for (cx, cy, dx, dy) in corners {
        // Horizontal tick.
        let hx1 = (cx + dx * gap).clamp(0.0, page_width_px);
        let hx2 = (cx + dx * (gap + len)).clamp(0.0, page_width_px);
        push_line(hx1, cy, hx2, cy, out);
        // Vertical tick.
        let vy1 = (cy + dy * gap).clamp(0.0, page_height_px);
        let vy2 = (cy + dy * (gap + len)).clamp(0.0, page_height_px);
        push_line(cx, vy1, cx, vy2, out);
    }

    // Optional registration targets at the midpoints of all 4 edges.
    if spec.registration_marks {
        let r = (bleed * 0.28).clamp(2.0, 4.5);
        let mid_x = page_width_px * 0.5;
        let mid_y = page_height_px * 0.5;
        let reg_pts = [
            (mid_x, bleed * 0.5),
            (mid_x, page_height_px - bleed * 0.5),
            (bleed * 0.5, mid_y),
            (page_width_px - bleed * 0.5, mid_y),
        ];
        for (rx, ry) in reg_pts {
            out.push(PaintCommand::DrawEllipse {
                cx: rx,
                cy: ry,
                rx: r,
                ry: r,
                fill: None,
                stroke: Some((stroke.clone(), color)),
            });
            push_line(rx - r * 1.4, ry, rx + r * 1.4, ry, out);
            push_line(rx, ry - r * 1.4, rx, ry + r * 1.4, out);
        }
    }

    // Optional slug label at bottom-left trim margin.
    if let Some(ref slug) = spec.slug_text
        && !slug.is_empty()
    {
        let fs = (bleed * 0.55).clamp(6.0, 9.0);
        out.push(PaintCommand::DrawText {
            x: trim_l + 4.0,
            y: (page_height_px - bleed * 0.2).max(fs),
            text: slug.clone(),
            font_family: "monospace".to_string(),
            font_resource_id: None,
            font_size_px: fs,
            bold: false,
            italic: false,
            color,
            width_px: (slug.len() as f64) * fs * 0.6,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        });
    }
}

// ============================================================================
// Pure RectPx Geometry Utilities
// ============================================================================

#[inline]
pub const fn rect_px(x: f64, y: f64, width: f64, height: f64) -> RectPx {
    RectPx {
        x,
        y,
        width,
        height,
    }
}

#[inline]
pub fn rect_right(r: RectPx) -> f64 {
    r.x + r.width
}

#[inline]
pub fn rect_bottom(r: RectPx) -> f64 {
    r.y + r.height
}

#[inline]
pub fn rect_is_finite(r: RectPx) -> bool {
    r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite()
}

#[inline]
pub fn rect_is_valid(r: RectPx) -> bool {
    rect_is_finite(r) && r.width >= 0.0 && r.height >= 0.0
}

#[inline]
pub fn rect_is_empty(r: RectPx) -> bool {
    !rect_is_valid(r) || r.width <= 1e-9 || r.height <= 1e-9
}

#[inline]
pub fn rect_area(r: RectPx) -> f64 {
    if rect_is_empty(r) {
        0.0
    } else {
        r.width * r.height
    }
}

/// Sanitize potentially non-finite or negative-dimension rectangles into valid `RectPx`.
#[inline]
pub fn sanitize_rect(r: RectPx) -> RectPx {
    let x = if r.x.is_finite() { r.x } else { 0.0 };
    let y = if r.y.is_finite() { r.y } else { 0.0 };
    let w = if r.width.is_finite() && r.width >= 0.0 {
        r.width
    } else {
        0.0
    };
    let h = if r.height.is_finite() && r.height >= 0.0 {
        r.height
    } else {
        0.0
    };
    rect_px(x, y, w, h)
}

/// Exact open intersection of two axis-aligned rectangles (`None` if disjoint or zero-area).
pub fn rect_intersect(a: RectPx, b: RectPx) -> Option<RectPx> {
    if !rect_is_valid(a) || !rect_is_valid(b) {
        return None;
    }
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = rect_right(a).min(rect_right(b));
    let y2 = rect_bottom(a).min(rect_bottom(b));
    let w = x2 - x1;
    let h = y2 - y1;
    if w > 1e-9 && h > 1e-9 {
        Some(rect_px(x1, y1, w, h))
    } else {
        None
    }
}

/// Check whether two rectangles overlap (within tolerance `eps`).
pub fn rect_intersects(a: RectPx, b: RectPx, eps: f64) -> bool {
    if !rect_is_valid(a) || !rect_is_valid(b) {
        return false;
    }
    let e = eps.max(0.0);
    a.x <= rect_right(b) + e
        && rect_right(a) + e >= b.x
        && a.y <= rect_bottom(b) + e
        && rect_bottom(a) + e >= b.y
}

/// Check whether `outer` fully contains `inner` within tolerance `eps`.
pub fn rect_contains_rect(outer: RectPx, inner: RectPx, eps: f64) -> bool {
    if !rect_is_valid(outer) || !rect_is_valid(inner) {
        return false;
    }
    let e = eps.max(0.0);
    outer.x <= inner.x + e
        && outer.y <= inner.y + e
        && rect_right(outer) + e >= rect_right(inner)
        && rect_bottom(outer) + e >= rect_bottom(inner)
}

/// Bounding union of two rectangles.
pub fn rect_union(a: RectPx, b: RectPx) -> RectPx {
    let a = sanitize_rect(a);
    let b = sanitize_rect(b);
    let x1 = a.x.min(b.x);
    let y1 = a.y.min(b.y);
    let x2 = rect_right(a).max(rect_right(b));
    let y2 = rect_bottom(a).max(rect_bottom(b));
    rect_px(x1, y1, (x2 - x1).max(0.0), (y2 - y1).max(0.0))
}

/// Shrink a rectangle inward by `(top, right, bottom, left)` (negative values expand outward).
pub fn rect_inset(r: RectPx, top: f64, right: f64, bottom: f64, left: f64) -> RectPx {
    let x = r.x + left;
    let y = r.y + top;
    let w = (r.width - left - right).max(0.0);
    let h = (r.height - top - bottom).max(0.0);
    rect_px(x, y, w, h)
}

/// Expand a rectangle outward by `(top, right, bottom, left)`.
pub fn rect_outset(r: RectPx, top: f64, right: f64, bottom: f64, left: f64) -> RectPx {
    rect_inset(r, -top, -right, -bottom, -left)
}

/// Center point of a rectangle.
#[inline]
pub fn rect_center(r: RectPx) -> (f64, f64) {
    (r.x + r.width * 0.5, r.y + r.height * 0.5)
}

/// Test whether `(x, y)` lies inside or on the boundary of `r`.
#[inline]
pub fn point_in_rect(x: f64, y: f64, r: RectPx) -> bool {
    rect_is_valid(r) && x >= r.x && x <= rect_right(r) && y >= r.y && y <= rect_bottom(r)
}
