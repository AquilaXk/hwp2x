//! Full page border/fill (`페이지 테두리/배경`), tiled/stretched background image,
//! diagonal/tiled text+image watermark, and security copy-prevention dot-pattern stamp compositor.
//!
//! Geometry supports both `Paper` (edge-relative inward insets) and `BodyMargin` (body-relative
//! outward/inward offsets with optional header/footer inclusion) anchors, all 18 Hancom
//! [`BorderLineStyle`] strokes with mitered multi-band corners, all 16 [`ImageFillMode`] tiling
//! and alignment modes, rotated translucent watermarks on behind/front planes, and deterministic
//! copy-evident dot matrices.

use crate::paint::{
    BlendMode, BorderLineStyle, ClipShape, HatchStyle, ImageEffectSpec, ImageFillMode,
    ImageResourceId, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand, StrokeGeometry,
    StrokeStyle, TextDecorations, Transform2D, VectorPath,
};
use crate::renderer::layout_v2::compositor::{
    PageMarginsPx, rect_bottom, rect_inset, rect_is_empty, rect_outset, rect_px, rect_right,
    sanitize_rect,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Reference coordinate frame for page border placement (`쪽 테두리 기준 위치`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PageDecorAnchor {
    /// Insets measured inward from the physical paper edges `(0, 0, width_px, height_px)`.
    #[default]
    Paper,
    /// Offsets measured outward from the body text margin rectangle.
    BodyMargin,
}

/// Area covered by the page background fill (`쪽 배경 채우기 영역`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PageFillScope {
    /// Full physical paper area.
    #[default]
    Paper,
    /// Clipped strictly inside the resolved page border rectangle.
    InsideBorder,
    /// Clipped strictly to the body margin rectangle.
    BodyMargin,
}

/// Page selector controlling which pages receive this decoration (`적용 대상`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PageDecorApplyTo {
    #[default]
    AllPages,
    FirstPageOnly,
    ExceptFirstPage,
    OddPagesOnly,
    EvenPagesOnly,
}

impl PageDecorApplyTo {
    /// Evaluate whether this decoration applies to `page_index` (0-based; page 0 is 1st/odd page).
    pub const fn applies_to_page(self, page_index: usize) -> bool {
        match self {
            Self::AllPages => true,
            Self::FirstPageOnly => page_index == 0,
            Self::ExceptFirstPage => page_index > 0,
            // 1-based page number = page_index + 1 -> odd iff page_index is even.
            Self::OddPagesOnly => page_index.is_multiple_of(2),
            Self::EvenPagesOnly => !page_index.is_multiple_of(2),
        }
    }
}

/// Four-sided border offset distances in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageBorderOffsets {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

impl Default for PageBorderOffsets {
    fn default() -> Self {
        Self::uniform(28.0)
    }
}

impl PageBorderOffsets {
    pub const fn uniform(v: f64) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }
}

/// Corner join behavior for page border frames.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CornerJoinMode {
    #[default]
    Miter,
    MiterWithLimit(f64),
    Round,
    Bevel,
    SquareOverlap,
}

impl CornerJoinMode {
    pub fn to_line_join_and_limit(self) -> (LineJoin, f64) {
        match self {
            Self::Miter | Self::SquareOverlap => (LineJoin::Miter, 4.0),
            Self::MiterWithLimit(lim) => (
                LineJoin::Miter,
                if lim.is_finite() && lim >= 1.0 {
                    lim
                } else {
                    4.0
                },
            ),
            Self::Round => (LineJoin::Round, 4.0),
            Self::Bevel => (LineJoin::Bevel, 4.0),
        }
    }
}

/// Single border edge descriptor (top / right / bottom / left).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageBorderEdge {
    pub style: BorderLineStyle,
    pub width_px: f64,
    pub color: PaintColor,
    #[serde(default)]
    pub dash_offset_px: f64,
}

impl Default for PageBorderEdge {
    fn default() -> Self {
        Self {
            style: BorderLineStyle::None,
            width_px: 0.0,
            color: PaintColor::BLACK,
            dash_offset_px: 0.0,
        }
    }
}

impl PageBorderEdge {
    pub const fn new(style: BorderLineStyle, width_px: f64, color: PaintColor) -> Self {
        Self {
            style,
            width_px,
            color,
            dash_offset_px: 0.0,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.style != BorderLineStyle::None && self.width_px.is_finite() && self.width_px > 0.0
    }
}

/// Optional drop shadow rendered behind the page border frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BorderShadowSpec {
    pub offset_x_px: f64,
    pub offset_y_px: f64,
    pub thickness_px: f64,
    pub color: PaintColor,
}

impl Default for BorderShadowSpec {
    fn default() -> Self {
        Self {
            offset_x_px: 3.0,
            offset_y_px: 3.0,
            thickness_px: 4.0,
            color: PaintColor::rgba(128, 128, 128, 140),
        }
    }
}

/// Complete four-edge page border specification with corner join and optional shadow.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageBorderSet {
    pub top: PageBorderEdge,
    pub right: PageBorderEdge,
    pub bottom: PageBorderEdge,
    pub left: PageBorderEdge,
    #[serde(default)]
    pub corner_join: CornerJoinMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<BorderShadowSpec>,
}

impl PageBorderSet {
    pub const fn uniform(style: BorderLineStyle, width_px: f64, color: PaintColor) -> Self {
        let edge = PageBorderEdge::new(style, width_px, color);
        Self {
            top: edge,
            right: edge,
            bottom: edge,
            left: edge,
            corner_join: CornerJoinMode::Miter,
            shadow: None,
        }
    }

    pub fn has_any_visible_edge(&self) -> bool {
        self.top.is_visible()
            || self.right.is_visible()
            || self.bottom.is_visible()
            || self.left.is_visible()
    }

    pub fn is_uniform(&self) -> bool {
        self.top == self.right && self.right == self.bottom && self.bottom == self.left
    }
}

/// Tiled, stretched, zoomed, or aligned background image specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundImageSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<ImageResourceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_data_base64: Option<String>,
    pub natural_width_px: f64,
    pub natural_height_px: f64,
    #[serde(default)]
    pub mode: ImageFillMode,
    #[serde(default = "default_opacity_one")]
    pub opacity: f32,
    #[serde(default)]
    pub effect: ImageEffectSpec,
    #[serde(default = "default_scale_one")]
    pub scale: f64,
    #[serde(default)]
    pub tile_gap_x_px: f64,
    #[serde(default)]
    pub tile_gap_y_px: f64,
    /// Upper bound on emitted tiles to protect against degenerate 1px tile images.
    #[serde(default = "default_max_tiles")]
    pub max_tiles: usize,
}

const fn default_opacity_one() -> f32 {
    1.0
}

const fn default_scale_one() -> f64 {
    1.0
}

const fn default_max_tiles() -> usize {
    512
}

impl BackgroundImageSpec {
    pub fn from_resource(
        resource_id: ImageResourceId,
        natural_width_px: f64,
        natural_height_px: f64,
        mode: ImageFillMode,
    ) -> Self {
        Self {
            resource_id: Some(resource_id),
            inline_mime: None,
            inline_data_base64: None,
            natural_width_px,
            natural_height_px,
            mode,
            opacity: 1.0,
            effect: ImageEffectSpec::default(),
            scale: 1.0,
            tile_gap_x_px: 0.0,
            tile_gap_y_px: 0.0,
            max_tiles: default_max_tiles(),
        }
    }
}

/// Page background fill variants (`쪽 배경`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum PageBackgroundFill {
    #[default]
    None,
    Solid(PaintColor),
    Brush(PaintBrush),
    Hatch {
        style: HatchStyle,
        fg: PaintColor,
        bg: Option<PaintColor>,
        spacing_pt: f64,
        line_width_pt: f64,
    },
    Image(BackgroundImageSpec),
}

/// Plane selection for watermarks and security patterns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WatermarkLayer {
    /// Emitted on [`super::CompositionPlane::WatermarkBehind`].
    #[default]
    Behind,
    /// Emitted on [`super::CompositionPlane::WatermarkFront`].
    Front,
}

/// Watermark content: text, image, or combined text + image stamp.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum WatermarkContent {
    Text {
        text: String,
        font_family: String,
        font_size_px: f64,
        bold: bool,
        italic: bool,
        color: PaintColor,
    },
    Image {
        resource_id: ImageResourceId,
        width_px: f64,
        height_px: f64,
        #[serde(default)]
        effect: ImageEffectSpec,
    },
    Combined {
        text: String,
        font_family: String,
        font_size_px: f64,
        bold: bool,
        color: PaintColor,
        resource_id: ImageResourceId,
        image_width_px: f64,
        image_height_px: f64,
        gap_px: f64,
    },
}

/// Watermark spatial repetition and orientation layout.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "data", rename_all = "camelCase")]
pub enum WatermarkLayout {
    Centered,
    /// Diagonal placement across the page (`explicit_angle_deg: None` auto-computes `-atan2(h, w)`).
    Diagonal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        explicit_angle_deg: Option<f64>,
    },
    /// Regular or brick-staggered tiled grid of watermarks.
    Tiled {
        cols: usize,
        rows: usize,
        spacing_x_px: f64,
        spacing_y_px: f64,
        stagger_odd_rows: bool,
    },
}

impl Default for WatermarkLayout {
    fn default() -> Self {
        Self::Diagonal {
            explicit_angle_deg: None,
        }
    }
}

/// Full watermark descriptor supporting opacity, rotation, blend mode, and page filtering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatermarkSpec {
    pub layer: WatermarkLayer,
    pub content: WatermarkContent,
    #[serde(default)]
    pub layout: WatermarkLayout,
    pub opacity: f32,
    /// Additional rotation angle in degrees (used by `Centered` and `Tiled`; `Diagonal` uses
    /// `explicit_angle_deg` if set or auto-diagonal angle).
    #[serde(default)]
    pub angle_deg: f64,
    #[serde(default)]
    pub blend_mode: BlendMode,
    #[serde(default)]
    pub apply_to: PageDecorApplyTo,
}

/// Security copy-prevention dot-pattern variant (`복사 방지 도트 패턴`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum DotPatternKind {
    /// Pantograph copy-evident hidden word mask (small background dots + larger foreground glyph dots).
    VoidTextMask {
        hidden_text: String,
        pitch_px: f64,
        background_radius_px: f64,
        foreground_radius_px: f64,
        repeat_x: usize,
        repeat_y: usize,
    },
    /// Deterministic jittered micro-dot lattice across the active region.
    MicroDotGrid {
        pitch_px: f64,
        radius_px: f64,
        jitter_px: f64,
        seed: u64,
    },
    /// 2D verification fiducial dot matrix stamped in the page corner.
    CornerVerificationMatrix {
        cells: u8,
        cell_size_px: f64,
        margin_inset_px: f64,
        payload_hash: u64,
    },
}

/// Security copy-prevention dot-pattern stamp specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecurityDotPatternSpec {
    pub layer: WatermarkLayer,
    pub kind: DotPatternKind,
    pub color: PaintColor,
    pub opacity: f32,
    #[serde(default = "default_max_dots")]
    pub max_dots: usize,
    #[serde(default)]
    pub apply_to: PageDecorApplyTo,
}

const fn default_max_dots() -> usize {
    4096
}

/// Master page decoration specification combining borders, fills, watermarks, and security dots.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageDecorSpec {
    #[serde(default)]
    pub anchor: PageDecorAnchor,
    #[serde(default)]
    pub fill_scope: PageFillScope,
    #[serde(default)]
    pub apply_to: PageDecorApplyTo,
    #[serde(default)]
    pub offsets: PageBorderOffsets,
    /// When `anchor == BodyMargin`, expand the border vertically to encompass the header area.
    #[serde(default)]
    pub include_header: bool,
    /// When `anchor == BodyMargin`, expand the border vertically to encompass the footer area.
    #[serde(default)]
    pub include_footer: bool,
    #[serde(default)]
    pub borders: PageBorderSet,
    #[serde(default)]
    pub background_fill: PageBackgroundFill,
    #[serde(default)]
    pub watermarks: Vec<WatermarkSpec>,
    #[serde(default)]
    pub security_stamps: Vec<SecurityDotPatternSpec>,
}

/// Output produced by [`compose_page_decor`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageDecorResult {
    pub border_rect: Option<RectPx>,
    pub fill_rect: Option<RectPx>,
    /// Commands targeting [`super::CompositionPlane::PageBorderFill`].
    pub border_fill_commands: Vec<PaintCommand>,
    /// Commands targeting [`super::CompositionPlane::WatermarkBehind`].
    pub watermark_behind_commands: Vec<PaintCommand>,
    /// Commands targeting [`super::CompositionPlane::WatermarkFront`].
    pub watermark_front_commands: Vec<PaintCommand>,
    pub background_tile_count: usize,
    pub security_dot_count: usize,
}

/// Resolve the exact page border rectangle for `Paper` vs `BodyMargin` anchors.
pub fn resolve_border_rect(
    spec: &PageDecorSpec,
    page_width_px: f64,
    page_height_px: f64,
    margins: &PageMarginsPx,
) -> RectPx {
    let paper = rect_px(0.0, 0.0, page_width_px.max(0.0), page_height_px.max(0.0));
    match spec.anchor {
        PageDecorAnchor::Paper => sanitize_rect(rect_inset(
            paper,
            spec.offsets.top.max(0.0),
            spec.offsets.right.max(0.0),
            spec.offsets.bottom.max(0.0),
            spec.offsets.left.max(0.0),
        )),
        PageDecorAnchor::BodyMargin => {
            let mut base = margins.content_rect(page_width_px, page_height_px);
            if spec.include_header && margins.header > 0.0 {
                let top_delta = margins.header.min(base.y);
                base.y -= top_delta;
                base.height += top_delta;
            }
            if spec.include_footer && margins.footer > 0.0 {
                let avail_bot = (page_height_px - rect_bottom(base)).max(0.0);
                base.height += margins.footer.min(avail_bot);
            }
            // Outward expansion from body margin, clamped safely within paper bounds.
            let expanded = rect_outset(
                base,
                spec.offsets.top,
                spec.offsets.right,
                spec.offsets.bottom,
                spec.offsets.left,
            );
            let x1 = expanded.x.clamp(0.0, page_width_px.max(0.0));
            let y1 = expanded.y.clamp(0.0, page_height_px.max(0.0));
            let x2 = rect_right(expanded).clamp(x1, page_width_px.max(0.0));
            let y2 = rect_bottom(expanded).clamp(y1, page_height_px.max(0.0));
            rect_px(x1, y1, (x2 - x1).max(0.0), (y2 - y1).max(0.0))
        }
    }
}

/// Resolve the background fill rectangle according to `spec.fill_scope`.
pub fn resolve_fill_rect(
    spec: &PageDecorSpec,
    page_width_px: f64,
    page_height_px: f64,
    margins: &PageMarginsPx,
    border_rect: RectPx,
) -> RectPx {
    match spec.fill_scope {
        PageFillScope::Paper => rect_px(0.0, 0.0, page_width_px.max(0.0), page_height_px.max(0.0)),
        PageFillScope::InsideBorder => border_rect,
        PageFillScope::BodyMargin => margins.content_rect(page_width_px, page_height_px),
    }
}

/// Compute tile/placement rectangles for any of the 16 Hancom [`ImageFillMode`]s inside `fill_rect`.
pub fn compute_background_image_tiles(fill_rect: RectPx, img: &BackgroundImageSpec) -> Vec<RectPx> {
    if rect_is_empty(fill_rect) {
        return Vec::new();
    }
    let scale = if img.scale.is_finite() && img.scale > 1e-4 {
        img.scale
    } else {
        1.0
    };
    let nat_w = (img.natural_width_px * scale).max(1.0);
    let nat_h = (img.natural_height_px * scale).max(1.0);
    let gap_x = img.tile_gap_x_px.max(0.0);
    let gap_y = img.tile_gap_y_px.max(0.0);
    let cap = img.max_tiles.clamp(1, 4096);

    match img.mode {
        ImageFillMode::Total => vec![fill_rect],
        ImageFillMode::Zoom => {
            let sx = fill_rect.width / nat_w;
            let sy = fill_rect.height / nat_h;
            let fit = sx.min(sy);
            let w = nat_w * fit;
            let h = nat_h * fit;
            vec![rect_px(
                fill_rect.x + (fill_rect.width - w) * 0.5,
                fill_rect.y + (fill_rect.height - h) * 0.5,
                w,
                h,
            )]
        }
        ImageFillMode::TileAll => {
            let step_x = (nat_w + gap_x).max(1.0);
            let step_y = (nat_h + gap_y).max(1.0);
            let cols = ((fill_rect.width / step_x).ceil() as usize).max(1);
            let rows = ((fill_rect.height / step_y).ceil() as usize).max(1);
            let mut tiles = Vec::with_capacity((cols.saturating_mul(rows)).min(cap));
            'outer: for r in 0..rows {
                for c in 0..cols {
                    if tiles.len() >= cap {
                        break 'outer;
                    }
                    tiles.push(rect_px(
                        fill_rect.x + (c as f64) * step_x,
                        fill_rect.y + (r as f64) * step_y,
                        nat_w,
                        nat_h,
                    ));
                }
            }
            tiles
        }
        ImageFillMode::TileHorzTop | ImageFillMode::TileHorzBottom => {
            let step_x = (nat_w + gap_x).max(1.0);
            let cols = ((fill_rect.width / step_x).ceil() as usize).clamp(1, cap);
            let y = if img.mode == ImageFillMode::TileHorzTop {
                fill_rect.y
            } else {
                rect_bottom(fill_rect) - nat_h
            };
            (0..cols)
                .map(|c| rect_px(fill_rect.x + (c as f64) * step_x, y, nat_w, nat_h))
                .collect()
        }
        ImageFillMode::TileVertLeft | ImageFillMode::TileVertRight => {
            let step_y = (nat_h + gap_y).max(1.0);
            let rows = ((fill_rect.height / step_y).ceil() as usize).clamp(1, cap);
            let x = if img.mode == ImageFillMode::TileVertLeft {
                fill_rect.x
            } else {
                rect_right(fill_rect) - nat_w
            };
            (0..rows)
                .map(|r| rect_px(x, fill_rect.y + (r as f64) * step_y, nat_w, nat_h))
                .collect()
        }
        ImageFillMode::Center
        | ImageFillMode::CenterTop
        | ImageFillMode::CenterBottom
        | ImageFillMode::LeftCenter
        | ImageFillMode::LeftTop
        | ImageFillMode::LeftBottom
        | ImageFillMode::RightCenter
        | ImageFillMode::RightTop
        | ImageFillMode::RightBottom => {
            let x = match img.mode {
                ImageFillMode::LeftTop | ImageFillMode::LeftCenter | ImageFillMode::LeftBottom => {
                    fill_rect.x
                }
                ImageFillMode::RightTop
                | ImageFillMode::RightCenter
                | ImageFillMode::RightBottom => rect_right(fill_rect) - nat_w,
                _ => fill_rect.x + (fill_rect.width - nat_w) * 0.5,
            };
            let y = match img.mode {
                ImageFillMode::LeftTop | ImageFillMode::CenterTop | ImageFillMode::RightTop => {
                    fill_rect.y
                }
                ImageFillMode::LeftBottom
                | ImageFillMode::CenterBottom
                | ImageFillMode::RightBottom => rect_bottom(fill_rect) - nat_h,
                _ => fill_rect.y + (fill_rect.height - nat_h) * 0.5,
            };
            vec![rect_px(x, y, nat_w, nat_h)]
        }
    }
}

/// Emit page background fill (solid, gradient, hatch, or tiled/stretched image) clipped to `fill_rect`.
fn emit_background_fill(
    fill_rect: RectPx,
    fill: &PageBackgroundFill,
    out: &mut Vec<PaintCommand>,
) -> usize {
    if rect_is_empty(fill_rect) {
        return 0;
    }
    match fill {
        PageBackgroundFill::None => 0,
        PageBackgroundFill::Solid(color) => {
            if color.a > 0 {
                out.push(PaintCommand::FillRect {
                    rect: fill_rect,
                    brush: PaintBrush::Solid(*color),
                });
            }
            0
        }
        PageBackgroundFill::Brush(brush) => {
            if brush.is_finite() {
                out.push(PaintCommand::FillRect {
                    rect: fill_rect,
                    brush: brush.clone(),
                });
            }
            0
        }
        PageBackgroundFill::Hatch {
            style,
            fg,
            bg,
            spacing_pt,
            line_width_pt,
        } => {
            let spacing = if spacing_pt.is_finite() && *spacing_pt > 0.5 {
                *spacing_pt
            } else {
                6.0
            };
            let lw = if line_width_pt.is_finite() && *line_width_pt >= 0.0 {
                *line_width_pt
            } else {
                0.75
            };
            out.push(PaintCommand::FillRect {
                rect: fill_rect,
                brush: PaintBrush::HatchPattern {
                    kind: *style,
                    fg: *fg,
                    bg: *bg,
                    spacing_pt: spacing,
                    line_width_pt: lw,
                },
            });
            0
        }
        PageBackgroundFill::Image(img) => {
            let tiles = compute_background_image_tiles(fill_rect, img);
            if tiles.is_empty() {
                return 0;
            }
            let safe_op = if img.opacity.is_finite() {
                img.opacity.clamp(0.0, 1.0)
            } else {
                1.0
            };
            out.push(PaintCommand::PushClip {
                shape: ClipShape::Rect(fill_rect),
            });
            for tile in &tiles {
                if let Some(res_id) = img.resource_id {
                    out.push(PaintCommand::DrawImage {
                        rect: *tile,
                        resource_id: res_id,
                        source_crop: None,
                        opacity: safe_op,
                        effect: img.effect,
                    });
                } else if let (Some(mime), Some(b64)) = (&img.inline_mime, &img.inline_data_base64)
                {
                    out.push(PaintCommand::DrawInlineImage {
                        rect: *tile,
                        mime: mime.clone(),
                        data_base64: b64.clone(),
                        opacity: safe_op,
                    });
                }
            }
            out.push(PaintCommand::PopClip);
            tiles.len()
        }
    }
}

/// Emit page border frame with exact miter/round/bevel joins, multi-band double/triple/3D inset
/// frames, sinusoidal waves, mixed per-edge miter extensions, and optional drop shadow.
pub fn emit_page_borders(
    border_rect: RectPx,
    borders: &PageBorderSet,
    out: &mut Vec<PaintCommand>,
) {
    if rect_is_empty(border_rect) || !borders.has_any_visible_edge() {
        return;
    }

    // Optional drop shadow rendered behind the right and bottom border edges.
    if let Some(shadow) = borders.shadow
        && shadow.thickness_px > 0.0
        && shadow.color.a > 0
    {
        let th = shadow.thickness_px.max(0.5);
        let ox = shadow.offset_x_px;
        let oy = shadow.offset_y_px;
        // Right vertical shadow bar.
        let right_bar = rect_px(
            rect_right(border_rect) + ox.max(0.0),
            border_rect.y + oy.max(0.0),
            th,
            border_rect.height,
        );
        // Bottom horizontal shadow bar.
        let bottom_bar = rect_px(
            border_rect.x + ox.max(0.0),
            rect_bottom(border_rect) + oy.max(0.0),
            border_rect.width + th,
            th,
        );
        out.push(PaintCommand::FillRect {
            rect: right_bar,
            brush: PaintBrush::Solid(shadow.color),
        });
        out.push(PaintCommand::FillRect {
            rect: bottom_bar,
            brush: PaintBrush::Solid(shadow.color),
        });
    }

    let (join, miter_limit) = borders.corner_join.to_line_join_and_limit();

    // Fast high-quality closed-frame path when all 4 edges share the same style, width, and color.
    if borders.is_uniform() && borders.top.is_visible() {
        let edge = borders.top;
        match edge.style {
            BorderLineStyle::Solid
            | BorderLineStyle::Dash
            | BorderLineStyle::Dot
            | BorderLineStyle::DashDot
            | BorderLineStyle::DashDotDot
            | BorderLineStyle::LongDash
            | BorderLineStyle::CircleDot => {
                let stroke = build_single_stroke_style(
                    edge.style,
                    edge.width_px,
                    edge.dash_offset_px,
                    join,
                    miter_limit,
                );
                let path = VectorPath::from_rect(
                    border_rect.x,
                    border_rect.y,
                    border_rect.width,
                    border_rect.height,
                );
                out.push(PaintCommand::StrokePath {
                    path,
                    stroke,
                    color: edge.color,
                });
                return;
            }
            BorderLineStyle::DoubleSlim
            | BorderLineStyle::SlimThick
            | BorderLineStyle::ThickSlim
            | BorderLineStyle::SlimThickSlim
            | BorderLineStyle::Thick3D
            | BorderLineStyle::Thick3DReverse
            | BorderLineStyle::Slim3D
            | BorderLineStyle::Slim3DReverse => {
                emit_uniform_multiband_frame(border_rect, edge, join, miter_limit, out);
                return;
            }
            BorderLineStyle::Wave | BorderLineStyle::DoubleWave => {
                // Fall through to per-edge emission which expands sinusoidal wave paths.
            }
            BorderLineStyle::None => return,
        }
    }

    // Per-edge mitered emission supporting heterogeneous edges and wave/double-wave strokes.
    let x1 = border_rect.x;
    let y1 = border_rect.y;
    let x2 = rect_right(border_rect);
    let y2 = rect_bottom(border_rect);

    let ext_l = if borders.left.is_visible() {
        borders.left.width_px * 0.5
    } else {
        0.0
    };
    let ext_r = if borders.right.is_visible() {
        borders.right.width_px * 0.5
    } else {
        0.0
    };
    let ext_t = if borders.top.is_visible() {
        borders.top.width_px * 0.5
    } else {
        0.0
    };
    let ext_b = if borders.bottom.is_visible() {
        borders.bottom.width_px * 0.5
    } else {
        0.0
    };

    let square_ext = matches!(
        borders.corner_join,
        CornerJoinMode::Miter | CornerJoinMode::MiterWithLimit(_) | CornerJoinMode::SquareOverlap
    );

    let emit_edge =
        |edge: PageBorderEdge, ax: f64, ay: f64, bx: f64, by: f64, out: &mut Vec<PaintCommand>| {
            if !edge.is_visible() {
                return;
            }
            let plan = edge
                .style
                .resolve_stroke_plan(ax, ay, bx, by, edge.width_px, edge.color);
            for mut pass in plan.strokes {
                pass.style.join = join;
                pass.style.miter_limit = miter_limit;
                if edge.dash_offset_px.is_finite() {
                    pass.style.dash_offset = edge.dash_offset_px;
                }
                match pass.geometry {
                    StrokeGeometry::Line { x1, y1, x2, y2 } => {
                        out.push(PaintCommand::StrokeLine {
                            x1,
                            y1,
                            x2,
                            y2,
                            stroke: pass.style,
                            color: pass.color,
                            border_style: BorderLineStyle::Solid,
                        });
                    }
                    StrokeGeometry::Path(path) => {
                        out.push(PaintCommand::StrokePath {
                            path,
                            stroke: pass.style,
                            color: pass.color,
                        });
                    }
                }
            }
        };

    if square_ext {
        emit_edge(borders.top, x1 - ext_l, y1, x2 + ext_r, y1, out);
        emit_edge(borders.bottom, x1 - ext_l, y2, x2 + ext_r, y2, out);
        emit_edge(borders.left, x1, y1 - ext_t, x1, y2 + ext_b, out);
        emit_edge(borders.right, x2, y1 - ext_t, x2, y2 + ext_b, out);
    } else {
        emit_edge(borders.top, x1, y1, x2, y1, out);
        emit_edge(borders.bottom, x1, y2, x2, y2, out);
        emit_edge(borders.left, x1, y1, x1, y2, out);
        emit_edge(borders.right, x2, y1, x2, y2, out);
    }
}

/// Emit nested concentric mitered closed frames for uniform multi-band Hancom borders
/// (`DoubleSlim`, `SlimThick`, `ThickSlim`, `SlimThickSlim`, `Thick3D*`, `Slim3D*`).
fn emit_uniform_multiband_frame(
    rect: RectPx,
    edge: PageBorderEdge,
    join: LineJoin,
    miter_limit: f64,
    out: &mut Vec<PaintCommand>,
) {
    let w = edge.width_px.max(0.5);
    let c = edge.color;

    // Each band is `(inward_offset_px, stroke_width_px, color)`.
    let bands: Vec<(f64, f64, PaintColor)> = match edge.style {
        BorderLineStyle::DoubleSlim => {
            let bw = (w / 3.0).max(0.4);
            vec![(-bw, bw, c), (bw, bw, c)]
        }
        BorderLineStyle::SlimThick => {
            let slim = (w * 0.25).max(0.35);
            let thick = (w * 0.50).max(0.70);
            let half = w * 0.5;
            vec![
                (-half + slim * 0.5, slim, c),
                (half - thick * 0.5, thick, c),
            ]
        }
        BorderLineStyle::ThickSlim => {
            let thick = (w * 0.50).max(0.70);
            let slim = (w * 0.25).max(0.35);
            let half = w * 0.5;
            vec![
                (-half + thick * 0.5, thick, c),
                (half - slim * 0.5, slim, c),
            ]
        }
        BorderLineStyle::SlimThickSlim => {
            let slim = (w * 0.20).max(0.30);
            let thick = (w * 0.36).max(0.55);
            let half = w * 0.5;
            vec![
                (-half + slim * 0.5, slim, c),
                (0.0, thick, c),
                (half - slim * 0.5, slim, c),
            ]
        }
        BorderLineStyle::Thick3D | BorderLineStyle::Thick3DReverse => {
            let rev = edge.style == BorderLineStyle::Thick3DReverse;
            let hi = c.lighten(0.55);
            let lo = c.darken(0.45);
            let (outer_c, inner_c) = if rev { (lo, hi) } else { (hi, lo) };
            let band = (w / 3.0).max(0.5);
            vec![
                (-band, band, outer_c),
                (0.0, band, c),
                (band, band, inner_c),
            ]
        }
        BorderLineStyle::Slim3D | BorderLineStyle::Slim3DReverse => {
            let rev = edge.style == BorderLineStyle::Slim3DReverse;
            let hi = c.lighten(0.60);
            let lo = c.darken(0.50);
            let (outer_c, inner_c) = if rev { (lo, hi) } else { (hi, lo) };
            let band = (w * 0.45).max(0.4);
            let off = band * 0.55;
            vec![(-off, band, outer_c), (off, band, inner_c)]
        }
        _ => vec![(0.0, w, c)],
    };

    for (inward_off, bw, bc) in bands {
        let band_rect = sanitize_rect(rect_inset(
            rect, inward_off, inward_off, inward_off, inward_off,
        ));
        if rect_is_empty(band_rect) {
            continue;
        }
        let path =
            VectorPath::from_rect(band_rect.x, band_rect.y, band_rect.width, band_rect.height);
        let stroke = StrokeStyle {
            width: bw,
            dash_array: Vec::new(),
            dash_offset: 0.0,
            cap: LineCap::Square,
            join,
            miter_limit,
        };
        out.push(PaintCommand::StrokePath {
            path,
            stroke,
            color: bc,
        });
    }
}

fn build_single_stroke_style(
    style: BorderLineStyle,
    width: f64,
    dash_offset: f64,
    join: LineJoin,
    miter_limit: f64,
) -> StrokeStyle {
    let unit = width.max(0.75);
    let (dash_array, cap) = match style {
        BorderLineStyle::Dash => (vec![3.0 * unit, 2.0 * unit], LineCap::Butt),
        BorderLineStyle::Dot => (vec![unit, unit], LineCap::Butt),
        BorderLineStyle::DashDot => (
            vec![4.0 * unit, 2.0 * unit, unit, 2.0 * unit],
            LineCap::Butt,
        ),
        BorderLineStyle::DashDotDot => (
            vec![4.0 * unit, 1.5 * unit, unit, 1.5 * unit, unit, 1.5 * unit],
            LineCap::Butt,
        ),
        BorderLineStyle::LongDash => (vec![6.0 * unit, 2.0 * unit], LineCap::Butt),
        BorderLineStyle::CircleDot => (vec![0.01, 2.5 * unit], LineCap::Round),
        _ => (Vec::new(), LineCap::Square),
    };
    StrokeStyle {
        width: width.max(0.25),
        dash_array,
        dash_offset: if dash_offset.is_finite() {
            dash_offset
        } else {
            0.0
        },
        cap,
        join,
        miter_limit,
    }
}

/// Emit a single [`WatermarkSpec`] (centered, diagonal, or tiled text/image/combined stamp).
pub fn emit_watermark_spec(
    page_width_px: f64,
    page_height_px: f64,
    wm: &WatermarkSpec,
    out: &mut Vec<PaintCommand>,
) {
    let safe_op = if wm.opacity.is_finite() {
        wm.opacity.clamp(0.0, 1.0)
    } else {
        0.25
    };
    if safe_op <= 1e-5 {
        return;
    }

    let (positions, angle_deg): (Vec<(f64, f64)>, f64) = match wm.layout {
        WatermarkLayout::Centered => (
            vec![(page_width_px * 0.5, page_height_px * 0.5)],
            wm.angle_deg,
        ),
        WatermarkLayout::Diagonal { explicit_angle_deg } => {
            let auto_deg = -(page_height_px.atan2(page_width_px.max(1.0))) * (180.0 / PI);
            let deg = explicit_angle_deg
                .filter(|a| a.is_finite())
                .unwrap_or(auto_deg);
            (vec![(page_width_px * 0.5, page_height_px * 0.5)], deg)
        }
        WatermarkLayout::Tiled {
            cols,
            rows,
            spacing_x_px,
            spacing_y_px,
            stagger_odd_rows,
        } => {
            let c_count = cols.clamp(1, 24);
            let r_count = rows.clamp(1, 24);
            let sx = if spacing_x_px.is_finite() && spacing_x_px > 1.0 {
                spacing_x_px
            } else {
                page_width_px / (c_count as f64)
            };
            let sy = if spacing_y_px.is_finite() && spacing_y_px > 1.0 {
                spacing_y_px
            } else {
                page_height_px / (r_count as f64)
            };
            let mut pts = Vec::with_capacity(c_count * r_count);
            for r in 0..r_count {
                let row_offset_x = if stagger_odd_rows && !r.is_multiple_of(2) {
                    sx * 0.5
                } else {
                    0.0
                };
                let cy = sy * (r as f64 + 0.5);
                for c in 0..c_count {
                    let cx = sx * (c as f64 + 0.5) + row_offset_x;
                    pts.push((cx, cy));
                }
            }
            (pts, wm.angle_deg)
        }
    };

    out.push(PaintCommand::PushOpacity {
        opacity: safe_op,
        blend_mode: wm.blend_mode,
        isolated: true,
    });

    let rad = angle_deg.to_radians();
    for (cx, cy) in positions {
        out.push(PaintCommand::Save);
        if rad.abs() > 1e-6 {
            out.push(PaintCommand::ConcatTransform(Transform2D::rotate_around(
                rad, cx, cy,
            )));
        }
        emit_watermark_content_at(cx, cy, &wm.content, out);
        out.push(PaintCommand::Restore);
    }

    out.push(PaintCommand::PopOpacity);
}

fn emit_watermark_content_at(
    cx: f64,
    cy: f64,
    content: &WatermarkContent,
    out: &mut Vec<PaintCommand>,
) {
    match content {
        WatermarkContent::Text {
            text,
            font_family,
            font_size_px,
            bold,
            italic,
            color,
        } => {
            if text.is_empty() {
                return;
            }
            let fs = font_size_px.max(6.0);
            let w = estimate_wm_text_width(text, fs);
            out.push(PaintCommand::DrawText {
                x: cx - w * 0.5,
                y: cy + fs * 0.35,
                text: text.clone(),
                font_family: font_family.clone(),
                font_resource_id: None,
                font_size_px: fs,
                bold: *bold,
                italic: *italic,
                color: *color,
                width_px: w,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: None,
                editor_only: false,
            });
        }
        WatermarkContent::Image {
            resource_id,
            width_px,
            height_px,
            effect,
        } => {
            let w = width_px.max(1.0);
            let h = height_px.max(1.0);
            out.push(PaintCommand::DrawImage {
                rect: rect_px(cx - w * 0.5, cy - h * 0.5, w, h),
                resource_id: *resource_id,
                source_crop: None,
                opacity: 1.0,
                effect: *effect,
            });
        }
        WatermarkContent::Combined {
            text,
            font_family,
            font_size_px,
            bold,
            color,
            resource_id,
            image_width_px,
            image_height_px,
            gap_px,
        } => {
            let iw = image_width_px.max(1.0);
            let ih = image_height_px.max(1.0);
            let fs = font_size_px.max(6.0);
            let gap = gap_px.max(2.0);
            let total_h = ih + gap + fs;
            let top_y = cy - total_h * 0.5;

            out.push(PaintCommand::DrawImage {
                rect: rect_px(cx - iw * 0.5, top_y, iw, ih),
                resource_id: *resource_id,
                source_crop: None,
                opacity: 1.0,
                effect: ImageEffectSpec::default(),
            });

            if !text.is_empty() {
                let tw = estimate_wm_text_width(text, fs);
                out.push(PaintCommand::DrawText {
                    x: cx - tw * 0.5,
                    y: top_y + ih + gap + fs * 0.85,
                    text: text.clone(),
                    font_family: font_family.clone(),
                    font_resource_id: None,
                    font_size_px: fs,
                    bold: *bold,
                    italic: false,
                    color: *color,
                    width_px: tw,
                    ratio_percent: 100,
                    spacing_percent: 0,
                    decorations: Box::new(TextDecorations::default()),
                    source_id: None,
                    editor_only: false,
                });
            }
        }
    }
}

/// Emit a deterministic security copy-prevention dot-pattern stamp (`복사 방지 도트 패턴`).
/// Returns the exact count of dots emitted.
pub fn emit_security_dot_pattern(
    page_width_px: f64,
    page_height_px: f64,
    stamp: &SecurityDotPatternSpec,
    out: &mut Vec<PaintCommand>,
) -> usize {
    let safe_op = if stamp.opacity.is_finite() {
        stamp.opacity.clamp(0.0, 1.0)
    } else {
        0.18
    };
    if safe_op <= 1e-5 || stamp.max_dots == 0 {
        return 0;
    }

    let cap = stamp.max_dots.min(16_384);
    let mut dots: Vec<(f64, f64, f64)> = Vec::new();

    match &stamp.kind {
        DotPatternKind::VoidTextMask {
            hidden_text,
            pitch_px,
            background_radius_px,
            foreground_radius_px,
            repeat_x,
            repeat_y,
        } => {
            let pitch = pitch_px.max(4.0);
            let bg_r = background_radius_px.clamp(0.25, pitch * 0.4);
            let fg_r = foreground_radius_px.clamp(bg_r, pitch * 0.48);
            let mask = rasterize_mask_5x7(hidden_text);
            let rx = (*repeat_x).clamp(1, 16);
            let ry = (*repeat_y).clamp(1, 16);

            let cols = ((page_width_px / pitch).floor() as usize).max(1);
            let rows = ((page_height_px / pitch).floor() as usize).max(1);
            let tile_cols = (cols / rx).max(mask.width.max(1));
            let tile_rows = (rows / ry).max(mask.height.max(1));

            'grid: for row in 0..rows {
                for col in 0..cols {
                    if dots.len() >= cap {
                        break 'grid;
                    }
                    let local_c = col % tile_cols;
                    let local_r = row % tile_rows;
                    let in_word = mask.sample_centered(local_c, local_r, tile_cols, tile_rows);
                    let r = if in_word { fg_r } else { bg_r };
                    let x = (col as f64 + 0.5) * pitch;
                    let y = (row as f64 + 0.5) * pitch;
                    dots.push((x, y, r));
                }
            }
        }
        DotPatternKind::MicroDotGrid {
            pitch_px,
            radius_px,
            jitter_px,
            seed,
        } => {
            let pitch = pitch_px.max(5.0);
            let radius = radius_px.clamp(0.25, pitch * 0.4);
            let jitter = jitter_px.clamp(0.0, pitch * 0.35);
            let cols = ((page_width_px / pitch).floor() as usize).max(1);
            let rows = ((page_height_px / pitch).floor() as usize).max(1);
            let mut rng = XorShift64::new(*seed);

            'micro: for row in 0..rows {
                for col in 0..cols {
                    if dots.len() >= cap {
                        break 'micro;
                    }
                    let jx = (rng.next_unit_f64() * 2.0 - 1.0) * jitter;
                    let jy = (rng.next_unit_f64() * 2.0 - 1.0) * jitter;
                    let x = ((col as f64 + 0.5) * pitch + jx).clamp(radius, page_width_px - radius);
                    let y =
                        ((row as f64 + 0.5) * pitch + jy).clamp(radius, page_height_px - radius);
                    dots.push((x, y, radius));
                }
            }
        }
        DotPatternKind::CornerVerificationMatrix {
            cells,
            cell_size_px,
            margin_inset_px,
            payload_hash,
        } => {
            let n = usize::from((*cells).clamp(5, 25));
            let cell = cell_size_px.max(1.5);
            let total = (n as f64) * cell;
            let inset = margin_inset_px.max(4.0);
            let origin_x = (page_width_px - inset - total).max(0.0);
            let origin_y = (page_height_px - inset - total).max(0.0);
            let r = cell * 0.36;

            let mut state = XorShift64::new(*payload_hash ^ 0xA5A5_5A5A_1234_5678);
            'mat: for row in 0..n {
                for col in 0..n {
                    if dots.len() >= cap {
                        break 'mat;
                    }
                    // Finder border on outer perimeter corners + payload bits inside.
                    let is_finder = (row < 3 && col < 3)
                        || (row < 3 && col >= n - 3)
                        || (row >= n - 3 && col < 3);
                    let bit = if is_finder {
                        true
                    } else {
                        (state.next_u64() & 1) == 1
                    };
                    if bit {
                        let x = origin_x + (col as f64 + 0.5) * cell;
                        let y = origin_y + (row as f64 + 0.5) * cell;
                        dots.push((x, y, r));
                    }
                }
            }
        }
    }

    if dots.is_empty() {
        return 0;
    }

    let dot_count = dots.len();
    out.push(PaintCommand::PushOpacity {
        opacity: safe_op,
        blend_mode: BlendMode::Normal,
        isolated: false,
    });
    for (x, y, r) in dots {
        out.push(PaintCommand::DrawEllipse {
            cx: x,
            cy: y,
            rx: r,
            ry: r,
            fill: Some(PaintBrush::Solid(stamp.color)),
            stroke: None,
        });
    }
    out.push(PaintCommand::PopOpacity);
    dot_count
}

/// Compose page border, page background fill/image, behind/front watermarks, and security
/// copy-prevention dot-pattern stamps for a single page.
pub fn compose_page_decor(
    page_index: usize,
    page_width_px: f64,
    page_height_px: f64,
    margins: &PageMarginsPx,
    spec: &PageDecorSpec,
) -> PageDecorResult {
    let mut result = PageDecorResult::default();

    if spec.apply_to.applies_to_page(page_index) {
        let border_rect = resolve_border_rect(spec, page_width_px, page_height_px, margins);
        let fill_rect =
            resolve_fill_rect(spec, page_width_px, page_height_px, margins, border_rect);
        result.border_rect = Some(border_rect);
        result.fill_rect = Some(fill_rect);

        result.background_tile_count = emit_background_fill(
            fill_rect,
            &spec.background_fill,
            &mut result.border_fill_commands,
        );
        emit_page_borders(border_rect, &spec.borders, &mut result.border_fill_commands);
    }

    for wm in &spec.watermarks {
        if !wm.apply_to.applies_to_page(page_index) {
            continue;
        }
        let target = match wm.layer {
            WatermarkLayer::Behind => &mut result.watermark_behind_commands,
            WatermarkLayer::Front => &mut result.watermark_front_commands,
        };
        emit_watermark_spec(page_width_px, page_height_px, wm, target);
    }

    for stamp in &spec.security_stamps {
        if !stamp.apply_to.applies_to_page(page_index) {
            continue;
        }
        let target = match stamp.layer {
            WatermarkLayer::Behind => &mut result.watermark_behind_commands,
            WatermarkLayer::Front => &mut result.watermark_front_commands,
        };
        result.security_dot_count +=
            emit_security_dot_pattern(page_width_px, page_height_px, stamp, target);
    }

    result
}

/// Deterministic xorshift64 PRNG (zero external deps, 100% wasm32-safe).
struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn next_unit_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
    }
}

/// Clean-room 5x7 bitmap mask used by `DotPatternKind::VoidTextMask`.
struct BitmapMask {
    width: usize,
    height: usize,
    pixels: Vec<bool>,
}

impl BitmapMask {
    fn sample_centered(
        &self,
        local_col: usize,
        local_row: usize,
        tile_cols: usize,
        tile_rows: usize,
    ) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let off_c = tile_cols.saturating_sub(self.width) / 2;
        let off_r = tile_rows.saturating_sub(self.height) / 2;
        if local_col < off_c || local_row < off_r {
            return false;
        }
        let mc = local_col - off_c;
        let mr = local_row - off_r;
        if mc >= self.width || mr >= self.height {
            return false;
        }
        self.pixels[mr * self.width + mc]
    }
}

fn rasterize_mask_5x7(text: &str) -> BitmapMask {
    let chars: Vec<char> = text.chars().take(16).collect();
    if chars.is_empty() {
        return BitmapMask {
            width: 0,
            height: 0,
            pixels: Vec::new(),
        };
    }
    let glyph_w = 5usize;
    let glyph_h = 7usize;
    let spacing = 1usize;
    let width = chars.len() * (glyph_w + spacing) - spacing;
    let mut pixels = vec![false; width * glyph_h];

    for (ci, &ch) in chars.iter().enumerate() {
        let rows = glyph_5x7(ch.to_ascii_uppercase());
        let base_x = ci * (glyph_w + spacing);
        for (r, &bits) in rows.iter().enumerate() {
            for c in 0..glyph_w {
                if ((bits >> (4 - c)) & 1) != 0 {
                    pixels[r * width + base_x + c] = true;
                }
            }
        }
    }

    BitmapMask {
        width,
        height: glyph_h,
        pixels,
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        ' ' => [0x00; 7],
        // Non-ASCII (e.g. Hangul "사본") renders a distinct 5x7 seal block motif.
        c if !c.is_ascii() => [0x1F, 0x11, 0x15, 0x1F, 0x15, 0x11, 0x1F],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F],
    }
}

fn estimate_wm_text_width(text: &str, font_size_px: f64) -> f64 {
    let fs = font_size_px.max(1.0);
    let mut units = 0.0;
    for ch in text.chars() {
        if ch.is_ascii() {
            units += 0.62;
        } else {
            units += 1.0;
        }
    }
    (units * fs).max(fs * 0.6)
}
