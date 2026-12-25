//! Duplex facing-page spread geometry, inside/outside mirror margins, binding gutter
//! placement, saddle-stitch creep compensation for thick booklets, trim/bleed/media boxes,
//! 4-up saddle-stitch sheet imposition, and prepress crop marks (Wave 17, 100% WASM-safe).

use crate::model::{PageBinding, PageDef};
use crate::paint::{BorderLineStyle, PaintColor, PaintCommand, StrokeStyle};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// CSS pixels per millimeter (`96 px / 25.4 mm`).
pub const PX_PER_MM: f64 = 96.0 / 25.4;

#[inline]
fn sanitize_nonneg(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn sanitize_coord(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// Convert millimeters to CSS pixels at 96 DPI.
#[inline]
pub fn mm_to_px(mm: f64) -> f64 {
    sanitize_coord(mm) * PX_PER_MM
}

/// Convert CSS pixels at 96 DPI to millimeters.
#[inline]
pub fn px_to_mm(px: f64) -> f64 {
    sanitize_coord(px) / PX_PER_MM
}

/// Physical side of a page within a duplex facing-page spread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PageSide {
    /// Non-facing single-sided page.
    #[default]
    Single,
    /// Left-hand page in LTR binding (1-based even pages: 2, 4, 6, ...); spine on right edge.
    Verso,
    /// Right-hand page in LTR binding (1-based odd pages: 1, 3, 5, ...); spine on left edge.
    Recto,
}

/// Reading/binding direction determining which side of a facing spread hosts the spine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BindingDirection {
    /// Standard Western / horizontal book: Verso on left, Recto on right; page 1 opens on right.
    #[default]
    LeftToRight,
    /// Vertical CJK / Arabic book: Recto on left, Verso on right; page 1 opens on left.
    RightToLeft,
}

/// Saddle-stitch creep compensation policy for thick multi-sheet booklets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CreepMode {
    /// Disable creep compensation (`0.0` shift on all sheets).
    None,
    /// Standard prepress compensation: outermost cover sheet stays at `0.0`, while inner sheets
    /// shift progressively inward toward the spine so face-trimming preserves uniform outer margins.
    #[default]
    InwardTowardSpine,
    /// Balanced centered creep: shifts outer sheets slightly outward and inner sheets slightly
    /// inward (`[-total/2 .. +total/2]`) to split margin impact evenly across the booklet.
    CenteredBalanced,
}

/// Prepress bleed and slug extensions around a page or facing spread trim box (CSS px).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BleedBoxSpec {
    pub top_px: f64,
    pub bottom_px: f64,
    /// Fore-edge (outer) bleed extension.
    pub outside_px: f64,
    /// Spine-edge (inside) bleed extension (clamped to `0.0` at the fold crease of 2-up spreads).
    pub inside_px: f64,
    /// Additional outer slug area beyond bleed for crop/registration marks and job metadata.
    #[serde(default)]
    pub slug_px: f64,
}

impl BleedBoxSpec {
    pub const ZERO: Self = Self {
        top_px: 0.0,
        bottom_px: 0.0,
        outside_px: 0.0,
        inside_px: 0.0,
        slug_px: 0.0,
    };

    /// Standard print-shop 3 mm bleed on top, bottom, and outside edges with 0 mm inside spine bleed.
    pub fn standard_3mm() -> Self {
        let b = mm_to_px(3.0);
        Self {
            top_px: b,
            bottom_px: b,
            outside_px: b,
            inside_px: 0.0,
            slug_px: 0.0,
        }
    }

    /// Uniform bleed on all four edges (e.g. for single-page export).
    pub fn uniform_mm(mm: f64) -> Self {
        let b = mm_to_px(mm.max(0.0));
        Self {
            top_px: b,
            bottom_px: b,
            outside_px: b,
            inside_px: b,
            slug_px: 0.0,
        }
    }

    pub fn with_slug_mm(mut self, slug_mm: f64) -> Self {
        self.slug_px = mm_to_px(slug_mm.max(0.0));
        self
    }
}

/// Complete geometric specification for duplex facing-page spreads and saddle-stitched booklets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookletSpreadConfig {
    /// Finished trim width of a single page (px).
    pub page_width_px: f64,
    /// Finished trim height of a single page (px).
    pub page_height_px: f64,
    pub top_margin_px: f64,
    pub bottom_margin_px: f64,
    /// Spine-side (inner) margin before adding `binding_gutter_px`.
    pub inside_margin_px: f64,
    /// Fore-edge (outer) margin.
    pub outside_margin_px: f64,
    #[serde(default)]
    pub header_margin_px: f64,
    #[serde(default)]
    pub footer_margin_px: f64,
    /// Extra binding gutter allowance added along the spine edge.
    #[serde(default)]
    pub binding_gutter_px: f64,
    #[serde(default)]
    pub binding: PageBinding,
    #[serde(default)]
    pub binding_direction: BindingDirection,
    /// Total logical page count of the booklet (used for saddle-stitch sheet count & creep).
    pub total_pages: usize,
    /// Single-leaf paper caliper thickness in millimeters (e.g. `0.10` mm for 80 gsm uncoated,
    /// `0.12` mm for 100 gsm). `0.0` disables caliper-derived creep.
    #[serde(default)]
    pub paper_thickness_mm: f64,
    #[serde(default)]
    pub creep_mode: CreepMode,
    /// Optional explicit total maximum creep override in px (takes precedence over paper thickness).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_creep_override_px: Option<f64>,
    #[serde(default)]
    pub bleed: BleedBoxSpec,
    /// When `true` (default book convention), page 1 is a standalone cover on the recto side and
    /// pages 2–3 form the first facing spread. When `false`, pages 1–2 form the first facing spread.
    #[serde(default = "default_true")]
    pub cover_starts_on_recto: bool,
}

fn default_true() -> bool {
    true
}

impl Default for BookletSpreadConfig {
    fn default() -> Self {
        Self::from_page_def(&PageDef::default(), PageBinding::DuplexSided, 16)
    }
}

impl BookletSpreadConfig {
    /// Construct spread configuration directly from a document IR [`PageDef`].
    pub fn from_page_def(page_def: &PageDef, binding: PageBinding, total_pages: usize) -> Self {
        Self {
            page_width_px: page_def.effective_width().to_px().max(1.0),
            page_height_px: page_def.effective_height().to_px().max(1.0),
            top_margin_px: page_def.margins.top.to_px().max(0.0),
            bottom_margin_px: page_def.margins.bottom.to_px().max(0.0),
            inside_margin_px: page_def.margins.left.to_px().max(0.0),
            outside_margin_px: page_def.margins.right.to_px().max(0.0),
            header_margin_px: page_def.header_margin.to_px().max(0.0),
            footer_margin_px: page_def.footer_margin.to_px().max(0.0),
            binding_gutter_px: page_def.gutter.to_px().max(0.0),
            binding,
            binding_direction: BindingDirection::LeftToRight,
            total_pages,
            paper_thickness_mm: 0.0,
            creep_mode: CreepMode::InwardTowardSpine,
            max_creep_override_px: None,
            bleed: BleedBoxSpec::ZERO,
            cover_starts_on_recto: true,
        }
    }

    /// Number of 4-page folded physical sheets required for saddle-stitch binding (`ceil(N / 4)`).
    #[inline]
    pub fn saddle_stitch_sheet_count(&self) -> usize {
        self.total_pages.max(1).div_ceil(4)
    }
}

/// Complete resolved geometry of a single page inside a duplex facing spread or booklet.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSpreadPage {
    /// 0-based page index.
    pub page_index: usize,
    /// 1-based page number.
    pub page_number: usize,
    pub side: PageSide,
    /// 0-based physical folded sheet index (`0` = outermost cover sheet, `sheet_count - 1` = centerfold).
    pub sheet_index: usize,
    pub sheet_count: usize,
    /// Finished trim rectangle in spread coordinates.
    pub trim_box: RectPx,
    /// Bleed rectangle in spread coordinates (spine bleed clamped to `0` on facing 2-up spreads).
    pub bleed_box: RectPx,
    /// Outermost media rectangle including slug margin in spread coordinates.
    pub media_box: RectPx,
    /// Live safe content area in spread coordinates after mirror margins, gutter, and creep shift.
    pub safe_content_box: RectPx,
    /// Same live content area in page-local coordinates (`0..page_width_px`).
    pub local_content_box: RectPx,
    pub effective_left_margin_px: f64,
    pub effective_right_margin_px: f64,
    /// Extra binding gutter applied on the spine edge (px).
    pub gutter_offset_px: f64,
    /// Signed horizontal creep shift applied to live content (`+x` moves right, `-x` moves left).
    pub creep_shift_x_px: f64,
    /// Unsigned creep compensation magnitude for this sheet (px).
    pub creep_magnitude_px: f64,
}

/// A facing-page spread pairing an optional left page and optional right page around a spine crease.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FacingSpread {
    pub spread_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_page: Option<ResolvedSpreadPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_page: Option<ResolvedSpreadPage>,
    /// Combined trim rectangle enclosing all pages in this spread.
    pub spread_trim_box: RectPx,
    /// Combined bleed rectangle enclosing all pages in this spread.
    pub spread_bleed_box: RectPx,
    /// Combined media/slug rectangle enclosing all pages in this spread.
    pub spread_media_box: RectPx,
    /// Horizontal X coordinate of the spine fold crease for 2-page facing spreads (`None` for solo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spine_x_px: Option<f64>,
}

/// Physical 4-page folded press sheet in saddle-stitch imposition order.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaddleStitchSheet {
    /// `0` = outermost cover sheet, `sheet_count - 1` = innermost centerfold sheet.
    pub sheet_index: usize,
    /// 0-based page index on front-left side (`None` if trailing blank padding page).
    pub front_left_page: Option<usize>,
    /// 0-based page index on front-right side.
    pub front_right_page: Option<usize>,
    /// 0-based page index on back-left side.
    pub back_left_page: Option<usize>,
    /// 0-based page index on back-right side.
    pub back_right_page: Option<usize>,
    /// Creep compensation magnitude for this sheet (px).
    pub creep_magnitude_px: f64,
}

/// Compute `(sheet_index, sheet_count)` for a 0-based `page_index` in a saddle-stitched booklet
/// of `total_pages` pages (padded up to the next multiple of 4).
///
/// - Sheet `0` is the outermost cover signature (e.g., pages 1, 2, N-1, N).
/// - Sheet `sheet_count - 1` is the innermost centerfold signature (middle 4 pages).
pub fn saddle_stitch_sheet_index(page_index: usize, total_pages: usize) -> (usize, usize) {
    let sheet_count = total_pages.max(1).div_ceil(4);
    let padded_pages = sheet_count * 4;
    let clamped_p = page_index.min(padded_pages - 1);
    let dist_from_outer = clamped_p.min(padded_pages - 1 - clamped_p);
    let sheet_idx = (dist_from_outer / 2).min(sheet_count - 1);
    (sheet_idx, sheet_count)
}

/// Compute signed creep magnitude in CSS pixels for `sheet_index` (`0..sheet_count`).
///
/// Under [`CreepMode::InwardTowardSpine`]:
/// - Sheet `0` (outermost cover) returns `0.0`.
/// - Inner sheet `s` returns `s * mm_to_px(paper_thickness_mm)` (or linear interpolation up to
///   `max_creep_override_px` when specified).
///
/// Under [`CreepMode::CenteredBalanced`]:
/// - Returns `raw_creep - 0.5 * max_creep` so outermost sheets shift slightly outward (`-`) and
///   innermost centerfold sheets shift inward (`+`).
pub fn compute_sheet_creep_px(
    sheet_index: usize,
    sheet_count: usize,
    paper_thickness_mm: f64,
    mode: CreepMode,
    max_creep_override_px: Option<f64>,
) -> f64 {
    if matches!(mode, CreepMode::None) || sheet_count <= 1 {
        return 0.0;
    }

    let max_steps = (sheet_count - 1) as f64;
    let step = (sheet_index.min(sheet_count - 1)) as f64;
    let max_creep = match max_creep_override_px {
        Some(v) => sanitize_nonneg(v),
        None => max_steps * mm_to_px(sanitize_nonneg(paper_thickness_mm)),
    };

    if max_creep <= 0.0 {
        return 0.0;
    }

    let linear = max_creep * (step / max_steps);
    match mode {
        CreepMode::None => 0.0,
        CreepMode::InwardTowardSpine => linear,
        CreepMode::CenteredBalanced => linear - 0.5 * max_creep,
    }
}

/// Determine physical [`PageSide`] for a 0-based `page_index` under `config`.
pub fn page_side_for_index(page_index: usize, config: &BookletSpreadConfig) -> PageSide {
    if !matches!(config.binding, PageBinding::DuplexSided) {
        return PageSide::Single;
    }
    let page_num = page_index + 1;
    let is_even = page_num.is_multiple_of(2);
    if config.cover_starts_on_recto {
        if is_even {
            PageSide::Verso
        } else {
            PageSide::Recto
        }
    } else if is_even {
        PageSide::Recto
    } else {
        PageSide::Verso
    }
}

/// Returns `true` when the page's binding spine is along its right edge (`+x`),
/// or `false` when the spine is along its left edge (`-x`).
fn spine_is_on_right(side: PageSide, direction: BindingDirection) -> bool {
    match (side, direction) {
        (PageSide::Single, BindingDirection::LeftToRight) => false,
        (PageSide::Single, BindingDirection::RightToLeft) => true,
        (PageSide::Verso, BindingDirection::LeftToRight) => true,
        (PageSide::Recto, BindingDirection::LeftToRight) => false,
        (PageSide::Verso, BindingDirection::RightToLeft) => false,
        (PageSide::Recto, BindingDirection::RightToLeft) => true,
    }
}

/// Resolve complete trim, bleed, media, mirror-margin, gutter, and creep-compensated content
/// geometry for a single 0-based `page_index` placed at `spread_origin_x` in spread coordinates.
pub fn resolve_booklet_page(
    page_index: usize,
    config: &BookletSpreadConfig,
    spread_origin_x: f64,
    is_facing_pair: bool,
) -> ResolvedSpreadPage {
    let w = sanitize_nonneg(config.page_width_px).max(1.0);
    let h = sanitize_nonneg(config.page_height_px).max(1.0);
    let origin_x = sanitize_coord(spread_origin_x);

    let side = page_side_for_index(page_index, config);
    let spine_right = spine_is_on_right(side, config.binding_direction);

    let top_m = sanitize_nonneg(config.top_margin_px);
    let bottom_m = sanitize_nonneg(config.bottom_margin_px);
    let header_m = sanitize_nonneg(config.header_margin_px);
    let footer_m = sanitize_nonneg(config.footer_margin_px);
    let inside_m = sanitize_nonneg(config.inside_margin_px);
    let outside_m = sanitize_nonneg(config.outside_margin_px);
    let gutter = sanitize_nonneg(config.binding_gutter_px);

    let (sheet_index, sheet_count) =
        saddle_stitch_sheet_index(page_index, config.total_pages.max(page_index + 1));
    let signed_creep = if matches!(config.binding, PageBinding::DuplexSided) {
        compute_sheet_creep_px(
            sheet_index,
            sheet_count,
            config.paper_thickness_mm,
            config.creep_mode,
            config.max_creep_override_px,
        )
    } else {
        0.0
    };

    // Moving inward toward the spine:
    // - If spine is on the right edge (e.g. LTR Verso), inward shift is `+signed_creep`.
    // - If spine is on the left edge (e.g. LTR Recto), inward shift is `-signed_creep`.
    let creep_shift_x_px = if spine_right {
        signed_creep
    } else {
        -signed_creep
    };

    let (base_left_m, base_right_m, top_gutter) = match config.binding {
        PageBinding::TopFlip => (inside_m, outside_m, gutter),
        PageBinding::SingleSided => (inside_m + gutter, outside_m, 0.0),
        PageBinding::DuplexSided => {
            if spine_right {
                (outside_m, inside_m + gutter, 0.0)
            } else {
                (inside_m + gutter, outside_m, 0.0)
            }
        }
    };

    let content_w = (w - base_left_m - base_right_m).max(1.0);
    let content_y = top_m + header_m + top_gutter;
    let content_h = (h - top_m - header_m - bottom_m - footer_m - top_gutter).max(1.0);

    // Apply horizontal creep shift clamped safely within `[0, w - content_w]`.
    let local_x = (base_left_m + creep_shift_x_px).clamp(0.0, (w - content_w).max(0.0));
    let effective_left_margin_px = local_x;
    let effective_right_margin_px = (w - local_x - content_w).max(0.0);

    let local_content_box = RectPx {
        x: local_x,
        y: content_y,
        width: content_w,
        height: content_h,
    };
    let safe_content_box = RectPx {
        x: origin_x + local_x,
        y: content_y,
        width: content_w,
        height: content_h,
    };

    let trim_box = RectPx {
        x: origin_x,
        y: 0.0,
        width: w,
        height: h,
    };

    let b_top = sanitize_nonneg(config.bleed.top_px);
    let b_bottom = sanitize_nonneg(config.bleed.bottom_px);
    let b_out = sanitize_nonneg(config.bleed.outside_px);
    let b_in = if is_facing_pair {
        0.0
    } else {
        sanitize_nonneg(config.bleed.inside_px)
    };
    let (b_left, b_right) = if spine_right {
        (b_out, b_in)
    } else {
        (b_in, b_out)
    };

    let bleed_box = RectPx {
        x: trim_box.x - b_left,
        y: trim_box.y - b_top,
        width: trim_box.width + b_left + b_right,
        height: trim_box.height + b_top + b_bottom,
    };

    let slug = sanitize_nonneg(config.bleed.slug_px);
    let (s_left, s_right) = if is_facing_pair {
        if spine_right {
            (slug, 0.0)
        } else {
            (0.0, slug)
        }
    } else {
        (slug, slug)
    };
    let media_box = RectPx {
        x: bleed_box.x - s_left,
        y: bleed_box.y - slug,
        width: bleed_box.width + s_left + s_right,
        height: bleed_box.height + 2.0 * slug,
    };

    ResolvedSpreadPage {
        page_index,
        page_number: page_index + 1,
        side,
        sheet_index,
        sheet_count,
        trim_box,
        bleed_box,
        media_box,
        safe_content_box,
        local_content_box,
        effective_left_margin_px,
        effective_right_margin_px,
        gutter_offset_px: gutter,
        creep_shift_x_px,
        creep_magnitude_px: signed_creep.abs(),
    }
}

/// Build all facing-page spreads for a booklet or duplex document.
///
/// - In `SingleSided` or `TopFlip` mode, emits one solo spread per page.
/// - In `DuplexSided` LTR mode with `cover_starts_on_recto == true`:
///   - Spread 0: solo right-hand cover (page 1)
///   - Spread 1: facing pages 2 (left/verso) & 3 (right/recto)
///   - ...
///   - Final spread: solo left-hand back cover if `total_pages` is even.
/// - In `DuplexSided` RTL mode, left/right positions mirror cleanly (page 1 solo left, etc.).
pub fn build_facing_spreads(config: &BookletSpreadConfig) -> Vec<FacingSpread> {
    let total = config.total_pages;
    if total == 0 {
        return Vec::new();
    }

    let w = sanitize_nonneg(config.page_width_px).max(1.0);
    let mut spreads = Vec::new();

    if !matches!(config.binding, PageBinding::DuplexSided) {
        for p in 0..total {
            let resolved = resolve_booklet_page(p, config, 0.0, false);
            spreads.push(FacingSpread {
                spread_index: p,
                left_page: None,
                right_page: Some(resolved),
                spread_trim_box: resolved.trim_box,
                spread_bleed_box: resolved.bleed_box,
                spread_media_box: resolved.media_box,
                spine_x_px: None,
            });
        }
        return spreads;
    }

    let mut p = 0usize;
    let is_rtl = config.binding_direction == BindingDirection::RightToLeft;

    if config.cover_starts_on_recto {
        let cover = resolve_booklet_page(0, config, 0.0, false);
        let (left_page, right_page) = if is_rtl {
            (Some(cover), None)
        } else {
            (None, Some(cover))
        };
        spreads.push(FacingSpread {
            spread_index: spreads.len(),
            left_page,
            right_page,
            spread_trim_box: cover.trim_box,
            spread_bleed_box: cover.bleed_box,
            spread_media_box: cover.media_box,
            spine_x_px: None,
        });
        p = 1;
    }

    while p < total {
        if p + 1 < total {
            let (left_idx, right_idx) = if is_rtl { (p + 1, p) } else { (p, p + 1) };
            let left = resolve_booklet_page(left_idx, config, 0.0, true);
            let right = resolve_booklet_page(right_idx, config, w, true);
            let spread_trim_box = union_rect(left.trim_box, right.trim_box);
            let spread_bleed_box = union_rect(left.bleed_box, right.bleed_box);
            let spread_media_box = union_rect(left.media_box, right.media_box);
            spreads.push(FacingSpread {
                spread_index: spreads.len(),
                left_page: Some(left),
                right_page: Some(right),
                spread_trim_box,
                spread_bleed_box,
                spread_media_box,
                spine_x_px: Some(w),
            });
            p += 2;
        } else {
            let back = resolve_booklet_page(p, config, 0.0, false);
            let (left_page, right_page) = if is_rtl {
                (None, Some(back))
            } else {
                (Some(back), None)
            };
            spreads.push(FacingSpread {
                spread_index: spreads.len(),
                left_page,
                right_page,
                spread_trim_box: back.trim_box,
                spread_bleed_box: back.bleed_box,
                spread_media_box: back.media_box,
                spine_x_px: None,
            });
            p += 1;
        }
    }

    spreads
}

/// Build physical 4-up saddle-stitch press sheet imposition order from outermost cover sheet (`0`)
/// to innermost centerfold sheet (`sheet_count - 1`).
///
/// For an 8-page LTR booklet (`0..8`, i.e., 1-based pages 1..8):
/// - Sheet 0 (outermost): Front `(8, 1)`, Back `(2, 7)`
/// - Sheet 1 (centerfold): Front `(6, 3)`, Back `(4, 5)`
pub fn build_saddle_stitch_imposition(config: &BookletSpreadConfig) -> Vec<SaddleStitchSheet> {
    let total = config.total_pages;
    if total == 0 {
        return Vec::new();
    }
    let sheet_count = config.saddle_stitch_sheet_count();
    let padded = sheet_count * 4;
    let is_rtl = config.binding_direction == BindingDirection::RightToLeft;

    let opt_page = |idx: usize| -> Option<usize> { (idx < total).then_some(idx) };

    let mut sheets = Vec::with_capacity(sheet_count);
    for s in 0..sheet_count {
        let fl_raw = padded - 1 - 2 * s;
        let fr_raw = 2 * s;
        let bl_raw = 2 * s + 1;
        let br_raw = padded - 2 - 2 * s;

        let (front_left_page, front_right_page, back_left_page, back_right_page) = if is_rtl {
            (
                opt_page(fr_raw),
                opt_page(fl_raw),
                opt_page(br_raw),
                opt_page(bl_raw),
            )
        } else {
            (
                opt_page(fl_raw),
                opt_page(fr_raw),
                opt_page(bl_raw),
                opt_page(br_raw),
            )
        };

        let creep_mag = compute_sheet_creep_px(
            s,
            sheet_count,
            config.paper_thickness_mm,
            config.creep_mode,
            config.max_creep_override_px,
        )
        .abs();

        sheets.push(SaddleStitchSheet {
            sheet_index: s,
            front_left_page,
            front_right_page,
            back_left_page,
            back_right_page,
            creep_magnitude_px: creep_mag,
        });
    }

    sheets
}

/// Emit crisp prepress corner crop marks (and optional spine fold marks) outside
/// `spread.spread_trim_box` as Paint IR v2 [`PaintCommand::StrokeLine`] primitives.
pub fn generate_crop_mark_commands(
    spread: &FacingSpread,
    mark_length_px: f64,
    mark_offset_px: f64,
) -> Vec<PaintCommand> {
    let len = sanitize_nonneg(mark_length_px).max(1.0);
    let off = sanitize_nonneg(mark_offset_px);
    let t = spread.spread_trim_box;
    let x0 = t.x;
    let x1 = t.x + t.width;
    let y0 = t.y;
    let y1 = t.y + t.height;

    let stroke = StrokeStyle::solid(0.5);
    let reg_black = PaintColor::BLACK;
    let mut cmds = Vec::with_capacity(10);

    let mut line = |ax: f64, ay: f64, bx: f64, by: f64| {
        cmds.push(PaintCommand::StrokeLine {
            x1: ax,
            y1: ay,
            x2: bx,
            y2: by,
            stroke: stroke.clone(),
            color: reg_black,
            border_style: BorderLineStyle::Solid,
        });
    };

    // Top-left corner marks.
    line(x0 - off - len, y0, x0 - off, y0);
    line(x0, y0 - off - len, x0, y0 - off);
    // Top-right corner marks.
    line(x1 + off, y0, x1 + off + len, y0);
    line(x1, y0 - off - len, x1, y0 - off);
    // Bottom-left corner marks.
    line(x0 - off - len, y1, x0 - off, y1);
    line(x0, y1 + off, x0, y1 + off + len);
    // Bottom-right corner marks.
    line(x1 + off, y1, x1 + off + len, y1);
    line(x1, y1 + off, x1, y1 + off + len);

    // Optional top/bottom spine fold marks for 2-page facing spreads.
    if let Some(sx) = spread.spine_x_px {
        let dashed = StrokeStyle::dashed(0.5, vec![3.0, 2.0]);
        cmds.push(PaintCommand::StrokeLine {
            x1: sx,
            y1: y0 - off - len,
            x2: sx,
            y2: y0 - off,
            stroke: dashed.clone(),
            color: reg_black,
            border_style: BorderLineStyle::Dash,
        });
        cmds.push(PaintCommand::StrokeLine {
            x1: sx,
            y1: y1 + off,
            x2: sx,
            y2: y1 + off + len,
            stroke: dashed,
            color: reg_black,
            border_style: BorderLineStyle::Dash,
        });
    }

    cmds
}

fn union_rect(a: RectPx, b: RectPx) -> RectPx {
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
