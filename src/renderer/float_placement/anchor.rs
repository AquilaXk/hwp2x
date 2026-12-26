//! Anchor coordinate resolution, facing-page `Inside`/`Outside` mirroring,
//! outer-margin expansion, page/column clamping, and `allow_overlap == false`
//! vertical push-down collision solver.

use crate::model::shapes::{
    CommonObjAttr, HorzObjAlign, HorzRelTo, SizeRelTo, TextFlowSide, VertObjAlign, VertRelTo,
};
use crate::model::table::TextWrapMode;
use crate::paint::{PaintPlane, ReplayPlane};
use crate::renderer::float_placement::caption::{
    CaptionLayout, CaptionSpec, compute_caption_layout,
};
use crate::units::{HwpUnit, Margins, RectPx};
use serde::{Deserialize, Serialize};

/// Floating-point geometry epsilon in pixels.
pub(crate) const GEOM_EPS: f64 = 1e-6;

/// Convert `HwpUnit` (100 HWPUNIT = 1 pt, 7200 HWPUNIT = 1 in) to 96-DPI pixels (`1 px = 75 HWPUNIT`).
#[inline]
pub fn hwp_unit_to_px(unit: HwpUnit) -> f64 {
    f64::from(unit.raw()) / 75.0
}

/// Text-wrapping mode for floating objects (1:1 with `model::table::TextWrapMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FloatWrapMode {
    Square,
    Tight,
    Through,
    #[default]
    TopAndBottom,
    BehindText,
    InFrontOfText,
}

impl FloatWrapMode {
    /// Whether this wrap mode generates horizontal text-exclusion zones.
    pub const fn excludes_text(self) -> bool {
        matches!(
            self,
            Self::Square | Self::Tight | Self::Through | Self::TopAndBottom
        )
    }

    /// Whether this wrap mode participates in `allow_overlap == false` float collision resolution.
    pub const fn participates_in_overlap(self) -> bool {
        self.excludes_text()
    }

    /// Canonical v1 `ReplayPlane` for painting this float.
    pub(crate) const fn replay_plane(self) -> ReplayPlane {
        match self {
            Self::BehindText => ReplayPlane::BehindText,
            Self::InFrontOfText => ReplayPlane::InFrontOfText,
            Self::Square | Self::Tight | Self::Through | Self::TopAndBottom => ReplayPlane::Body,
        }
    }

    /// Canonical Paint IR v2 `PaintPlane` for painting this float.
    pub const fn paint_plane(self) -> PaintPlane {
        match self {
            Self::BehindText => PaintPlane::MasterBackground,
            Self::InFrontOfText => PaintPlane::FloatOverlay,
            Self::Square | Self::Tight | Self::Through | Self::TopAndBottom => {
                PaintPlane::FlowContent
            }
        }
    }
}

impl From<TextWrapMode> for FloatWrapMode {
    fn from(mode: TextWrapMode) -> Self {
        match mode {
            TextWrapMode::Square => Self::Square,
            TextWrapMode::Tight => Self::Tight,
            TextWrapMode::Through => Self::Through,
            TextWrapMode::TopAndBottom => Self::TopAndBottom,
            TextWrapMode::BehindText => Self::BehindText,
            TextWrapMode::InFrontOfText => Self::InFrontOfText,
        }
    }
}

impl From<FloatWrapMode> for TextWrapMode {
    fn from(mode: FloatWrapMode) -> Self {
        match mode {
            FloatWrapMode::Square => Self::Square,
            FloatWrapMode::Tight => Self::Tight,
            FloatWrapMode::Through => Self::Through,
            FloatWrapMode::TopAndBottom => Self::TopAndBottom,
            FloatWrapMode::BehindText => Self::BehindText,
            FloatWrapMode::InFrontOfText => Self::InFrontOfText,
        }
    }
}

/// Outer exclusion buffer around a floating object in pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct FloatMargins {
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
}

impl FloatMargins {
    pub const ZERO: Self = Self {
        left: 0.0,
        right: 0.0,
        top: 0.0,
        bottom: 0.0,
    };

    pub const fn new(left: f64, right: f64, top: f64, bottom: f64) -> Self {
        Self {
            left,
            right,
            top,
            bottom,
        }
    }

    pub const fn uniform(v: f64) -> Self {
        Self {
            left: v,
            right: v,
            top: v,
            bottom: v,
        }
    }

    pub fn from_hwp_margins(m: Margins) -> Self {
        Self {
            left: hwp_unit_to_px(m.left).max(0.0),
            right: hwp_unit_to_px(m.right).max(0.0),
            top: hwp_unit_to_px(m.top).max(0.0),
            bottom: hwp_unit_to_px(m.bottom).max(0.0),
        }
    }

    /// Expand `rect` outward by these margins.
    pub fn expand_rect(self, rect: RectPx) -> RectPx {
        let l = self.left.max(0.0);
        let r = self.right.max(0.0);
        let t = self.top.max(0.0);
        let b = self.bottom.max(0.0);
        RectPx {
            x: rect.x - l,
            y: rect.y - t,
            width: (rect.width + l + r).max(0.0),
            height: (rect.height + t + b).max(0.0),
        }
    }
}

/// Polygonal contour for `Tight` and `Through` wrap modes (in page coordinates).
///
/// `outer` is the closed exterior hull polygon. `holes` holds optional interior cutout
/// polygons that remain open to text flow under `FloatWrapMode::Through`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ContourPolygon {
    pub outer: Vec<(f64, f64)>,
    pub holes: Vec<Vec<(f64, f64)>>,
}

impl ContourPolygon {
    pub fn new(outer: Vec<(f64, f64)>) -> Self {
        Self {
            outer,
            holes: Vec::new(),
        }
    }

    pub fn with_holes(outer: Vec<(f64, f64)>, holes: Vec<Vec<(f64, f64)>>) -> Self {
        Self { outer, holes }
    }

    /// Build a rectangular contour matching `rect`.
    pub fn from_rect(rect: RectPx) -> Self {
        Self::new(vec![
            (rect.x, rect.y),
            (rect.x + rect.width, rect.y),
            (rect.x + rect.width, rect.y + rect.height),
            (rect.x, rect.y + rect.height),
        ])
    }

    /// Build a diamond contour inscribed in `rect` (useful for polygonal shape wrapping).
    pub fn diamond(rect: RectPx) -> Self {
        let cx = rect.x + rect.width * 0.5;
        let cy = rect.y + rect.height * 0.5;
        Self::new(vec![
            (cx, rect.y),
            (rect.x + rect.width, cy),
            (cx, rect.y + rect.height),
            (rect.x, cy),
        ])
    }

    /// Translate every vertex of the outer contour and all interior holes by `(dx, dy)`.
    pub fn translate(&mut self, dx: f64, dy: f64) {
        for p in &mut self.outer {
            p.0 += dx;
            p.1 += dy;
        }
        for hole in &mut self.holes {
            for p in hole {
                p.0 += dx;
                p.1 += dy;
            }
        }
    }

    /// Return a translated copy of this contour.
    pub fn translated(&self, dx: f64, dy: f64) -> Self {
        let mut copy = self.clone();
        copy.translate(dx, dy);
        copy
    }

    pub fn is_valid(&self) -> bool {
        self.outer.len() >= 3
    }
}

/// Complete anchor coordinate frame for resolving a floating object's position.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AnchorContext {
    /// Physical sheet bounding box (`HorzRelTo::Paper`, `VertRelTo::Paper`).
    pub paper_rect: RectPx,
    /// Printable content box inside page margins (`HorzRelTo::Page`, `VertRelTo::Page`).
    pub page_rect: RectPx,
    /// Active column box (`HorzRelTo::Column`).
    pub column_rect: RectPx,
    /// Host paragraph's indented frame (`HorzRelTo::Para`, `VertRelTo::Para`).
    pub para_rect: RectPx,
    /// Anchor character/line box (`HorzRelTo::Char`, `VertRelTo::Line`).
    pub char_rect: RectPx,
    /// `true` on even (left/verso) pages, `false` on odd (right/recto) pages.
    /// Drives `Inside`/`Outside` facing-page mirroring.
    pub is_even_page: bool,
}

impl AnchorContext {
    /// Convenience constructor for a single-column page with uniform margins.
    pub fn single_column(
        paper_w: f64,
        paper_h: f64,
        margin: f64,
        para_y: f64,
        line_y: f64,
        char_x: f64,
        is_even_page: bool,
    ) -> Self {
        let paper_rect = RectPx {
            x: 0.0,
            y: 0.0,
            width: paper_w,
            height: paper_h,
        };
        let page_rect = RectPx {
            x: margin,
            y: margin,
            width: (paper_w - 2.0 * margin).max(0.0),
            height: (paper_h - 2.0 * margin).max(0.0),
        };
        let column_rect = page_rect;
        let para_rect = RectPx {
            x: column_rect.x,
            y: para_y,
            width: column_rect.width,
            height: (page_rect.y + page_rect.height - para_y).max(0.0),
        };
        let char_rect = RectPx {
            x: char_x,
            y: line_y,
            width: 0.0,
            height: 16.0,
        };
        Self {
            paper_rect,
            page_rect,
            column_rect,
            para_rect,
            char_rect,
            is_even_page,
        }
    }

    /// Look up the horizontal reference box for `rel`.
    pub const fn horz_ref_rect(&self, rel: HorzRelTo) -> RectPx {
        match rel {
            HorzRelTo::Paper => self.paper_rect,
            HorzRelTo::Page => self.page_rect,
            HorzRelTo::Column => self.column_rect,
            HorzRelTo::Para => self.para_rect,
            HorzRelTo::Char => self.char_rect,
        }
    }

    /// Look up the vertical reference box for `rel`.
    pub const fn vert_ref_rect(&self, rel: VertRelTo) -> RectPx {
        match rel {
            VertRelTo::Paper => self.paper_rect,
            VertRelTo::Page => self.page_rect,
            VertRelTo::Para => self.para_rect,
            VertRelTo::Line => self.char_rect,
        }
    }

    /// Resolve width from `SizeRelTo` basis (or return `explicit_width` for `Absolute`).
    pub fn resolve_width(&self, rel: SizeRelTo, explicit_width: f64) -> f64 {
        match rel {
            SizeRelTo::Paper => self.paper_rect.width,
            SizeRelTo::Page => self.page_rect.width,
            SizeRelTo::Column => self.column_rect.width,
            SizeRelTo::Para => self.para_rect.width,
            SizeRelTo::Absolute => explicit_width,
        }
    }

    /// Resolve height from `SizeRelTo` basis (or return `explicit_height` for `Absolute`).
    pub fn resolve_height(&self, rel: SizeRelTo, explicit_height: f64) -> f64 {
        match rel {
            SizeRelTo::Paper => self.paper_rect.height,
            SizeRelTo::Page => self.page_rect.height,
            SizeRelTo::Column => self.column_rect.height,
            SizeRelTo::Para => self.para_rect.height,
            SizeRelTo::Absolute => explicit_height,
        }
    }
}

/// A placed floating object on a page with optional contour and atomic caption.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FloatBox {
    pub id: u32,
    /// Painted bounding box of the host object itself (excluding `outer_margin` and `caption`).
    pub rect: RectPx,
    /// Exclusion margin expanded around the composite object+caption bounding box.
    pub outer_margin: FloatMargins,
    pub wrap_mode: FloatWrapMode,
    pub text_flow: TextFlowSide,
    pub z_order: i32,
    pub allow_overlap: bool,
    pub flow_with_text: bool,
    /// Optional polygonal contour in page coordinates for `Tight`/`Through` wrapping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contour: Option<ContourPolygon>,
    /// Optional atomically bound caption envelope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<CaptionLayout>,
}

impl FloatBox {
    /// Construct a simple rectangular `FloatBox` with default margins and wrap settings.
    pub fn new(id: u32, rect: RectPx, wrap_mode: FloatWrapMode) -> Self {
        Self {
            id,
            rect,
            outer_margin: FloatMargins::ZERO,
            wrap_mode,
            text_flow: TextFlowSide::BothSides,
            z_order: 0,
            allow_overlap: false,
            flow_with_text: true,
            contour: None,
            caption: None,
        }
    }

    /// Composite painted bounding box combining host object and attached caption (if any).
    pub fn composite_rect(&self) -> RectPx {
        match &self.caption {
            Some(cap) => cap.combined_rect,
            None => self.rect,
        }
    }

    /// Full exclusion bounding box (composite object+caption expanded by `outer_margin`).
    pub fn exclusion_rect(&self) -> RectPx {
        self.outer_margin.expand_rect(self.composite_rect())
    }

    /// Atomically translate the float, its polygonal contour, and its caption by `(dx, dy)`.
    pub fn translate(&mut self, dx: f64, dy: f64) {
        self.rect.x += dx;
        self.rect.y += dy;
        if let Some(contour) = &mut self.contour {
            contour.translate(dx, dy);
        }
        if let Some(caption) = &mut self.caption {
            caption.translate(dx, dy);
        }
    }

    pub const fn replay_plane(&self) -> ReplayPlane {
        self.wrap_mode.replay_plane()
    }

    pub const fn paint_plane(&self) -> PaintPlane {
        self.wrap_mode.paint_plane()
    }
}

/// Input specification for placing a single floating object via [`resolve_float_rect`].
#[derive(Debug, Clone, PartialEq)]
pub struct FloatPlacementRequest {
    pub id: u32,
    pub width: f64,
    pub height: f64,
    pub horz_rel_to: HorzRelTo,
    pub horz_align: HorzObjAlign,
    pub horz_offset: f64,
    pub vert_rel_to: VertRelTo,
    pub vert_align: VertObjAlign,
    pub vert_offset: f64,
    pub out_margin: FloatMargins,
    pub wrap_mode: FloatWrapMode,
    pub text_flow: TextFlowSide,
    pub z_order: i32,
    pub allow_overlap: bool,
    pub flow_with_text: bool,
    /// Clamp float inside page/column bounds (defaults to `true` when `flow_with_text` is true).
    pub clamp_to_bounds: bool,
    /// Optional contour specified in object-local coordinates (`(0,0)` = top-left of object).
    pub local_contour: Option<ContourPolygon>,
    /// Optional attached caption specification.
    pub caption: Option<CaptionSpec>,
}

impl Default for FloatPlacementRequest {
    fn default() -> Self {
        Self {
            id: 0,
            width: 0.0,
            height: 0.0,
            horz_rel_to: HorzRelTo::Column,
            horz_align: HorzObjAlign::Left,
            horz_offset: 0.0,
            vert_rel_to: VertRelTo::Para,
            vert_align: VertObjAlign::Top,
            vert_offset: 0.0,
            out_margin: FloatMargins::ZERO,
            wrap_mode: FloatWrapMode::TopAndBottom,
            text_flow: TextFlowSide::BothSides,
            z_order: 0,
            allow_overlap: false,
            flow_with_text: true,
            clamp_to_bounds: true,
            local_contour: None,
            caption: None,
        }
    }
}

impl FloatPlacementRequest {
    /// Build a [`FloatPlacementRequest`] directly from a model [`CommonObjAttr`] and [`AnchorContext`].
    pub fn from_common_attr(id: u32, attr: &CommonObjAttr, ctx: &AnchorContext) -> Self {
        let raw_w = hwp_unit_to_px(attr.width).max(0.0);
        let raw_h = hwp_unit_to_px(attr.height).max(0.0);
        let width = ctx.resolve_width(attr.width_rel_to, raw_w);
        let height = ctx.resolve_height(attr.height_rel_to, raw_h);
        Self {
            id,
            width,
            height,
            horz_rel_to: attr.horz_rel_to,
            horz_align: attr.horz_align,
            horz_offset: hwp_unit_to_px(attr.horz_offset),
            vert_rel_to: attr.vert_rel_to,
            vert_align: attr.vert_align,
            vert_offset: hwp_unit_to_px(attr.vert_offset),
            out_margin: FloatMargins::from_hwp_margins(attr.out_margin),
            wrap_mode: FloatWrapMode::from(attr.text_wrap),
            text_flow: attr.text_flow,
            z_order: attr.z_order,
            allow_overlap: attr.allow_overlap,
            flow_with_text: attr.flow_with_text,
            clamp_to_bounds: attr.flow_with_text,
            local_contour: None,
            caption: None,
        }
    }
}

/// Output of [`resolve_float_rect`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFloat {
    pub float_box: FloatBox,
    /// `true` when `flow_with_text == true` and the resolved composite box extends below
    /// `ctx.page_rect.y + ctx.page_rect.height`, signaling pagination to defer to next page/column.
    pub overflows_page: bool,
    /// Total vertical displacement applied by the `allow_overlap == false` collision solver.
    pub pushed_down_by: f64,
}

/// Resolve `HorzObjAlign::Inside`/`Outside` to concrete `Left`/`Right` based on facing page parity.
///
/// - Odd (recto) pages: `Inside` = left gutter (`Left`), `Outside` = right outer edge (`Right`).
/// - Even (verso) pages: `Inside` = right gutter (`Right`), `Outside` = left outer edge (`Left`).
pub const fn resolve_horz_align(align: HorzObjAlign, is_even_page: bool) -> HorzObjAlign {
    match align {
        HorzObjAlign::Inside => {
            if is_even_page {
                HorzObjAlign::Right
            } else {
                HorzObjAlign::Left
            }
        }
        HorzObjAlign::Outside => {
            if is_even_page {
                HorzObjAlign::Left
            } else {
                HorzObjAlign::Right
            }
        }
        other => other,
    }
}

/// Resolve `VertObjAlign::Inside`/`Outside` to concrete `Top`/`Bottom` based on page parity.
pub const fn resolve_vert_align(align: VertObjAlign, is_even_page: bool) -> VertObjAlign {
    match align {
        VertObjAlign::Inside => {
            if is_even_page {
                VertObjAlign::Bottom
            } else {
                VertObjAlign::Top
            }
        }
        VertObjAlign::Outside => {
            if is_even_page {
                VertObjAlign::Top
            } else {
                VertObjAlign::Bottom
            }
        }
        other => other,
    }
}

/// Return `true` if two axis-aligned rectangles have strictly positive overlap area.
#[inline]
pub fn rects_overlap(a: RectPx, b: RectPx) -> bool {
    let ax2 = a.x + a.width;
    let ay2 = a.y + a.height;
    let bx2 = b.x + b.width;
    let by2 = b.y + b.height;
    a.x < bx2 - GEOM_EPS && ax2 > b.x + GEOM_EPS && a.y < by2 - GEOM_EPS && ay2 > b.y + GEOM_EPS
}

/// Resolve a floating object's final page-space bounding box, atomic caption, exclusion box,
/// clamping, and `allow_overlap == false` collision push-down against `existing` floats.
pub fn resolve_float_rect(
    req: &FloatPlacementRequest,
    ctx: &AnchorContext,
    existing: &[FloatBox],
) -> ResolvedFloat {
    let w = req.width.max(0.0);
    let h = req.height.max(0.0);

    // 1. Horizontal anchor origin + Inside/Outside facing-page mirror + offset.
    let href = ctx.horz_ref_rect(req.horz_rel_to);
    let h_align = resolve_horz_align(req.horz_align, ctx.is_even_page);
    let mut x = match h_align {
        HorzObjAlign::Left | HorzObjAlign::Inside => href.x + req.horz_offset,
        HorzObjAlign::Center => href.x + (href.width - w) * 0.5 + req.horz_offset,
        HorzObjAlign::Right | HorzObjAlign::Outside => href.x + href.width - w + req.horz_offset,
    };

    // 2. Vertical anchor origin + alignment + offset.
    let vref = ctx.vert_ref_rect(req.vert_rel_to);
    let v_align = resolve_vert_align(req.vert_align, ctx.is_even_page);
    let mut y = match v_align {
        VertObjAlign::Top | VertObjAlign::Inside => vref.y + req.vert_offset,
        VertObjAlign::Center => vref.y + (vref.height - h) * 0.5 + req.vert_offset,
        VertObjAlign::Bottom | VertObjAlign::Outside => vref.y + vref.height - h + req.vert_offset,
    };

    // 3. Page / column clamping when requested or flow_with_text is active.
    if req.clamp_to_bounds || req.flow_with_text {
        let clamp_h = match req.horz_rel_to {
            HorzRelTo::Paper => ctx.paper_rect,
            HorzRelTo::Column => ctx.column_rect,
            HorzRelTo::Page | HorzRelTo::Para | HorzRelTo::Char => ctx.page_rect,
        };
        if w <= clamp_h.width {
            let max_x = (clamp_h.x + (clamp_h.width - w)).max(clamp_h.x);
            x = x.clamp(clamp_h.x, max_x);
        } else {
            x = x.max(clamp_h.x);
        }

        if req.vert_rel_to != VertRelTo::Paper {
            let min_y = ctx.page_rect.y;
            if y < min_y {
                y = min_y;
            }
        }
    }

    let rect = RectPx {
        x,
        y,
        width: w,
        height: h,
    };

    // 4. Translate local contour into page space if present.
    let contour = req.local_contour.as_ref().map(|c| c.translated(x, y));

    // 5. Attach atomic caption (so collision push-down moves object + caption together).
    let caption = req
        .caption
        .as_ref()
        .map(|spec| compute_caption_layout(rect, req.out_margin, spec));

    let mut float_box = FloatBox {
        id: req.id,
        rect,
        outer_margin: req.out_margin,
        wrap_mode: req.wrap_mode,
        text_flow: req.text_flow,
        z_order: req.z_order,
        allow_overlap: req.allow_overlap,
        flow_with_text: req.flow_with_text,
        contour,
        caption,
    };

    // Ensure composite top (if caption is on Top) does not escape above page top when clamping.
    if (req.clamp_to_bounds || req.flow_with_text) && req.vert_rel_to != VertRelTo::Paper {
        let comp = float_box.composite_rect();
        if comp.y < ctx.page_rect.y {
            let dy = ctx.page_rect.y - comp.y;
            float_box.translate(0.0, dy);
        }
    }

    // 6. Vertical push-down collision solver when allow_overlap == false.
    let mut pushed_down_by = 0.0;
    if !req.allow_overlap && req.wrap_mode.participates_in_overlap() {
        let max_iters = existing.len().saturating_add(4);
        for _ in 0..max_iters {
            let cand_excl = float_box.exclusion_rect();
            let mut max_blocker_bottom: Option<f64> = None;

            for other in existing {
                if !other.wrap_mode.participates_in_overlap() {
                    continue;
                }
                let other_excl = other.exclusion_rect();
                if rects_overlap(cand_excl, other_excl) {
                    let bottom = other_excl.y + other_excl.height;
                    max_blocker_bottom = Some(match max_blocker_bottom {
                        Some(prev) => prev.max(bottom),
                        None => bottom,
                    });
                }
            }

            if let Some(target_excl_top) = max_blocker_bottom {
                let dy = target_excl_top - cand_excl.y;
                if dy > GEOM_EPS {
                    float_box.translate(0.0, dy);
                    pushed_down_by += dy;
                    continue;
                }
            }
            break;
        }
    }

    // 7. Check page overflow for flow_with_text deferral.
    let comp = float_box.composite_rect();
    let page_bottom = ctx.page_rect.y + ctx.page_rect.height;
    let overflows_page = req.flow_with_text && (comp.y + comp.height > page_bottom + GEOM_EPS);

    ResolvedFloat {
        float_box,
        overflows_page,
        pushed_down_by,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_float_rect_handles_exact_width_ieee754_rounding_without_panic() {
        let mut ctx = AnchorContext::single_column(
            793.7,
            1122.5,
            113.386_666_666_666_67,
            150.0,
            150.0,
            113.386_666_666_666_67,
            false,
        );
        ctx.page_rect.width = 566.933_333_333_333_3;
        ctx.column_rect = ctx.page_rect;
        let req = FloatPlacementRequest {
            id: 1,
            width: ctx.page_rect.width,
            height: 80.0,
            horz_rel_to: HorzRelTo::Page,
            horz_align: HorzObjAlign::Left,
            clamp_to_bounds: true,
            flow_with_text: true,
            ..FloatPlacementRequest::default()
        };
        let resolved = resolve_float_rect(&req, &ctx, &[]);
        assert!((resolved.float_box.rect.x - ctx.page_rect.x).abs() < 1e-9);
    }
}
