//! Multi-column float reflow, bit-packed poly-wrap cache, recursive group wrap hulls,
//! and WYSIWYG magnetic alignment guides (Wave 15).
//!
//! Modularized into:
//! - [`column_floats`]: Multi-column & cross-page float reflow solver ([`MultiColumnFloatSolver`]),
//!   spanning floats, priority/FIFO [`DeferredFloatQueue`], `KeepWithAnchor` vs `AllowDefer`,
//!   and footnote-area vs bottom-float collision avoidance.
//! - [`poly_wrap`]: Bit-packed `[u64; 16]` (1,024-bucket) [`StripMaskCache`] for O(1) scanline wrap
//!   queries, concave polygon `EvenOdd`/`NonZero` winding & hole scanline intersection, adaptive
//!   cubic/quadratic Bezier flattening, and outward offset-polygon Minkowski inflation.
//! - [`group_wrap`]: Recursive `ContainerShape` & multi-object composite wrap hull builder
//!   ([`GroupHullMode::TightUnion`] planar boolean union & [`GroupHullMode::ConvexHull`]) plus
//!   topmost z-order hit-testing.
//! - [`guides`]: Smart WYSIWYG magnetic alignment guide & resize snap engine
//!   ([`MagneticGuideEngine`], [`SnapResult`]) and batch alignment/distribution/size-matching ops.

pub mod column_floats;
pub mod group_wrap;
pub mod guides;
pub mod poly_wrap;

#[cfg(test)]
mod tests;

pub use column_floats::{
    ColumnFloatRequest, ColumnSpanPolicy, ColumnSpec, DEFAULT_FOOTNOTE_GAP_PX, DEFAULT_MAX_DEFERS,
    DeferReason, DeferredFloatEntry, DeferredFloatQueue, FloatDeferPolicy, MultiColumnFloatSolver,
    MultiColumnPageSpec, PlacedColumnFloat, PlacementOutcome,
};
pub use group_wrap::{
    Affine2D, GroupCompositeHull, GroupHitResult, GroupHullMode, GroupMemberInput,
    TransformedGroupChild, build_container_group_hull, build_multi_object_group_hull,
    compute_planar_union_contours,
};
pub use guides::{
    AlignDistributeOp, AlignReference, AlignmentGuideLine, DEFAULT_GRID_SPACING_PX,
    DEFAULT_SNAP_THRESHOLD_PX, GuideAxis, GuideKind, MagneticGuideEngine, ResizeHandle, SnapConfig,
    SnapObject, SnapResult, apply_align_distribute,
};
pub use poly_wrap::{
    BezierCommand, DEFAULT_BEZIER_FLATNESS_PX, DEFAULT_BEZIER_MAX_DEPTH, DEFAULT_MITER_LIMIT,
    JoinStyle, STRIP_BUCKETS, STRIP_WORDS, StripMaskCache, StripMaskDomain, StripRowMask,
    WindingRule, contour_from_bezier_path, exact_band_occupied_spans, flatten_bezier_path,
    flatten_cubic_bezier_adaptive, flatten_quad_bezier_adaptive, minkowski_inflate_contour,
    minkowski_inflate_ring, point_in_polygon_winding, scanline_intersections_winding,
};
