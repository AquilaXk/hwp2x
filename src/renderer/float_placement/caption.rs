//! Atomic inline and floating caption layout (`Top`/`Bottom`/`Left`/`Right` attachment).
//!
//! Binds a host object's bounding box and its caption box into a single composite
//! outer envelope so that object + caption never split across pages and always
//! translate in lockstep during pagination or overlap push-down.

use crate::model::shapes::{Caption, CaptionSide};
use crate::renderer::float_placement::anchor::{FloatMargins, GEOM_EPS, hwp_unit_to_px};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Input specification for laying out a caption adjacent to a host object.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CaptionSpec {
    pub side: CaptionSide,
    /// When `true`, caption spans the host's full outer dimension including outer margins.
    pub full_size: bool,
    /// Explicit caption width (primarily used for `Left`/`Right` side captions; also used
    /// when non-zero to cap/override width).
    pub width: f64,
    /// Gap between host object edge and caption box.
    pub gap: f64,
    /// Pre-measured height of the caption's laid-out paragraphs at its resolved width.
    pub content_height: f64,
}

impl Default for CaptionSpec {
    fn default() -> Self {
        Self {
            side: CaptionSide::Bottom,
            full_size: false,
            width: 0.0,
            gap: 4.0,
            content_height: 16.0,
        }
    }
}

impl CaptionSpec {
    /// Construct a [`CaptionSpec`] from a model [`Caption`] and its measured paragraph height.
    pub fn from_model(caption: &Caption, measured_height_px: f64) -> Self {
        Self {
            side: caption.side,
            full_size: caption.full_size,
            width: hwp_unit_to_px(caption.width).max(0.0),
            gap: hwp_unit_to_px(caption.gap).max(0.0),
            content_height: measured_height_px.max(0.0),
        }
    }
}

/// Resolved atomic host + caption layout.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CaptionLayout {
    pub host_rect: RectPx,
    pub caption_rect: RectPx,
    /// Tight bounding union of `host_rect` and `caption_rect` used for exclusion,
    /// overlap avoidance, and keep-together page-break checks.
    pub combined_rect: RectPx,
    pub side: CaptionSide,
    pub gap: f64,
    pub full_size: bool,
}

impl CaptionLayout {
    /// Atomically translate host, caption, and combined bounding boxes by `(dx, dy)`.
    pub fn translate(&mut self, dx: f64, dy: f64) {
        self.host_rect.x += dx;
        self.host_rect.y += dy;
        self.caption_rect.x += dx;
        self.caption_rect.y += dy;
        self.combined_rect.x += dx;
        self.combined_rect.y += dy;
    }

    /// Return a translated copy.
    pub fn translated(&self, dx: f64, dy: f64) -> Self {
        let mut copy = *self;
        copy.translate(dx, dy);
        copy
    }

    /// Check whether the entire atomic host+caption envelope fits vertically within `[page_top, page_bottom]`.
    pub fn fits_vertically(&self, page_top: f64, page_bottom: f64) -> bool {
        self.combined_rect.y >= page_top - GEOM_EPS
            && self.combined_rect.y + self.combined_rect.height <= page_bottom + GEOM_EPS
    }

    /// Compute the delta needed to move the composite top to `target_top` (for page-break deferral)
    /// and apply it atomically to both host and caption.
    pub fn move_composite_top_to(&mut self, target_top: f64) -> f64 {
        let dy = target_top - self.combined_rect.y;
        self.translate(0.0, dy);
        dy
    }
}

/// Compute the bounding union of two rectangles.
pub fn union_rects(a: RectPx, b: RectPx) -> RectPx {
    let min_x = a.x.min(b.x);
    let min_y = a.y.min(b.y);
    let max_x = (a.x + a.width).max(b.x + b.width);
    let max_y = (a.y + a.height).max(b.y + b.height);
    RectPx {
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.0),
        height: (max_y - min_y).max(0.0),
    }
}

/// Resolve the caption width before measuring caption paragraph height.
pub fn resolve_caption_width(
    host_rect: RectPx,
    host_margin: FloatMargins,
    side: CaptionSide,
    explicit_width: f64,
    full_size: bool,
) -> f64 {
    match side {
        CaptionSide::Top | CaptionSide::Bottom => {
            if full_size {
                (host_rect.width + host_margin.left.max(0.0) + host_margin.right.max(0.0)).max(0.0)
            } else if explicit_width > GEOM_EPS {
                explicit_width
            } else {
                host_rect.width.max(0.0)
            }
        }
        CaptionSide::Left | CaptionSide::Right => {
            if explicit_width > GEOM_EPS {
                explicit_width
            } else {
                // Default side caption width fallback when document leaves width as 0.
                (host_rect.width * 0.5).max(48.0)
            }
        }
    }
}

/// Compute an atomic [`CaptionLayout`] attaching a caption on `spec.side` of `host_rect`.
pub fn compute_caption_layout(
    host_rect: RectPx,
    host_margin: FloatMargins,
    spec: &CaptionSpec,
) -> CaptionLayout {
    let gap = spec.gap.max(0.0);
    let cap_w = resolve_caption_width(
        host_rect,
        host_margin,
        spec.side,
        spec.width,
        spec.full_size,
    );
    let cap_h_measured = spec.content_height.max(0.0);

    let caption_rect = match spec.side {
        CaptionSide::Top => {
            let cap_x = if spec.full_size {
                host_rect.x - host_margin.left.max(0.0)
            } else {
                host_rect.x
            };
            RectPx {
                x: cap_x,
                y: host_rect.y - gap - cap_h_measured,
                width: cap_w,
                height: cap_h_measured,
            }
        }
        CaptionSide::Bottom => {
            let cap_x = if spec.full_size {
                host_rect.x - host_margin.left.max(0.0)
            } else {
                host_rect.x
            };
            RectPx {
                x: cap_x,
                y: host_rect.y + host_rect.height + gap,
                width: cap_w,
                height: cap_h_measured,
            }
        }
        CaptionSide::Left => {
            let (cap_y, cap_h) = if spec.full_size {
                let outer_h =
                    host_rect.height + host_margin.top.max(0.0) + host_margin.bottom.max(0.0);
                (
                    host_rect.y - host_margin.top.max(0.0),
                    outer_h.max(cap_h_measured),
                )
            } else {
                (host_rect.y, host_rect.height.max(cap_h_measured))
            };
            RectPx {
                x: host_rect.x - gap - cap_w,
                y: cap_y,
                width: cap_w,
                height: cap_h,
            }
        }
        CaptionSide::Right => {
            let (cap_y, cap_h) = if spec.full_size {
                let outer_h =
                    host_rect.height + host_margin.top.max(0.0) + host_margin.bottom.max(0.0);
                (
                    host_rect.y - host_margin.top.max(0.0),
                    outer_h.max(cap_h_measured),
                )
            } else {
                (host_rect.y, host_rect.height.max(cap_h_measured))
            };
            RectPx {
                x: host_rect.x + host_rect.width + gap,
                y: cap_y,
                width: cap_w,
                height: cap_h,
            }
        }
    };

    let combined_rect = union_rects(host_rect, caption_rect);
    CaptionLayout {
        host_rect,
        caption_rect,
        combined_rect,
        side: spec.side,
        gap,
        full_size: spec.full_size,
    }
}

/// Convenience helper that resolves caption width first, invokes `measure_height(width)`,
/// and builds the resulting atomic [`CaptionLayout`].
pub fn layout_caption_with_measurer<F>(
    host_rect: RectPx,
    host_margin: FloatMargins,
    caption: &Caption,
    measure_height: F,
) -> CaptionLayout
where
    F: FnOnce(f64) -> f64,
{
    let explicit_w = hwp_unit_to_px(caption.width).max(0.0);
    let resolved_w = resolve_caption_width(
        host_rect,
        host_margin,
        caption.side,
        explicit_w,
        caption.full_size,
    );
    let measured_h = measure_height(resolved_w).max(0.0);
    let spec = CaptionSpec::from_model(caption, measured_h);
    compute_caption_layout(host_rect, host_margin, &spec)
}
