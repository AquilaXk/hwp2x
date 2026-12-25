//! Smart WYSIWYG magnetic alignment guide & distribution engine (Wave 15).
//!
//! Provides:
//! - Magnetic drag & resize snapping (`snap-to-margin`, `snap-to-page-center`, `snap-to-grid`,
//!   `snap-to-sibling-edge`, `snap-to-sibling-center`, and smart equal-spacing guides) producing
//!   [`SnapResult`] with exact visual [`AlignmentGuideLine`] spans.
//! - Complete multi-object alignment, distribution, and size-matching operations:
//!   `AlignLeft`, `AlignCenter`, `AlignRight`, `AlignTop`, `AlignMiddle`, `AlignBottom`,
//!   `DistributeHoriz`, `DistributeVert`, `MatchWidth`, and `MatchHeight`.

use crate::renderer::float_placement::anchor::{FloatBox, GEOM_EPS};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Default magnetic snap capture threshold in display pixels.
pub const DEFAULT_SNAP_THRESHOLD_PX: f64 = 6.0;

/// Default WYSIWYG grid pitch in display pixels.
pub const DEFAULT_GRID_SPACING_PX: f64 = 8.0;

/// Configuration controlling magnetic guide snapping behavior.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SnapConfig {
    /// Maximum distance in pixels at which a dragged edge/center snaps magnetically.
    pub threshold_px: f64,
    pub snap_to_margins: bool,
    pub snap_to_page_center: bool,
    pub snap_to_grid: bool,
    pub grid_spacing_x: f64,
    pub grid_spacing_y: f64,
    pub grid_origin_x: f64,
    pub grid_origin_y: f64,
    pub snap_to_siblings: bool,
    pub snap_to_equal_spacing: bool,
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self {
            threshold_px: DEFAULT_SNAP_THRESHOLD_PX,
            snap_to_margins: true,
            snap_to_page_center: true,
            snap_to_grid: true,
            grid_spacing_x: DEFAULT_GRID_SPACING_PX,
            grid_spacing_y: DEFAULT_GRID_SPACING_PX,
            grid_origin_x: 0.0,
            grid_origin_y: 0.0,
            snap_to_siblings: true,
            snap_to_equal_spacing: true,
        }
    }
}

/// Orientation of a visual alignment guide line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GuideAxis {
    /// Constant X line (`x = position`), drawn from `y = span_start` to `y = span_end`.
    Vertical,
    /// Constant Y line (`y = position`), drawn from `x = span_start` to `x = span_end`.
    Horizontal,
}

/// Semantic source of a visual alignment guide line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GuideKind {
    PageMargin,
    PageCenter,
    SiblingEdge,
    SiblingCenter,
    EqualSpacing,
    Grid,
}

impl GuideKind {
    /// Tie-breaking priority when two snap candidates are equally close (lower value wins).
    const fn priority(self) -> u8 {
        match self {
            Self::SiblingEdge => 0,
            Self::SiblingCenter => 1,
            Self::PageMargin => 2,
            Self::PageCenter => 3,
            Self::EqualSpacing => 4,
            Self::Grid => 5,
        }
    }
}

/// A renderable WYSIWYG alignment guide segment returned inside [`SnapResult`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlignmentGuideLine {
    pub axis: GuideAxis,
    /// Constant X (for `Vertical`) or constant Y (for `Horizontal`).
    pub position: f64,
    /// Visual segment start along the perpendicular axis.
    pub span_start: f64,
    /// Visual segment end along the perpendicular axis.
    pub span_end: f64,
    pub kind: GuideKind,
    /// Sibling object ID when snapped to a sibling edge or center.
    pub source_id: Option<u32>,
}

/// Positioned object participating in magnetic snapping or batch alignment/distribution.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SnapObject {
    pub id: u32,
    pub rect: RectPx,
}

impl SnapObject {
    pub const fn new(id: u32, rect: RectPx) -> Self {
        Self { id, rect }
    }

    pub fn from_float_box(fb: &FloatBox) -> Self {
        Self {
            id: fb.id,
            rect: fb.composite_rect(),
        }
    }

    #[inline]
    pub fn left(&self) -> f64 {
        self.rect.x
    }

    #[inline]
    pub fn right(&self) -> f64 {
        self.rect.x + self.rect.width
    }

    #[inline]
    pub fn center_x(&self) -> f64 {
        self.rect.x + self.rect.width * 0.5
    }

    #[inline]
    pub fn top(&self) -> f64 {
        self.rect.y
    }

    #[inline]
    pub fn bottom(&self) -> f64 {
        self.rect.y + self.rect.height
    }

    #[inline]
    pub fn center_y(&self) -> f64 {
        self.rect.y + self.rect.height * 0.5
    }
}

/// Interactive resize handle for [`MagneticGuideEngine::snap_resize`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResizeHandle {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

impl ResizeHandle {
    const fn moves_left(self) -> bool {
        matches!(self, Self::West | Self::NorthWest | Self::SouthWest)
    }

    const fn moves_right(self) -> bool {
        matches!(self, Self::East | Self::NorthEast | Self::SouthEast)
    }

    const fn moves_top(self) -> bool {
        matches!(self, Self::North | Self::NorthEast | Self::NorthWest)
    }

    const fn moves_bottom(self) -> bool {
        matches!(self, Self::South | Self::SouthEast | Self::SouthWest)
    }
}

/// Output of a magnetic snap query (drag or resize).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapResult {
    pub snapped_rect: RectPx,
    /// Applied horizontal snap displacement (`snapped_rect.x - candidate.x` for moves).
    pub dx: f64,
    /// Applied vertical snap displacement (`snapped_rect.y - candidate.y` for moves).
    pub dy: f64,
    pub snapped_x: bool,
    pub snapped_y: bool,
    /// Visual guide lines coinciding with the final snapped geometry.
    pub guides: Vec<AlignmentGuideLine>,
}

/// Reference frame for [`apply_align_distribute`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum AlignReference {
    /// Align/distribute/match relative to the bounding box of the selected objects themselves.
    #[default]
    SelectionBounds,
    /// Align/distribute/match relative to an explicit page/column margin rectangle.
    PageMargins(RectPx),
    /// Align/match relative to a specific key object ID within the selection.
    KeyObject(u32),
}

/// Alignment, distribution, and size-matching operations for multi-object WYSIWYG layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AlignDistributeOp {
    AlignLeft,
    AlignCenter,
    AlignRight,
    AlignTop,
    AlignMiddle,
    AlignBottom,
    DistributeHoriz,
    DistributeVert,
    MatchWidth,
    MatchHeight,
}

/// Smart WYSIWYG magnetic alignment guide engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MagneticGuideEngine {
    /// Physical sheet rectangle (used for full-page guide line spans).
    pub paper_rect: RectPx,
    /// Printable content/margin rectangle (used for margin & page-center snapping).
    pub margin_rect: RectPx,
    /// Optional multi-column rectangles whose edges also act as margin snap targets.
    pub column_rects: Vec<RectPx>,
    pub config: SnapConfig,
}

impl MagneticGuideEngine {
    pub fn new(paper_rect: RectPx, margin_rect: RectPx, config: SnapConfig) -> Self {
        Self {
            paper_rect,
            margin_rect,
            column_rects: Vec::new(),
            config,
        }
    }

    pub fn with_columns(mut self, columns: Vec<RectPx>) -> Self {
        self.column_rects = columns;
        self
    }

    /// Snap a dragged rectangle `candidate` against margins, page center, siblings, equal-spacing
    /// gaps, and grid, returning the adjusted rectangle and all coincident visual guide lines.
    pub fn snap_move(
        &self,
        candidate: RectPx,
        moving_id: Option<u32>,
        siblings: &[SnapObject],
    ) -> SnapResult {
        let thresh = self.config.threshold_px.max(0.0);
        let active_siblings: Vec<SnapObject> = siblings
            .iter()
            .copied()
            .filter(|s| moving_id != Some(s.id))
            .collect();

        let cand_xs = [
            candidate.x,
            candidate.x + candidate.width * 0.5,
            candidate.x + candidate.width,
        ];
        let cand_ys = [
            candidate.y,
            candidate.y + candidate.height * 0.5,
            candidate.y + candidate.height,
        ];

        // Collect 1D snap candidates along X and Y.
        let x_targets = self.collect_x_targets(&active_siblings);
        let y_targets = self.collect_y_targets(&active_siblings);

        let mut best_x = pick_best_move_delta(&cand_xs, &x_targets, thresh);
        let mut best_y = pick_best_move_delta(&cand_ys, &y_targets, thresh);

        // Check equal-spacing snap between horizontally/vertically ordered siblings.
        if self.config.snap_to_equal_spacing && active_siblings.len() >= 2 {
            if let Some(eq_dx) = find_equal_spacing_delta_x(candidate, &active_siblings, thresh) {
                best_x = choose_closer_delta(best_x, (eq_dx, GuideKind::EqualSpacing));
            }
            if let Some(eq_dy) = find_equal_spacing_delta_y(candidate, &active_siblings, thresh) {
                best_y = choose_closer_delta(best_y, (eq_dy, GuideKind::EqualSpacing));
            }
        }

        // Grid fallback (or closer grid match) if enabled.
        if self.config.snap_to_grid
            && self.config.grid_spacing_x > GEOM_EPS
            && let Some(gdx) = snap_to_grid_delta(
                candidate.x,
                self.config.grid_origin_x,
                self.config.grid_spacing_x,
                thresh,
            )
        {
            best_x = choose_closer_delta(best_x, (gdx, GuideKind::Grid));
        }
        if self.config.snap_to_grid
            && self.config.grid_spacing_y > GEOM_EPS
            && let Some(gdy) = snap_to_grid_delta(
                candidate.y,
                self.config.grid_origin_y,
                self.config.grid_spacing_y,
                thresh,
            )
        {
            best_y = choose_closer_delta(best_y, (gdy, GuideKind::Grid));
        }

        let (dx, snapped_x, x_kind) = match best_x {
            Some((d, k)) => (d, true, Some(k)),
            None => (0.0, false, None),
        };
        let (dy, snapped_y, y_kind) = match best_y {
            Some((d, k)) => (d, true, Some(k)),
            None => (0.0, false, None),
        };

        let snapped_rect = RectPx {
            x: candidate.x + dx,
            y: candidate.y + dy,
            width: candidate.width,
            height: candidate.height,
        };

        // Emit all visual guides that coincide with the final snapped geometry.
        let mut guides = Vec::new();
        if snapped_x {
            self.collect_coincident_x_guides(
                snapped_rect,
                &x_targets,
                &active_siblings,
                x_kind,
                &mut guides,
            );
        }
        if snapped_y {
            self.collect_coincident_y_guides(
                snapped_rect,
                &y_targets,
                &active_siblings,
                y_kind,
                &mut guides,
            );
        }

        SnapResult {
            snapped_rect,
            dx,
            dy,
            snapped_x,
            snapped_y,
            guides,
        }
    }

    /// Snap the active edge(s) of a resize operation without moving the anchored opposite edge(s).
    pub fn snap_resize(
        &self,
        original: RectPx,
        proposed: RectPx,
        handle: ResizeHandle,
        moving_id: Option<u32>,
        siblings: &[SnapObject],
        min_size_px: f64,
    ) -> SnapResult {
        let thresh = self.config.threshold_px.max(0.0);
        let min_sz = min_size_px.max(1.0);
        let active_siblings: Vec<SnapObject> = siblings
            .iter()
            .copied()
            .filter(|s| moving_id != Some(s.id))
            .collect();

        let x_targets = self.collect_x_targets(&active_siblings);
        let y_targets = self.collect_y_targets(&active_siblings);

        let mut left = proposed.x;
        let mut right = proposed.x + proposed.width;
        let mut top = proposed.y;
        let mut bottom = proposed.y + proposed.height;

        let mut snapped_x = false;
        let mut snapped_y = false;
        let mut dx = 0.0;
        let mut dy = 0.0;
        let mut x_kind = None;
        let mut y_kind = None;

        if handle.moves_left() {
            let anchor_right = original.x + original.width;
            let mut best = pick_best_move_delta(&[left], &x_targets, thresh);
            if self.config.snap_to_grid
                && self.config.grid_spacing_x > GEOM_EPS
                && let Some(gd) = snap_to_grid_delta(
                    left,
                    self.config.grid_origin_x,
                    self.config.grid_spacing_x,
                    thresh,
                )
            {
                best = choose_closer_delta(best, (gd, GuideKind::Grid));
            }
            if let Some((d, k)) = best {
                let new_left = left + d;
                if anchor_right - new_left >= min_sz - GEOM_EPS {
                    left = new_left;
                    right = anchor_right;
                    dx = d;
                    snapped_x = true;
                    x_kind = Some(k);
                }
            }
        } else if handle.moves_right() {
            let anchor_left = original.x;
            let mut best = pick_best_move_delta(&[right], &x_targets, thresh);
            if self.config.snap_to_grid
                && self.config.grid_spacing_x > GEOM_EPS
                && let Some(gd) = snap_to_grid_delta(
                    right,
                    self.config.grid_origin_x,
                    self.config.grid_spacing_x,
                    thresh,
                )
            {
                best = choose_closer_delta(best, (gd, GuideKind::Grid));
            }
            if let Some((d, k)) = best {
                let new_right = right + d;
                if new_right - anchor_left >= min_sz - GEOM_EPS {
                    left = anchor_left;
                    right = new_right;
                    dx = d;
                    snapped_x = true;
                    x_kind = Some(k);
                }
            }
        }

        if handle.moves_top() {
            let anchor_bottom = original.y + original.height;
            let mut best = pick_best_move_delta(&[top], &y_targets, thresh);
            if self.config.snap_to_grid
                && self.config.grid_spacing_y > GEOM_EPS
                && let Some(gd) = snap_to_grid_delta(
                    top,
                    self.config.grid_origin_y,
                    self.config.grid_spacing_y,
                    thresh,
                )
            {
                best = choose_closer_delta(best, (gd, GuideKind::Grid));
            }
            if let Some((d, k)) = best {
                let new_top = top + d;
                if anchor_bottom - new_top >= min_sz - GEOM_EPS {
                    top = new_top;
                    bottom = anchor_bottom;
                    dy = d;
                    snapped_y = true;
                    y_kind = Some(k);
                }
            }
        } else if handle.moves_bottom() {
            let anchor_top = original.y;
            let mut best = pick_best_move_delta(&[bottom], &y_targets, thresh);
            if self.config.snap_to_grid
                && self.config.grid_spacing_y > GEOM_EPS
                && let Some(gd) = snap_to_grid_delta(
                    bottom,
                    self.config.grid_origin_y,
                    self.config.grid_spacing_y,
                    thresh,
                )
            {
                best = choose_closer_delta(best, (gd, GuideKind::Grid));
            }
            if let Some((d, k)) = best {
                let new_bottom = bottom + d;
                if new_bottom - anchor_top >= min_sz - GEOM_EPS {
                    top = anchor_top;
                    bottom = new_bottom;
                    dy = d;
                    snapped_y = true;
                    y_kind = Some(k);
                }
            }
        }

        let snapped_rect = RectPx {
            x: left,
            y: top,
            width: (right - left).max(min_sz),
            height: (bottom - top).max(min_sz),
        };

        let mut guides = Vec::new();
        if snapped_x {
            let edge_x = if handle.moves_left() { left } else { right };
            self.collect_edge_guides_for_pos(
                GuideAxis::Vertical,
                edge_x,
                snapped_rect,
                &x_targets,
                x_kind,
                &mut guides,
            );
        }
        if snapped_y {
            let edge_y = if handle.moves_top() { top } else { bottom };
            self.collect_edge_guides_for_pos(
                GuideAxis::Horizontal,
                edge_y,
                snapped_rect,
                &y_targets,
                y_kind,
                &mut guides,
            );
        }

        SnapResult {
            snapped_rect,
            dx,
            dy,
            snapped_x,
            snapped_y,
            guides,
        }
    }

    fn collect_x_targets(&self, siblings: &[SnapObject]) -> Vec<SnapTarget1D> {
        let mut targets = Vec::new();
        if self.config.snap_to_margins {
            targets.push(SnapTarget1D {
                pos: self.margin_rect.x,
                kind: GuideKind::PageMargin,
                source_id: None,
                ref_span: (
                    self.paper_rect.y,
                    self.paper_rect.y + self.paper_rect.height,
                ),
            });
            targets.push(SnapTarget1D {
                pos: self.margin_rect.x + self.margin_rect.width,
                kind: GuideKind::PageMargin,
                source_id: None,
                ref_span: (
                    self.paper_rect.y,
                    self.paper_rect.y + self.paper_rect.height,
                ),
            });
            for col in &self.column_rects {
                targets.push(SnapTarget1D {
                    pos: col.x,
                    kind: GuideKind::PageMargin,
                    source_id: None,
                    ref_span: (col.y, col.y + col.height),
                });
                targets.push(SnapTarget1D {
                    pos: col.x + col.width,
                    kind: GuideKind::PageMargin,
                    source_id: None,
                    ref_span: (col.y, col.y + col.height),
                });
            }
        }
        if self.config.snap_to_page_center {
            targets.push(SnapTarget1D {
                pos: self.margin_rect.x + self.margin_rect.width * 0.5,
                kind: GuideKind::PageCenter,
                source_id: None,
                ref_span: (
                    self.paper_rect.y,
                    self.paper_rect.y + self.paper_rect.height,
                ),
            });
        }
        if self.config.snap_to_siblings {
            for s in siblings {
                let span = (s.top(), s.bottom());
                targets.push(SnapTarget1D {
                    pos: s.left(),
                    kind: GuideKind::SiblingEdge,
                    source_id: Some(s.id),
                    ref_span: span,
                });
                targets.push(SnapTarget1D {
                    pos: s.center_x(),
                    kind: GuideKind::SiblingCenter,
                    source_id: Some(s.id),
                    ref_span: span,
                });
                targets.push(SnapTarget1D {
                    pos: s.right(),
                    kind: GuideKind::SiblingEdge,
                    source_id: Some(s.id),
                    ref_span: span,
                });
            }
        }
        targets
    }

    fn collect_y_targets(&self, siblings: &[SnapObject]) -> Vec<SnapTarget1D> {
        let mut targets = Vec::new();
        if self.config.snap_to_margins {
            targets.push(SnapTarget1D {
                pos: self.margin_rect.y,
                kind: GuideKind::PageMargin,
                source_id: None,
                ref_span: (self.paper_rect.x, self.paper_rect.x + self.paper_rect.width),
            });
            targets.push(SnapTarget1D {
                pos: self.margin_rect.y + self.margin_rect.height,
                kind: GuideKind::PageMargin,
                source_id: None,
                ref_span: (self.paper_rect.x, self.paper_rect.x + self.paper_rect.width),
            });
        }
        if self.config.snap_to_page_center {
            targets.push(SnapTarget1D {
                pos: self.margin_rect.y + self.margin_rect.height * 0.5,
                kind: GuideKind::PageCenter,
                source_id: None,
                ref_span: (self.paper_rect.x, self.paper_rect.x + self.paper_rect.width),
            });
        }
        if self.config.snap_to_siblings {
            for s in siblings {
                let span = (s.left(), s.right());
                targets.push(SnapTarget1D {
                    pos: s.top(),
                    kind: GuideKind::SiblingEdge,
                    source_id: Some(s.id),
                    ref_span: span,
                });
                targets.push(SnapTarget1D {
                    pos: s.center_y(),
                    kind: GuideKind::SiblingCenter,
                    source_id: Some(s.id),
                    ref_span: span,
                });
                targets.push(SnapTarget1D {
                    pos: s.bottom(),
                    kind: GuideKind::SiblingEdge,
                    source_id: Some(s.id),
                    ref_span: span,
                });
            }
        }
        targets
    }

    fn collect_coincident_x_guides(
        &self,
        rect: RectPx,
        targets: &[SnapTarget1D],
        siblings: &[SnapObject],
        primary_kind: Option<GuideKind>,
        out: &mut Vec<AlignmentGuideLine>,
    ) {
        let xs = [rect.x, rect.x + rect.width * 0.5, rect.x + rect.width];
        let mut emitted_non_grid = false;
        for &pos in &xs {
            for t in targets {
                if (pos - t.pos).abs() <= 1e-4 {
                    let span_start = t.ref_span.0.min(rect.y);
                    let span_end = t.ref_span.1.max(rect.y + rect.height);
                    push_unique_guide(
                        out,
                        AlignmentGuideLine {
                            axis: GuideAxis::Vertical,
                            position: t.pos,
                            span_start,
                            span_end,
                            kind: t.kind,
                            source_id: t.source_id,
                        },
                    );
                    emitted_non_grid = true;
                }
            }
        }
        if primary_kind == Some(GuideKind::EqualSpacing)
            && let Some(guide) = build_equal_spacing_guide_x(rect, siblings)
        {
            push_unique_guide(out, guide);
            emitted_non_grid = true;
        }
        if !emitted_non_grid && primary_kind == Some(GuideKind::Grid) {
            push_unique_guide(
                out,
                AlignmentGuideLine {
                    axis: GuideAxis::Vertical,
                    position: rect.x,
                    span_start: self.paper_rect.y,
                    span_end: self.paper_rect.y + self.paper_rect.height,
                    kind: GuideKind::Grid,
                    source_id: None,
                },
            );
        }
    }

    fn collect_coincident_y_guides(
        &self,
        rect: RectPx,
        targets: &[SnapTarget1D],
        siblings: &[SnapObject],
        primary_kind: Option<GuideKind>,
        out: &mut Vec<AlignmentGuideLine>,
    ) {
        let ys = [rect.y, rect.y + rect.height * 0.5, rect.y + rect.height];
        let mut emitted_non_grid = false;
        for &pos in &ys {
            for t in targets {
                if (pos - t.pos).abs() <= 1e-4 {
                    let span_start = t.ref_span.0.min(rect.x);
                    let span_end = t.ref_span.1.max(rect.x + rect.width);
                    push_unique_guide(
                        out,
                        AlignmentGuideLine {
                            axis: GuideAxis::Horizontal,
                            position: t.pos,
                            span_start,
                            span_end,
                            kind: t.kind,
                            source_id: t.source_id,
                        },
                    );
                    emitted_non_grid = true;
                }
            }
        }
        if primary_kind == Some(GuideKind::EqualSpacing)
            && let Some(guide) = build_equal_spacing_guide_y(rect, siblings)
        {
            push_unique_guide(out, guide);
            emitted_non_grid = true;
        }
        if !emitted_non_grid && primary_kind == Some(GuideKind::Grid) {
            push_unique_guide(
                out,
                AlignmentGuideLine {
                    axis: GuideAxis::Horizontal,
                    position: rect.y,
                    span_start: self.paper_rect.x,
                    span_end: self.paper_rect.x + self.paper_rect.width,
                    kind: GuideKind::Grid,
                    source_id: None,
                },
            );
        }
    }

    fn collect_edge_guides_for_pos(
        &self,
        axis: GuideAxis,
        pos: f64,
        rect: RectPx,
        targets: &[SnapTarget1D],
        primary_kind: Option<GuideKind>,
        out: &mut Vec<AlignmentGuideLine>,
    ) {
        let mut emitted = false;
        for t in targets {
            if (pos - t.pos).abs() <= 1e-4 {
                let (span_start, span_end) = match axis {
                    GuideAxis::Vertical => (
                        t.ref_span.0.min(rect.y),
                        t.ref_span.1.max(rect.y + rect.height),
                    ),
                    GuideAxis::Horizontal => (
                        t.ref_span.0.min(rect.x),
                        t.ref_span.1.max(rect.x + rect.width),
                    ),
                };
                push_unique_guide(
                    out,
                    AlignmentGuideLine {
                        axis,
                        position: t.pos,
                        span_start,
                        span_end,
                        kind: t.kind,
                        source_id: t.source_id,
                    },
                );
                emitted = true;
            }
        }
        if !emitted && primary_kind == Some(GuideKind::Grid) {
            let (span_start, span_end) = match axis {
                GuideAxis::Vertical => (
                    self.paper_rect.y,
                    self.paper_rect.y + self.paper_rect.height,
                ),
                GuideAxis::Horizontal => {
                    (self.paper_rect.x, self.paper_rect.x + self.paper_rect.width)
                }
            };
            push_unique_guide(
                out,
                AlignmentGuideLine {
                    axis,
                    position: pos,
                    span_start,
                    span_end,
                    kind: GuideKind::Grid,
                    source_id: None,
                },
            );
        }
    }
}

/// Apply one of the 10 alignment, distribution, or size-matching operations to `objects`,
/// preserving the original slice ordering in the returned [`Vec<SnapObject>`].
pub fn apply_align_distribute(
    objects: &[SnapObject],
    op: AlignDistributeOp,
    reference: AlignReference,
) -> Vec<SnapObject> {
    if objects.is_empty() {
        return Vec::new();
    }
    let mut result = objects.to_vec();

    // Compute reference bounding box for Align* and Match*.
    let ref_rect = resolve_reference_rect(objects, reference);

    match op {
        AlignDistributeOp::AlignLeft => {
            for obj in &mut result {
                obj.rect.x = ref_rect.x;
            }
        }
        AlignDistributeOp::AlignCenter => {
            let target_cx = ref_rect.x + ref_rect.width * 0.5;
            for obj in &mut result {
                obj.rect.x = target_cx - obj.rect.width * 0.5;
            }
        }
        AlignDistributeOp::AlignRight => {
            let target_r = ref_rect.x + ref_rect.width;
            for obj in &mut result {
                obj.rect.x = target_r - obj.rect.width;
            }
        }
        AlignDistributeOp::AlignTop => {
            for obj in &mut result {
                obj.rect.y = ref_rect.y;
            }
        }
        AlignDistributeOp::AlignMiddle => {
            let target_cy = ref_rect.y + ref_rect.height * 0.5;
            for obj in &mut result {
                obj.rect.y = target_cy - obj.rect.height * 0.5;
            }
        }
        AlignDistributeOp::AlignBottom => {
            let target_b = ref_rect.y + ref_rect.height;
            for obj in &mut result {
                obj.rect.y = target_b - obj.rect.height;
            }
        }
        AlignDistributeOp::DistributeHoriz => {
            distribute_axis(&mut result, true, reference);
        }
        AlignDistributeOp::DistributeVert => {
            distribute_axis(&mut result, false, reference);
        }
        AlignDistributeOp::MatchWidth => {
            let target_w = match reference {
                AlignReference::PageMargins(r) => r.width.max(0.0),
                AlignReference::KeyObject(key_id) => objects
                    .iter()
                    .find(|o| o.id == key_id)
                    .map_or_else(|| max_width(objects), |o| o.rect.width),
                AlignReference::SelectionBounds => max_width(objects),
            };
            for obj in &mut result {
                obj.rect.width = target_w;
            }
        }
        AlignDistributeOp::MatchHeight => {
            let target_h = match reference {
                AlignReference::PageMargins(r) => r.height.max(0.0),
                AlignReference::KeyObject(key_id) => objects
                    .iter()
                    .find(|o| o.id == key_id)
                    .map_or_else(|| max_height(objects), |o| o.rect.height),
                AlignReference::SelectionBounds => max_height(objects),
            };
            for obj in &mut result {
                obj.rect.height = target_h;
            }
        }
    }

    result
}

fn distribute_axis(objects: &mut [SnapObject], horizontal: bool, reference: AlignReference) {
    let n = objects.len();
    if n < 2 {
        return;
    }
    if n == 2 && !matches!(reference, AlignReference::PageMargins(_)) {
        return;
    }

    // Sort indices stably by leading edge along the chosen axis.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&ia, &ib| {
        let a = if horizontal {
            objects[ia].rect.x
        } else {
            objects[ia].rect.y
        };
        let b = if horizontal {
            objects[ib].rect.x
        } else {
            objects[ib].rect.y
        };
        a.total_cmp(&b).then_with(|| ia.cmp(&ib))
    });

    let total_item_size: f64 = order
        .iter()
        .map(|&i| {
            if horizontal {
                objects[i].rect.width
            } else {
                objects[i].rect.height
            }
        })
        .sum();

    let (span_start, span_end) = match reference {
        AlignReference::PageMargins(r) => {
            if horizontal {
                (r.x, r.x + r.width)
            } else {
                (r.y, r.y + r.height)
            }
        }
        AlignReference::SelectionBounds | AlignReference::KeyObject(_) => {
            let first = objects[*order.first().unwrap()];
            let last = objects[*order.last().unwrap()];
            if horizontal {
                (first.left(), last.right())
            } else {
                (first.top(), last.bottom())
            }
        }
    };

    let gap = ((span_end - span_start) - total_item_size) / ((n - 1) as f64);
    let mut cursor = span_start;
    for &idx in &order {
        if horizontal {
            objects[idx].rect.x = cursor;
            cursor += objects[idx].rect.width + gap;
        } else {
            objects[idx].rect.y = cursor;
            cursor += objects[idx].rect.height + gap;
        }
    }
}

fn resolve_reference_rect(objects: &[SnapObject], reference: AlignReference) -> RectPx {
    match reference {
        AlignReference::PageMargins(r) => r,
        AlignReference::KeyObject(key_id) => objects
            .iter()
            .find(|o| o.id == key_id)
            .map_or_else(|| selection_bounds(objects), |o| o.rect),
        AlignReference::SelectionBounds => selection_bounds(objects),
    }
}

fn selection_bounds(objects: &[SnapObject]) -> RectPx {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for o in objects {
        min_x = min_x.min(o.left());
        min_y = min_y.min(o.top());
        max_x = max_x.max(o.right());
        max_y = max_y.max(o.bottom());
    }
    if !min_x.is_finite() {
        return RectPx {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
    }
    RectPx {
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.0),
        height: (max_y - min_y).max(0.0),
    }
}

fn max_width(objects: &[SnapObject]) -> f64 {
    objects.iter().map(|o| o.rect.width).fold(0.0f64, f64::max)
}

fn max_height(objects: &[SnapObject]) -> f64 {
    objects.iter().map(|o| o.rect.height).fold(0.0f64, f64::max)
}

#[derive(Debug, Clone, Copy)]
struct SnapTarget1D {
    pos: f64,
    kind: GuideKind,
    source_id: Option<u32>,
    ref_span: (f64, f64),
}

fn pick_best_move_delta(
    cand_coords: &[f64],
    targets: &[SnapTarget1D],
    thresh: f64,
) -> Option<(f64, GuideKind)> {
    let mut best: Option<(f64, GuideKind)> = None;
    for &c in cand_coords {
        for t in targets {
            let delta = t.pos - c;
            if delta.abs() <= thresh + GEOM_EPS {
                best = choose_closer_delta(best, (delta, t.kind));
            }
        }
    }
    best
}

fn choose_closer_delta(
    current: Option<(f64, GuideKind)>,
    candidate: (f64, GuideKind),
) -> Option<(f64, GuideKind)> {
    match current {
        None => Some(candidate),
        Some((cur_d, cur_k)) => {
            let diff = candidate.0.abs() - cur_d.abs();
            if diff < -1e-4 || (diff.abs() <= 1e-4 && candidate.1.priority() < cur_k.priority()) {
                Some(candidate)
            } else {
                Some((cur_d, cur_k))
            }
        }
    }
}

fn snap_to_grid_delta(coord: f64, origin: f64, spacing: f64, thresh: f64) -> Option<f64> {
    if spacing <= GEOM_EPS {
        return None;
    }
    let snapped = origin + ((coord - origin) / spacing).round() * spacing;
    let delta = snapped - coord;
    if delta.abs() <= thresh + GEOM_EPS {
        Some(delta)
    } else {
        None
    }
}

fn find_equal_spacing_delta_x(cand: RectPx, siblings: &[SnapObject], thresh: f64) -> Option<f64> {
    let mut sorted = siblings.to_vec();
    sorted.sort_by(|a, b| a.left().total_cmp(&b.left()));

    let mut best_delta: Option<f64> = None;
    for pair in sorted.windows(2) {
        let gap = pair[1].left() - pair[0].right();
        if gap < -GEOM_EPS {
            continue;
        }
        // Candidate placed to the right of pair[1] with matching `gap`, or to the left of pair[0].
        let target_right_x = pair[1].right() + gap;
        let target_left_x = pair[0].left() - gap - cand.width;
        for target_x in [target_right_x, target_left_x] {
            let d = target_x - cand.x;
            if d.abs() <= thresh + GEOM_EPS {
                best_delta = match best_delta {
                    Some(prev) if prev.abs() <= d.abs() => Some(prev),
                    _ => Some(d),
                };
            }
        }
    }
    best_delta
}

fn find_equal_spacing_delta_y(cand: RectPx, siblings: &[SnapObject], thresh: f64) -> Option<f64> {
    let mut sorted = siblings.to_vec();
    sorted.sort_by(|a, b| a.top().total_cmp(&b.top()));

    let mut best_delta: Option<f64> = None;
    for pair in sorted.windows(2) {
        let gap = pair[1].top() - pair[0].bottom();
        if gap < -GEOM_EPS {
            continue;
        }
        let target_below_y = pair[1].bottom() + gap;
        let target_above_y = pair[0].top() - gap - cand.height;
        for target_y in [target_below_y, target_above_y] {
            let d = target_y - cand.y;
            if d.abs() <= thresh + GEOM_EPS {
                best_delta = match best_delta {
                    Some(prev) if prev.abs() <= d.abs() => Some(prev),
                    _ => Some(d),
                };
            }
        }
    }
    best_delta
}

fn build_equal_spacing_guide_x(
    rect: RectPx,
    siblings: &[SnapObject],
) -> Option<AlignmentGuideLine> {
    let mut sorted = siblings.to_vec();
    sorted.sort_by(|a, b| a.left().total_cmp(&b.left()));
    for pair in sorted.windows(2) {
        let gap = pair[1].left() - pair[0].right();
        if gap < -GEOM_EPS {
            continue;
        }
        let mid_y = rect.y + rect.height * 0.5;
        if (rect.x - (pair[1].right() + gap)).abs() <= 1e-3 {
            return Some(AlignmentGuideLine {
                axis: GuideAxis::Horizontal,
                position: mid_y,
                span_start: pair[1].right(),
                span_end: rect.x,
                kind: GuideKind::EqualSpacing,
                source_id: Some(pair[1].id),
            });
        }
        if ((rect.x + rect.width) - (pair[0].left() - gap)).abs() <= 1e-3 {
            return Some(AlignmentGuideLine {
                axis: GuideAxis::Horizontal,
                position: mid_y,
                span_start: rect.x + rect.width,
                span_end: pair[0].left(),
                kind: GuideKind::EqualSpacing,
                source_id: Some(pair[0].id),
            });
        }
    }
    None
}

fn build_equal_spacing_guide_y(
    rect: RectPx,
    siblings: &[SnapObject],
) -> Option<AlignmentGuideLine> {
    let mut sorted = siblings.to_vec();
    sorted.sort_by(|a, b| a.top().total_cmp(&b.top()));
    for pair in sorted.windows(2) {
        let gap = pair[1].top() - pair[0].bottom();
        if gap < -GEOM_EPS {
            continue;
        }
        let mid_x = rect.x + rect.width * 0.5;
        if (rect.y - (pair[1].bottom() + gap)).abs() <= 1e-3 {
            return Some(AlignmentGuideLine {
                axis: GuideAxis::Vertical,
                position: mid_x,
                span_start: pair[1].bottom(),
                span_end: rect.y,
                kind: GuideKind::EqualSpacing,
                source_id: Some(pair[1].id),
            });
        }
        if ((rect.y + rect.height) - (pair[0].top() - gap)).abs() <= 1e-3 {
            return Some(AlignmentGuideLine {
                axis: GuideAxis::Vertical,
                position: mid_x,
                span_start: rect.y + rect.height,
                span_end: pair[0].top(),
                kind: GuideKind::EqualSpacing,
                source_id: Some(pair[0].id),
            });
        }
    }
    None
}

fn push_unique_guide(out: &mut Vec<AlignmentGuideLine>, g: AlignmentGuideLine) {
    let duplicate = out.iter().any(|existing| {
        existing.axis == g.axis
            && existing.kind == g.kind
            && existing.source_id == g.source_id
            && (existing.position - g.position).abs() <= 1e-4
    });
    if !duplicate {
        out.push(g);
    }
}
