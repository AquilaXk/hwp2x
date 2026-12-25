//! Deep 2D float placement, atomic caption binding, contour extraction, container scoping,
//! and text-wrap exclusion engine (Wave 7A + Campaign 2 v2 upgrades).
//!
//! Modularized into:
//! - [`anchor`]: `FloatBox`, `FloatWrapMode`, `AnchorContext`, `resolve_float_rect`
//!   (`HorzRelTo`/`VertRelTo`, `Inside`/`Outside` facing-page mirroring, `out_margin`,
//!   page/column clamping, and `allow_overlap == false` collision push-down).
//! - [`exclusion`]: `FloatExclusionField` exact 2D interval-subtraction algebra with O(1)
//!   `u64` quantized 16pt vertical band bitmask fast-path pre-filtering for `Square`, `Tight`,
//!   `Through`, `TopAndBottom`, `TextFlowSide`, and `BehindText`/`InFrontOfText`.
//! - [`contour`]: `Tight`/`Through` contour polygon extractor for vector `RichShapeObject`s
//!   and transparent RGBA/PNG raster images (Marching Squares + Ramer-Douglas-Peucker +
//!   outward `out_margin` polygon inflation).
//! - [`scope`]: `AnchorContainerScope` (`BodyPage`, `BodyColumn`, `Header`, `Footer`,
//!   `MasterPage`, `TableCell`, `TextBox`) float scoping & Hancom caption auto-numbering
//!   (`표 1`, `그림 1`, `수식 1` with `NumberFormat` & section restart).
//! - [`caption`]: `CaptionLayout` atomic caption binding (`Top`/`Bottom`/`Left`/`Right`,
//!   `gap`, `width`, `full_size`, combined envelope).

pub mod anchor;
pub mod caption;
pub mod contour;
pub mod exclusion;
pub mod pro;
pub mod scope;
pub mod solver_pro;

#[cfg(test)]
mod tests;

pub use crate::model::shapes::{
    CaptionSide, HorzObjAlign, HorzRelTo, ObjNumberingType, SizeRelTo, TextFlowSide, VertObjAlign,
    VertRelTo,
};
pub use anchor::{
    AnchorContext, ContourPolygon, FloatBox, FloatMargins, FloatPlacementRequest, FloatWrapMode,
    ResolvedFloat, hwp_unit_to_px, rects_overlap, resolve_float_rect, resolve_horz_align,
    resolve_vert_align,
};
pub use caption::{
    CaptionLayout, CaptionSpec, compute_caption_layout, layout_caption_with_measurer,
    resolve_caption_width, union_rects,
};
pub use contour::{
    ALPHA_THRESHOLD, ContourExtractError, DEFAULT_RDP_EPSILON_PX, ImageContourResult,
    MAX_ANALYSIS_DIM, MAX_CONTOUR_VERTICES, MIN_THROUGH_LANE_PX, convex_hull_monotone_chain,
    extract_png_contour, extract_rgba_contour, extract_shape_contour,
    extract_shape_contour_with_margin, inflate_contour_polygon, marching_squares_contours,
    polygon_signed_area, rdp_simplify, rdp_simplify_closed,
};
pub use exclusion::{
    EXCLUSION_BAND_HEIGHT_PT, EXCLUSION_BAND_HEIGHT_PX, FloatExclusionField, apply_text_flow_side,
    contour_through_spans, contour_tight_span, float_vertical_band_mask, subtract_interval,
    vertical_band_mask,
};
pub use scope::{
    AnchorContainerScope, CaptionNumberingRule, CaptionNumberingTracker, FormattedCaptionNumber,
    ScopedAnchorContext, ScopedFloatManager, ScopedFloatPlacement, resolve_scoped_float,
};

/// High-level page float placement coordinator combining anchor resolution,
/// overlap avoidance, deferred-float tracking, and exclusion-field registration.
#[derive(Debug, Clone, Default)]
pub struct FloatPlacementEngine {
    field: FloatExclusionField,
    deferred: Vec<FloatPlacementRequest>,
}

impl FloatPlacementEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Place a float onto the active page/column.
    ///
    /// If `resolved.overflows_page` is true and `defer_on_overflow` is true, the request is
    /// queued into `deferred()` for the next page/column instead of being registered on this page.
    pub fn place_float(
        &mut self,
        req: FloatPlacementRequest,
        ctx: &AnchorContext,
        defer_on_overflow: bool,
    ) -> ResolvedFloat {
        let resolved = resolve_float_rect(&req, ctx, self.field.floats());
        if resolved.overflows_page && defer_on_overflow {
            self.deferred.push(req);
        } else {
            self.field.push(resolved.float_box.clone());
        }
        resolved
    }

    pub fn field(&self) -> &FloatExclusionField {
        &self.field
    }

    pub fn field_mut(&mut self) -> &mut FloatExclusionField {
        &mut self.field
    }

    pub fn deferred(&self) -> &[FloatPlacementRequest] {
        &self.deferred
    }

    pub fn take_deferred(&mut self) -> Vec<FloatPlacementRequest> {
        std::mem::take(&mut self.deferred)
    }
}
