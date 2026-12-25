//! Prepress Page Box Hierarchy (`/MediaBox` ⊇ `/CropBox` ⊇ `/BleedBox` ⊇ `/TrimBox` ⊇ `/ArtBox`)
//! Validator & Pure-Vector Prepress Printer Marks Generator.
//!
//! Pure-Rust, zero-`unsafe`, 100% deterministic and `wasm32`-safe implementation covering:
//! - ISO 32000-1 §14.11.2 & ISO 15930-7 (PDF/X-4 §6.2.6) page box nesting invariant checker
//!   (`/MediaBox` ⊇ `/CropBox` ⊇ `/BleedBox` ⊇ `/TrimBox` ⊇ `/ArtBox`), PDF/X mutual exclusion
//!   checks (`/TrimBox` vs `/ArtBox`), bleed/slug clearance checks, and auto-clamping repair
//! - Pure-vector Prepress Printer Marks content-stream generator:
//!   - Trim/crop corner marks (standard single-line & Japanese/Korean double-line `Tombo`)
//!   - Bleed corner marks aligned to `/BleedBox`
//!   - 4-plate `/Separation /All` Registration bullseye targets (concentric cubic-Bézier rings,
//!     crosshairs, and alternating solid quadrants)
//!   - 11-step (0%..=100%) CMYK + RGB grayscale density calibration color bars + RGB overprint &
//!     3-ink neutral gray-balance control patches
//!   - Slug-area job / deterministic date / plate-list / output-intent metadata strip
//!   - Optional PDF/UA-1 `/Artifact << /Type /Pagination /Subtype /PrinterMark >> BDC ... EMC`
//!     wrapping so press marks never trigger untagged-content accessibility failures

use crate::renderer::fast_fmt::{write_f2, write_f3};
use crate::renderer::pdf_pro::imposition::PageBoxes;
use crate::renderer::pdf_pro::print_pro::spot_devicen::{
    AlternateColorSpace, CompiledColorSpace, SpotColorSpec, compile_separation_color_space,
};
use crate::renderer::pdf_pro::{PdfObjectWriter, pdf_escape_literal, pdf_escape_name};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Conversion factor from millimeters to PostScript/PDF points (`72 / 25.4`).
pub const PT_PER_MM: f64 = 72.0 / 25.4;

/// Cubic Bézier control-point factor for a quarter-circle arc (`4 * (sqrt(2) - 1) / 3`).
const BEZIER_CIRCLE_KAPPA: f64 = 0.552_284_749_830_793_6;

/// Standard default prepress bleed margin (`3.0 mm` ≈ `8.504 pt`).
pub const DEFAULT_BLEED_PT: f64 = 3.0 * PT_PER_MM;

/// Standard default outer slug area beyond the bleed box (`28.0 pt` ≈ `9.88 mm`).
pub const DEFAULT_SLUG_PT: f64 = 28.0;

// ============================================================================
// 1. PDF Rectangle & Prepress Page Box Hierarchy (ISO 32000-1 §14.11.2)
// ============================================================================

/// Axis-aligned PDF page box rectangle `[llx, lly, urx, ury]` in PDF user-space points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PdfBoxRect {
    pub llx: f64,
    pub lly: f64,
    pub urx: f64,
    pub ury: f64,
}

impl PdfBoxRect {
    /// Construct a rectangle from lower-left and upper-right coordinates in points.
    #[inline]
    pub const fn new(llx: f64, lly: f64, urx: f64, ury: f64) -> Self {
        Self { llx, lly, urx, ury }
    }

    /// Construct a rectangle from `[llx, lly, urx, ury]`.
    #[inline]
    pub const fn from_array(arr: [f64; 4]) -> Self {
        Self {
            llx: arr[0],
            lly: arr[1],
            urx: arr[2],
            ury: arr[3],
        }
    }

    /// Construct a rectangle originating at `(0, 0)` with size `(width_pt, height_pt)`.
    #[inline]
    pub const fn from_size(width_pt: f64, height_pt: f64) -> Self {
        Self {
            llx: 0.0,
            lly: 0.0,
            urx: width_pt,
            ury: height_pt,
        }
    }

    /// Construct a rectangle originating at `(0, 0)` from dimensions in millimeters.
    #[inline]
    pub fn from_mm(width_mm: f64, height_mm: f64) -> Self {
        Self::from_size(width_mm * PT_PER_MM, height_mm * PT_PER_MM)
    }

    /// Convert to `[llx, lly, urx, ury]`.
    #[inline]
    pub const fn to_array(self) -> [f64; 4] {
        [self.llx, self.lly, self.urx, self.ury]
    }

    /// Width (`urx - llx`).
    #[inline]
    pub fn width(self) -> f64 {
        self.urx - self.llx
    }

    /// Height (`ury - lly`).
    #[inline]
    pub fn height(self) -> f64 {
        self.ury - self.lly
    }

    /// Center point `(cx, cy)`.
    #[inline]
    pub fn center(self) -> (f64, f64) {
        ((self.llx + self.urx) * 0.5, (self.lly + self.ury) * 0.5)
    }

    /// Area in square points (0 if inverted).
    #[inline]
    pub fn area(self) -> f64 {
        self.width().max(0.0) * self.height().max(0.0)
    }

    /// Returns `true` if all coordinates are finite and `llx < urx && lly < ury`.
    #[inline]
    pub fn is_valid_normalized(self) -> bool {
        self.llx.is_finite()
            && self.lly.is_finite()
            && self.urx.is_finite()
            && self.ury.is_finite()
            && self.llx < self.urx
            && self.lly < self.ury
    }

    /// Return a normalized rectangle with `llx <= urx` and `lly <= ury`.
    #[inline]
    pub fn normalized(self) -> Self {
        Self {
            llx: self.llx.min(self.urx),
            lly: self.lly.min(self.ury),
            urx: self.llx.max(self.urx),
            ury: self.lly.max(self.ury),
        }
    }

    /// Returns `true` if `self` contains `inner` (`self ⊇ inner`) within tolerance `eps`.
    #[inline]
    pub fn contains_rect(self, inner: Self, eps: f64) -> bool {
        inner.llx >= self.llx - eps
            && inner.lly >= self.lly - eps
            && inner.urx <= self.urx + eps
            && inner.ury <= self.ury + eps
    }

    /// Returns `true` if `self` contains a point `(x, y)` within tolerance `eps`.
    #[inline]
    pub fn contains_point(self, x: f64, y: f64, eps: f64) -> bool {
        x >= self.llx - eps && x <= self.urx + eps && y >= self.lly - eps && y <= self.ury + eps
    }

    /// Returns `true` if `self` strictly intersects the interior of `other` (overlap area > `eps`).
    #[inline]
    pub fn overlaps_interior(self, other: Self, eps: f64) -> bool {
        let ix0 = self.llx.max(other.llx);
        let iy0 = self.lly.max(other.lly);
        let ix1 = self.urx.min(other.urx);
        let iy1 = self.ury.min(other.ury);
        (ix1 - ix0) > eps && (iy1 - iy0) > eps
    }

    /// Expand outward on all four sides by `delta`.
    #[inline]
    pub fn expand(self, delta: f64) -> Self {
        Self {
            llx: self.llx - delta,
            lly: self.lly - delta,
            urx: self.urx + delta,
            ury: self.ury + delta,
        }
    }

    /// Inset inward on all four sides by `delta`, preserving a non-degenerate box if possible.
    #[inline]
    pub fn inset(self, delta: f64) -> Self {
        let max_dx = (self.width() * 0.5 - 0.5).max(0.0);
        let max_dy = (self.height() * 0.5 - 0.5).max(0.0);
        let dx = delta.min(max_dx);
        let dy = delta.min(max_dy);
        Self {
            llx: self.llx + dx,
            lly: self.lly + dy,
            urx: self.urx - dx,
            ury: self.ury - dy,
        }
    }

    /// Clamp `self` so that it lies entirely within `outer`.
    #[inline]
    pub fn clamp_inside(self, outer: Self) -> Self {
        let n = self.normalized();
        let o = outer.normalized();
        let llx = n.llx.clamp(o.llx, o.urx);
        let lly = n.lly.clamp(o.lly, o.ury);
        let urx = n.urx.clamp(llx, o.urx);
        let ury = n.ury.clamp(lly, o.ury);
        Self { llx, lly, urx, ury }
    }

    /// Format as a PDF array `[llx lly urx ury]`.
    pub fn to_pdf_array(self) -> String {
        let mut s = String::with_capacity(48);
        s.push('[');
        write_f3(&mut s, self.llx);
        s.push(' ');
        write_f3(&mut s, self.lly);
        s.push(' ');
        write_f3(&mut s, self.urx);
        s.push(' ');
        write_f3(&mut s, self.ury);
        s.push(']');
        s
    }
}

/// Standard ISO/JIS/ANSI print sheet size presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PressSheetPreset {
    #[default]
    A4,
    A3,
    A5,
    B5Jis,
    Letter,
    Legal,
    Tabloid,
    Sra4,
    Sra3,
}

impl PressSheetPreset {
    /// Finished trim dimensions `(width_pt, height_pt)` in portrait orientation.
    pub fn trim_size_pt(self) -> (f64, f64) {
        match self {
            Self::A4 => (210.0 * PT_PER_MM, 297.0 * PT_PER_MM),
            Self::A3 => (297.0 * PT_PER_MM, 420.0 * PT_PER_MM),
            Self::A5 => (148.0 * PT_PER_MM, 210.0 * PT_PER_MM),
            Self::B5Jis => (182.0 * PT_PER_MM, 257.0 * PT_PER_MM),
            Self::Letter => (612.0, 792.0),
            Self::Legal => (612.0, 1008.0),
            Self::Tabloid => (792.0, 1224.0),
            Self::Sra4 => (225.0 * PT_PER_MM, 320.0 * PT_PER_MM),
            Self::Sra3 => (320.0 * PT_PER_MM, 450.0 * PT_PER_MM),
        }
    }
}

/// Complete 5-level PDF Prepress Page Box Hierarchy (ISO 32000-1 §14.11.2):
/// `/MediaBox` ⊇ `/CropBox` ⊇ `/BleedBox` ⊇ `/TrimBox` ⊇ `/ArtBox`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PrepressPageBoxes {
    /// Physical press sheet or output medium boundary (mandatory in every PDF page).
    pub media_box: PdfBoxRect,
    /// Visible display/print clipping boundary (defaults to `media_box` when omitted).
    pub crop_box: Option<PdfBoxRect>,
    /// Clipping region for production bleed (typically `trim_box` expanded by 3–5 mm).
    pub bleed_box: Option<PdfBoxRect>,
    /// Intended finished dimensions of the page after trimming.
    pub trim_box: Option<PdfBoxRect>,
    /// Meaningful artwork/safe-area extent inside the trimmed page.
    pub art_box: Option<PdfBoxRect>,
}

impl PrepressPageBoxes {
    /// Build a strictly nested prepress box hierarchy from finished trim dimensions `(trim_w, trim_h)`,
    /// uniform `bleed_pt`, outer `slug_pt` for printer marks, and optional `art_inset_pt`.
    ///
    /// Coordinate origin `(0, 0)` is the lower-left corner of `/MediaBox`.
    pub fn from_trim(
        trim_w: f64,
        trim_h: f64,
        bleed_pt: f64,
        slug_pt: f64,
        art_inset_pt: Option<f64>,
    ) -> Self {
        let bleed = bleed_pt.max(0.0);
        let slug = slug_pt.max(0.0);
        let pad = bleed + slug;
        let media_w = trim_w + 2.0 * pad;
        let media_h = trim_h + 2.0 * pad;
        let media_box = PdfBoxRect::new(0.0, 0.0, media_w, media_h);
        let crop_box = Some(media_box);
        let bleed_box = Some(PdfBoxRect::new(slug, slug, media_w - slug, media_h - slug));
        let trim = PdfBoxRect::new(pad, pad, pad + trim_w, pad + trim_h);
        let art_box = art_inset_pt.map(|inset| trim.inset(inset.max(0.0)));
        Self {
            media_box,
            crop_box,
            bleed_box,
            trim_box: Some(trim),
            art_box,
        }
    }

    /// Build from a [`PressSheetPreset`] with standard 3 mm bleed and 28 pt slug margin.
    pub fn from_preset(preset: PressSheetPreset, bleed_pt: f64, slug_pt: f64) -> Self {
        let (w, h) = preset.trim_size_pt();
        Self::from_trim(w, h, bleed_pt, slug_pt, None)
    }

    /// Convert from existing [`crate::renderer::pdf_pro::imposition::PageBoxes`].
    pub fn from_imposition_boxes(boxes: PageBoxes) -> Self {
        Self {
            media_box: PdfBoxRect::from_array(boxes.media_box),
            crop_box: Some(PdfBoxRect::from_array(boxes.crop_box)),
            bleed_box: Some(PdfBoxRect::from_array(boxes.bleed_box)),
            trim_box: Some(PdfBoxRect::from_array(boxes.trim_box)),
            art_box: None,
        }
    }

    /// Convert to [`crate::renderer::pdf_pro::imposition::PageBoxes`] (resolving defaults).
    pub fn to_imposition_boxes(self) -> PageBoxes {
        let crop = self.effective_crop_box();
        let bleed = self.effective_bleed_box();
        let trim = self.effective_trim_box();
        PageBoxes {
            media_box: self.media_box.to_array(),
            crop_box: crop.to_array(),
            bleed_box: bleed.to_array(),
            trim_box: trim.to_array(),
        }
    }

    /// Effective `/CropBox` (defaults to `/MediaBox` per ISO 32000-1 Table 30).
    #[inline]
    pub fn effective_crop_box(self) -> PdfBoxRect {
        self.crop_box.unwrap_or(self.media_box)
    }

    /// Effective `/BleedBox` (defaults to `/CropBox` per ISO 32000-1 Table 30).
    #[inline]
    pub fn effective_bleed_box(self) -> PdfBoxRect {
        self.bleed_box.unwrap_or_else(|| self.effective_crop_box())
    }

    /// Effective `/TrimBox` (defaults to `/CropBox` per ISO 32000-1 Table 30).
    #[inline]
    pub fn effective_trim_box(self) -> PdfBoxRect {
        self.trim_box.unwrap_or_else(|| self.effective_crop_box())
    }

    /// Minimum bleed margin around `/TrimBox` on all 4 edges (in points).
    pub fn min_bleed_margin_pt(self) -> f64 {
        let trim = self.effective_trim_box();
        let bleed = self.effective_bleed_box();
        let left = trim.llx - bleed.llx;
        let bottom = trim.lly - bleed.lly;
        let right = bleed.urx - trim.urx;
        let top = bleed.ury - trim.ury;
        left.min(bottom).min(right).min(top)
    }

    /// Minimum slug clearance between `/BleedBox` and `/MediaBox` on all 4 edges (in points).
    pub fn min_slug_clearance_pt(self) -> f64 {
        let bleed = self.effective_bleed_box();
        let media = self.media_box;
        let left = bleed.llx - media.llx;
        let bottom = bleed.lly - media.lly;
        let right = media.urx - bleed.urx;
        let top = media.ury - bleed.ury;
        left.min(bottom).min(right).min(top)
    }

    /// Project/clamp all boxes into strict valid nesting order:
    /// `/MediaBox` ⊇ `/CropBox` ⊇ `/BleedBox` ⊇ `/TrimBox` ⊇ `/ArtBox`.
    pub fn clamp_to_valid_hierarchy(self) -> Self {
        let media = self.media_box.normalized();
        let crop = self.crop_box.map(|b| b.clamp_inside(media));
        let eff_crop = crop.unwrap_or(media);
        let bleed = self.bleed_box.map(|b| b.clamp_inside(eff_crop));
        let eff_bleed = bleed.unwrap_or(eff_crop);
        let trim = self.trim_box.map(|b| b.clamp_inside(eff_bleed));
        let eff_trim = trim.unwrap_or(eff_bleed);
        let art = self.art_box.map(|b| b.clamp_inside(eff_trim));
        Self {
            media_box: media,
            crop_box: crop,
            bleed_box: bleed,
            trim_box: trim,
            art_box: art,
        }
    }

    /// Format the `/MediaBox`, `/CropBox`, `/BleedBox`, `/TrimBox`, `/ArtBox` entries
    /// ready to splice into a PDF `/Page` dictionary.
    pub fn write_pdf_page_dict_entries(&self, out: &mut String, omit_art_when_trim_present: bool) {
        let _ = write!(out, " /MediaBox {}", self.media_box.to_pdf_array());
        if let Some(crop) = self.crop_box {
            let _ = write!(out, " /CropBox {}", crop.to_pdf_array());
        }
        if let Some(bleed) = self.bleed_box {
            let _ = write!(out, " /BleedBox {}", bleed.to_pdf_array());
        }
        if let Some(trim) = self.trim_box {
            let _ = write!(out, " /TrimBox {}", trim.to_pdf_array());
        }
        if let Some(art) = self.art_box
            && !(omit_art_when_trim_present && self.trim_box.is_some())
        {
            let _ = write!(out, " /ArtBox {}", art.to_pdf_array());
        }
    }
}

/// Configuration options for prepress page-box hierarchy verification.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BoxValidationOptions {
    /// Floating-point nesting tolerance in points (default `1e-4` pt).
    pub epsilon_pt: f64,
    /// Enforce ISO 15930-7 (PDF/X-4 §6.2.6) rule that a page must NOT contain BOTH `/TrimBox`
    /// and `/ArtBox` simultaneously.
    pub pdfx_forbid_both_trim_and_art: bool,
    /// Require at least one of `/TrimBox` or `/ArtBox` to be explicitly specified (PDF/X rule).
    pub require_trim_or_art: bool,
    /// Optional minimum bleed allowance in points (e.g. `8.5` pt = 3 mm) when bleed is checked.
    pub min_bleed_pt: Option<f64>,
    /// Optional minimum slug clearance in points when printer marks will be drawn.
    pub min_slug_clearance_pt: Option<f64>,
}

impl Default for BoxValidationOptions {
    fn default() -> Self {
        Self::pdfx4()
    }
}

impl BoxValidationOptions {
    /// Strict PDF/X-4 (ISO 15930-7 §6.2.6) validation profile.
    pub const fn pdfx4() -> Self {
        Self {
            epsilon_pt: 1e-4,
            pdfx_forbid_both_trim_and_art: true,
            require_trim_or_art: true,
            min_bleed_pt: None,
            min_slug_clearance_pt: None,
        }
    }

    /// General ISO 32000-1 box-nesting check allowing both `/TrimBox` and `/ArtBox` to coexist
    /// (so full 5-box `/MediaBox` ⊇ `/CropBox` ⊇ `/BleedBox` ⊇ `/TrimBox` ⊇ `/ArtBox` chains
    /// can be verified cleanly).
    pub const fn full_five_box_chain() -> Self {
        Self {
            epsilon_pt: 1e-4,
            pdfx_forbid_both_trim_and_art: false,
            require_trim_or_art: false,
            min_bleed_pt: None,
            min_slug_clearance_pt: None,
        }
    }
}

/// Specific invariant violated by a page's box hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BoxViolationKind {
    InvalidOrDegenerateRect,
    CropExceedsMedia,
    BleedExceedsCrop,
    TrimExceedsBleed,
    ArtExceedsTrim,
    ArtExceedsBleed,
    PdfXBothTrimAndArtPresent,
    PdfXMissingTrimAndArt,
    InsufficientBleedAllowance,
    InsufficientSlugClearance,
}

/// Detailed box-hierarchy violation record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoxViolation {
    pub kind: BoxViolationKind,
    pub is_error: bool,
    pub message: String,
}

/// Validation report for [`validate_page_box_hierarchy`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BoxValidationReport {
    pub valid: bool,
    pub min_bleed_pt: f64,
    pub min_slug_clearance_pt: f64,
    pub violations: Vec<BoxViolation>,
}

/// Verify the complete prepress page box invariant chain:
/// `/MediaBox` ⊇ `/CropBox` ⊇ `/BleedBox` ⊇ `/TrimBox` ⊇ `/ArtBox`, plus optional PDF/X rules.
pub fn validate_page_box_hierarchy(
    boxes: &PrepressPageBoxes,
    opts: &BoxValidationOptions,
) -> BoxValidationReport {
    let mut violations = Vec::new();
    let eps = opts.epsilon_pt.max(0.0);

    // 1. Verify every present box has finite, normalized, strictly positive dimensions.
    let named_boxes: [(&str, Option<PdfBoxRect>); 5] = [
        ("MediaBox", Some(boxes.media_box)),
        ("CropBox", boxes.crop_box),
        ("BleedBox", boxes.bleed_box),
        ("TrimBox", boxes.trim_box),
        ("ArtBox", boxes.art_box),
    ];
    for (name, maybe_rect) in named_boxes {
        if let Some(rect) = maybe_rect
            && !rect.is_valid_normalized()
        {
            violations.push(BoxViolation {
                kind: BoxViolationKind::InvalidOrDegenerateRect,
                is_error: true,
                message: format!(
                    "/{name} [{:.3}, {:.3}, {:.3}, {:.3}] is non-finite or non-positive",
                    rect.llx, rect.lly, rect.urx, rect.ury
                ),
            });
        }
    }

    // 2. Enforce /MediaBox ⊇ /CropBox ⊇ /BleedBox ⊇ /TrimBox ⊇ /ArtBox
    let media = boxes.media_box;
    if let Some(crop) = boxes.crop_box
        && !media.contains_rect(crop, eps)
    {
        violations.push(BoxViolation {
            kind: BoxViolationKind::CropExceedsMedia,
            is_error: true,
            message: format!(
                "/CropBox {} extends outside /MediaBox {}",
                crop.to_pdf_array(),
                media.to_pdf_array()
            ),
        });
    }

    let eff_crop = boxes.effective_crop_box();
    if let Some(bleed) = boxes.bleed_box
        && !eff_crop.contains_rect(bleed, eps)
    {
        violations.push(BoxViolation {
            kind: BoxViolationKind::BleedExceedsCrop,
            is_error: true,
            message: format!(
                "/BleedBox {} extends outside /CropBox {}",
                bleed.to_pdf_array(),
                eff_crop.to_pdf_array()
            ),
        });
    }

    let eff_bleed = boxes.effective_bleed_box();
    if let Some(trim) = boxes.trim_box
        && !eff_bleed.contains_rect(trim, eps)
    {
        violations.push(BoxViolation {
            kind: BoxViolationKind::TrimExceedsBleed,
            is_error: true,
            message: format!(
                "/TrimBox {} extends outside /BleedBox {}",
                trim.to_pdf_array(),
                eff_bleed.to_pdf_array()
            ),
        });
    }

    if let Some(art) = boxes.art_box {
        if let Some(trim) = boxes.trim_box {
            if !trim.contains_rect(art, eps) {
                violations.push(BoxViolation {
                    kind: BoxViolationKind::ArtExceedsTrim,
                    is_error: true,
                    message: format!(
                        "/ArtBox {} extends outside /TrimBox {}",
                        art.to_pdf_array(),
                        trim.to_pdf_array()
                    ),
                });
            }
        } else if !eff_bleed.contains_rect(art, eps) {
            violations.push(BoxViolation {
                kind: BoxViolationKind::ArtExceedsBleed,
                is_error: true,
                message: format!(
                    "/ArtBox {} extends outside /BleedBox {}",
                    art.to_pdf_array(),
                    eff_bleed.to_pdf_array()
                ),
            });
        }
    }

    // 3. PDF/X-4 §6.2.6 TrimBox / ArtBox rules
    if opts.pdfx_forbid_both_trim_and_art && boxes.trim_box.is_some() && boxes.art_box.is_some() {
        violations.push(BoxViolation {
            kind: BoxViolationKind::PdfXBothTrimAndArtPresent,
            is_error: true,
            message: "PDF/X-4 §6.2.6 forbids specifying both /TrimBox and /ArtBox on the same page"
                .to_string(),
        });
    }
    if opts.require_trim_or_art && boxes.trim_box.is_none() && boxes.art_box.is_none() {
        violations.push(BoxViolation {
            kind: BoxViolationKind::PdfXMissingTrimAndArt,
            is_error: true,
            message: "PDF/X requires at least one of /TrimBox or /ArtBox to be present".to_string(),
        });
    }

    // 4. Bleed & slug margin checks
    let min_bleed = boxes.min_bleed_margin_pt();
    let min_slug = boxes.min_slug_clearance_pt();
    if let Some(req_bleed) = opts.min_bleed_pt
        && min_bleed + eps < req_bleed
    {
        violations.push(BoxViolation {
            kind: BoxViolationKind::InsufficientBleedAllowance,
            is_error: false,
            message: format!(
                "Minimum bleed margin {min_bleed:.2} pt is below required {req_bleed:.2} pt"
            ),
        });
    }
    if let Some(req_slug) = opts.min_slug_clearance_pt
        && min_slug + eps < req_slug
    {
        violations.push(BoxViolation {
            kind: BoxViolationKind::InsufficientSlugClearance,
            is_error: false,
            message: format!(
                "Minimum slug clearance {min_slug:.2} pt is below required {req_slug:.2} pt for marks"
            ),
        });
    }

    let has_error = violations.iter().any(|v| v.is_error);
    BoxValidationReport {
        valid: !has_error,
        min_bleed_pt: min_bleed,
        min_slug_clearance_pt: min_slug,
        violations,
    }
}

// ============================================================================
// 2. Pure-Vector Prepress Printer Marks Generator
// ============================================================================

/// Color space used to paint prepress crop, bleed, and registration marks.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MarksColorMode {
    /// True 4-plate + all-spot PDF `/Separation /All /DeviceCMYK` color space (`/CS_All CS 1 SCN`).
    #[default]
    SeparationAll,
    /// Fallback 4-plate `DeviceCMYK` registration (`1 1 1 1 K` / `1 1 1 1 k`).
    DeviceCmykRegistration,
    /// Named custom spot resource (without leading `/`).
    CustomSpotResource(String),
}

/// Visual style of corner trim/crop marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CropMarkStyle {
    /// Standard Western single-line corner crop ticks.
    #[default]
    StandardSingle,
    /// Japanese/Korean `Tombo` double-line corner marks (trim + bleed offset) + edge center marks.
    JapaneseTombo,
}

/// Calibration density bar style painted in the slug area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ColorBarStyle {
    /// Full 11-step (0%, 10%, ..., 100%) CMYK tint ramps + 11-step RGB/neutral grayscale ramp
    /// + 2-ink RGB overprint patches + 3-ink CMY neutral gray balance patch.
    #[default]
    ElevenStepCmykAndRgbGray,
    /// Compact 5-step (20%, 40%, 60%, 80%, 100%) CMYK density patches.
    CompactCmyk5Step,
}

/// Job-ticket metadata printed in the bottom/top slug strip (100% deterministic, zero `std::time`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlugMetadata {
    pub job_name: String,
    pub date_iso: String,
    pub page_number: usize,
    pub total_pages: usize,
    pub plate_names: Vec<String>,
    pub output_condition: String,
    pub scale_label: String,
}

impl Default for SlugMetadata {
    fn default() -> Self {
        Self {
            job_name: "hwp2x-print-job".to_string(),
            date_iso: "2026-01-01T00:00:00Z".to_string(),
            page_number: 1,
            total_pages: 1,
            plate_names: vec![
                "Cyan".to_string(),
                "Magenta".to_string(),
                "Yellow".to_string(),
                "Black".to_string(),
            ],
            output_condition: "FOGRA39".to_string(),
            scale_label: "100%".to_string(),
        }
    }
}

/// Complete configuration for generating pure-vector prepress printer marks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrinterMarksConfig {
    pub color_mode: MarksColorMode,
    /// PDF resource name for `/Separation /All` when `color_mode == SeparationAll` (default `"CS_All"`).
    pub separation_all_resource_name: String,
    /// PDF font resource name for slug text (default `"F_Slug"`).
    pub slug_font_resource_name: String,
    pub crop_marks: bool,
    pub crop_style: CropMarkStyle,
    pub bleed_marks: bool,
    pub registration_marks: bool,
    pub color_bars: bool,
    pub color_bar_style: ColorBarStyle,
    pub slug_strip: bool,
    pub slug_metadata: SlugMetadata,
    /// Hairline stroke width for crop/bleed/registration marks (default `0.25` pt).
    pub line_width_pt: f64,
    /// Length of each crop/bleed tick line (default `14.0` pt).
    pub mark_length_pt: f64,
    /// Safety offset gap outside `/TrimBox` before crop ticks begin (default `6.0` pt).
    pub mark_offset_pt: f64,
    /// Outer radius of each bullseye registration target (default `5.0` pt).
    pub bullseye_radius_pt: f64,
    /// Width/height of each color bar swatch cell in points (default `9.0` pt).
    pub color_bar_patch_pt: f64,
    /// Font size for slug metadata strip in points (default `6.0` pt).
    pub slug_font_size_pt: f64,
    /// Wrap the entire marks stream in `/Artifact << /Type /Pagination /Subtype /PrinterMark >> BDC ... EMC`
    /// for full PDF/UA-1 accessibility compliance.
    pub wrap_as_pdfua_artifact: bool,
}

impl Default for PrinterMarksConfig {
    fn default() -> Self {
        Self {
            color_mode: MarksColorMode::SeparationAll,
            separation_all_resource_name: "CS_All".to_string(),
            slug_font_resource_name: "F_Slug".to_string(),
            crop_marks: true,
            crop_style: CropMarkStyle::StandardSingle,
            bleed_marks: true,
            registration_marks: true,
            color_bars: true,
            color_bar_style: ColorBarStyle::ElevenStepCmykAndRgbGray,
            slug_strip: true,
            slug_metadata: SlugMetadata::default(),
            line_width_pt: 0.25,
            mark_length_pt: 14.0,
            mark_offset_pt: 6.0,
            bullseye_radius_pt: 5.0,
            color_bar_patch_pt: 9.0,
            slug_font_size_pt: 6.0,
            wrap_as_pdfua_artifact: true,
        }
    }
}

/// Geometric audit summary of all generated printer marks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrinterMarksGeometrySummary {
    pub crop_mark_segments: usize,
    pub bleed_mark_segments: usize,
    pub registration_bullseyes: usize,
    pub color_bar_patches: usize,
    pub slug_text_runs: usize,
    pub marks_bbox: Option<PdfBoxRect>,
    /// True if any drawn mark bounding box entered the interior of `/TrimBox`.
    pub intrudes_trim_box: bool,
    /// True if any drawn mark extended outside `/MediaBox`.
    pub exceeds_media_box: bool,
}

/// Emitted pure-vector printer marks stream and geometric audit metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrinterMarksOutput {
    /// Raw PDF content stream operators (can be prepended/appended to a page content stream).
    pub content_stream: Vec<u8>,
    /// True if the stream references `/CS_All` (`Separation /All`).
    pub uses_separation_all: bool,
    /// True if the stream references `/F_Slug` font resource.
    pub uses_slug_font: bool,
    /// True if wrapped in `/Artifact << /Type /Pagination /Subtype /PrinterMark >> BDC ... EMC`.
    pub wrapped_in_artifact: bool,
    /// Geometric audit metrics.
    pub geometry: PrinterMarksGeometrySummary,
}

/// Emit the canonical `/Separation /All /DeviceCMYK` color space object used by registration marks.
pub fn emit_registration_all_color_space(
    writer: &mut PdfObjectWriter,
    resource_name: impl Into<String>,
) -> CompiledColorSpace {
    let spec = SpotColorSpec::registration_all();
    compile_separation_color_space(
        writer,
        resource_name,
        &spec,
        AlternateColorSpace::DeviceCmyk,
        false,
    )
}

/// Emit a standard built-in `/Font` Type1 Helvetica indirect object for prepress slug labels.
pub fn emit_slug_helvetica_font(writer: &mut PdfObjectWriter) -> u32 {
    writer.alloc(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    )
}

/// Generate a complete pure-vector prepress printer marks PDF content stream for `boxes` and `config`.
pub fn generate_printer_marks_stream(
    boxes: &PrepressPageBoxes,
    config: &PrinterMarksConfig,
) -> PrinterMarksOutput {
    let media = boxes.media_box;
    let bleed = boxes.effective_bleed_box();
    let trim = boxes.effective_trim_box();
    let lw = config.line_width_pt.clamp(0.1, 2.0);
    let offset = config.mark_offset_pt.max(1.0);
    let len = config.mark_length_pt.max(4.0);

    let mut s = String::with_capacity(8192);
    let mut tracker = MarkBBoxTracker::new(trim, media);
    let mut crop_segments = 0usize;
    let mut bleed_segments = 0usize;
    let mut bullseyes = 0usize;
    let mut color_patches = 0usize;
    let mut slug_runs = 0usize;

    if config.wrap_as_pdfua_artifact {
        s.push_str("/Artifact << /Type /Pagination /Subtype /PrinterMark >> BDC\n");
    }
    s.push_str("q\n");
    write_f3(&mut s, lw);
    s.push_str(" w 0 J 0 j\n");

    // Set active stroke & fill color to Registration (/Separation /All or 1 1 1 1 K/k).
    let uses_sep_all = matches!(config.color_mode, MarksColorMode::SeparationAll);
    write_marks_stroke_color(&mut s, config);
    write_marks_fill_color(&mut s, config);

    // 1. Trim / Crop Corner Marks (+ optional Japanese Tombo double lines)
    if config.crop_marks {
        crop_segments += emit_crop_marks(
            &mut s,
            trim,
            bleed,
            media,
            offset,
            len,
            config.crop_style,
            &mut tracker,
        );
    }

    // 2. Bleed Corner Marks (dashed/offset ticks aligned to /BleedBox)
    if config.bleed_marks {
        s.push_str("q [2 1.5] 0 d\n");
        bleed_segments +=
            emit_bleed_marks(&mut s, bleed, media, offset * 0.5, len * 0.75, &mut tracker);
        s.push_str("Q\n");
    }

    // 3. 4-Edge /Separation /All Registration Bullseye Targets
    if config.registration_marks {
        bullseyes += emit_registration_bullseyes(
            &mut s,
            trim,
            bleed,
            media,
            config.bullseye_radius_pt.clamp(2.5, 10.0),
            &mut tracker,
        );
    }

    // 4. 11-Step CMYK + RGB Grayscale Density Calibration Color Bars
    if config.color_bars {
        s.push_str("q\n");
        color_patches += emit_density_color_bars(&mut s, bleed, media, config, &mut tracker);
        s.push_str("Q\n");
    }

    // 5. Slug-Area Job / Date / Plate Metadata Strip
    let mut uses_slug_font = false;
    if config.slug_strip {
        s.push_str("q\n");
        write_marks_fill_color(&mut s, config);
        let count = emit_slug_metadata_strip(&mut s, trim, bleed, media, config, &mut tracker);
        slug_runs += count;
        uses_slug_font = count > 0;
        s.push_str("Q\n");
    }

    s.push_str("Q\n");
    if config.wrap_as_pdfua_artifact {
        s.push_str("EMC\n");
    }

    PrinterMarksOutput {
        content_stream: s.into_bytes(),
        uses_separation_all: uses_sep_all,
        uses_slug_font,
        wrapped_in_artifact: config.wrap_as_pdfua_artifact,
        geometry: PrinterMarksGeometrySummary {
            crop_mark_segments: crop_segments,
            bleed_mark_segments: bleed_segments,
            registration_bullseyes: bullseyes,
            color_bar_patches: color_patches,
            slug_text_runs: slug_runs,
            marks_bbox: tracker.bbox,
            intrudes_trim_box: tracker.intrudes_trim,
            exceeds_media_box: tracker.exceeds_media,
        },
    }
}

struct MarkBBoxTracker {
    trim: PdfBoxRect,
    media: PdfBoxRect,
    bbox: Option<PdfBoxRect>,
    intrudes_trim: bool,
    exceeds_media: bool,
}

impl MarkBBoxTracker {
    const fn new(trim: PdfBoxRect, media: PdfBoxRect) -> Self {
        Self {
            trim,
            media,
            bbox: None,
            intrudes_trim: false,
            exceeds_media: false,
        }
    }

    fn record_rect(&mut self, r: PdfBoxRect) {
        let n = r.normalized();
        self.bbox = Some(match self.bbox {
            None => n,
            Some(cur) => PdfBoxRect::new(
                cur.llx.min(n.llx),
                cur.lly.min(n.lly),
                cur.urx.max(n.urx),
                cur.ury.max(n.ury),
            ),
        });
        if n.overlaps_interior(self.trim, 0.01) {
            self.intrudes_trim = true;
        }
        if !self.media.contains_rect(n, 0.05) {
            self.exceeds_media = true;
        }
    }

    fn record_segment(&mut self, x0: f64, y0: f64, x1: f64, y1: f64) {
        self.record_rect(PdfBoxRect::new(x0, y0, x1, y1));
    }
}

fn write_marks_stroke_color(out: &mut String, config: &PrinterMarksConfig) {
    match &config.color_mode {
        MarksColorMode::SeparationAll => {
            let _ = writeln!(
                out,
                "/{} CS 1 SCN",
                pdf_escape_name(&config.separation_all_resource_name)
            );
        }
        MarksColorMode::DeviceCmykRegistration => {
            out.push_str("1 1 1 1 K\n");
        }
        MarksColorMode::CustomSpotResource(name) => {
            let _ = writeln!(out, "/{} CS 1 SCN", pdf_escape_name(name));
        }
    }
}

fn write_marks_fill_color(out: &mut String, config: &PrinterMarksConfig) {
    match &config.color_mode {
        MarksColorMode::SeparationAll => {
            let _ = writeln!(
                out,
                "/{} cs 1 scn",
                pdf_escape_name(&config.separation_all_resource_name)
            );
        }
        MarksColorMode::DeviceCmykRegistration => {
            out.push_str("1 1 1 1 k\n");
        }
        MarksColorMode::CustomSpotResource(name) => {
            let _ = writeln!(out, "/{} cs 1 scn", pdf_escape_name(name));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_crop_marks(
    out: &mut String,
    trim: PdfBoxRect,
    bleed: PdfBoxRect,
    media: PdfBoxRect,
    offset: f64,
    len: f64,
    style: CropMarkStyle,
    tracker: &mut MarkBBoxTracker,
) -> usize {
    let mut segs = 0usize;
    let corners = [
        (trim.llx, trim.lly, -1.0_f64, -1.0_f64),
        (trim.urx, trim.lly, 1.0_f64, -1.0_f64),
        (trim.llx, trim.ury, -1.0_f64, 1.0_f64),
        (trim.urx, trim.ury, 1.0_f64, 1.0_f64),
    ];

    for (cx, cy, sx, sy) in corners {
        // Horizontal trim line extending outward from corner
        let hx0 = cx + sx * offset;
        let hx1 = (cx + sx * (offset + len)).clamp(media.llx + 0.5, media.urx - 0.5);
        if (hx1 - hx0).abs() > 0.5 {
            write_line_seg(out, hx0, cy, hx1, cy);
            tracker.record_segment(hx0, cy, hx1, cy);
            segs += 1;
        }
        // Vertical trim line extending outward from corner
        let vy0 = cy + sy * offset;
        let vy1 = (cy + sy * (offset + len)).clamp(media.lly + 0.5, media.ury - 0.5);
        if (vy1 - vy0).abs() > 0.5 {
            write_line_seg(out, cx, vy0, cx, vy1);
            tracker.record_segment(cx, vy0, cx, vy1);
            segs += 1;
        }

        // Japanese/Korean Tombo double-line corner ticks aligned with bleed offset
        if style == CropMarkStyle::JapaneseTombo {
            let bx = if sx < 0.0 { bleed.llx } else { bleed.urx };
            let by = if sy < 0.0 { bleed.lly } else { bleed.ury };
            let thx0 = cx + sx * offset;
            let thx1 = (cx + sx * (offset + len)).clamp(media.llx + 0.5, media.urx - 0.5);
            if (thx1 - thx0).abs() > 0.5 && (by - cy).abs() > 0.5 {
                write_line_seg(out, thx0, by, thx1, by);
                tracker.record_segment(thx0, by, thx1, by);
                segs += 1;
            }
            let tvy0 = cy + sy * offset;
            let tvy1 = (cy + sy * (offset + len)).clamp(media.lly + 0.5, media.ury - 0.5);
            if (tvy1 - tvy0).abs() > 0.5 && (bx - cx).abs() > 0.5 {
                write_line_seg(out, bx, tvy0, bx, tvy1);
                tracker.record_segment(bx, tvy0, bx, tvy1);
                segs += 1;
            }
        }
    }

    // Center edge Tombo ticks if JapaneseTombo selected
    if style == CropMarkStyle::JapaneseTombo {
        let (mid_x, mid_y) = trim.center();
        let top_y0 = (bleed.ury + 2.0).min(media.ury - 1.0);
        let top_y1 = (top_y0 + len * 0.6).min(media.ury - 0.5);
        if top_y1 - top_y0 > 1.0 {
            write_line_seg(out, mid_x, top_y0, mid_x, top_y1);
            tracker.record_segment(mid_x, top_y0, mid_x, top_y1);
            segs += 1;
        }
        let bot_y0 = (bleed.lly - 2.0).max(media.lly + 1.0);
        let bot_y1 = (bot_y0 - len * 0.6).max(media.lly + 0.5);
        if bot_y0 - bot_y1 > 1.0 {
            write_line_seg(out, mid_x, bot_y0, mid_x, bot_y1);
            tracker.record_segment(mid_x, bot_y0, mid_x, bot_y1);
            segs += 1;
        }
        let left_x0 = (bleed.llx - 2.0).max(media.llx + 1.0);
        let left_x1 = (left_x0 - len * 0.6).max(media.llx + 0.5);
        if left_x0 - left_x1 > 1.0 {
            write_line_seg(out, left_x0, mid_y, left_x1, mid_y);
            tracker.record_segment(left_x0, mid_y, left_x1, mid_y);
            segs += 1;
        }
        let right_x0 = (bleed.urx + 2.0).min(media.urx - 1.0);
        let right_x1 = (right_x0 + len * 0.6).min(media.urx - 0.5);
        if right_x1 - right_x0 > 1.0 {
            write_line_seg(out, right_x0, mid_y, right_x1, mid_y);
            tracker.record_segment(right_x0, mid_y, right_x1, mid_y);
            segs += 1;
        }
    }

    if segs > 0 {
        out.push_str("S\n");
    }
    segs
}

fn emit_bleed_marks(
    out: &mut String,
    bleed: PdfBoxRect,
    media: PdfBoxRect,
    offset: f64,
    len: f64,
    tracker: &mut MarkBBoxTracker,
) -> usize {
    let mut segs = 0usize;
    let corners = [
        (bleed.llx, bleed.lly, -1.0_f64, -1.0_f64),
        (bleed.urx, bleed.lly, 1.0_f64, -1.0_f64),
        (bleed.llx, bleed.ury, -1.0_f64, 1.0_f64),
        (bleed.urx, bleed.ury, 1.0_f64, 1.0_f64),
    ];
    for (bx, by, sx, sy) in corners {
        let hx0 = bx + sx * offset;
        let hx1 = (bx + sx * (offset + len)).clamp(media.llx + 0.5, media.urx - 0.5);
        if (hx1 - hx0).abs() > 0.5 {
            write_line_seg(out, hx0, by, hx1, by);
            tracker.record_segment(hx0, by, hx1, by);
            segs += 1;
        }
        let vy0 = by + sy * offset;
        let vy1 = (by + sy * (offset + len)).clamp(media.lly + 0.5, media.ury - 0.5);
        if (vy1 - vy0).abs() > 0.5 {
            write_line_seg(out, bx, vy0, bx, vy1);
            tracker.record_segment(bx, vy0, bx, vy1);
            segs += 1;
        }
    }
    if segs > 0 {
        out.push_str("S\n");
    }
    segs
}

/// Emit 4-edge `/Separation /All` bullseye registration targets centered on each edge of `/TrimBox`,
/// placed strictly inside the outer slug area between `/BleedBox` and `/MediaBox`.
fn emit_registration_bullseyes(
    out: &mut String,
    trim: PdfBoxRect,
    bleed: PdfBoxRect,
    media: PdfBoxRect,
    radius: f64,
    tracker: &mut MarkBBoxTracker,
) -> usize {
    let (mid_x, mid_y) = trim.center();
    let cross_arm = radius * 1.45;
    let candidates = [
        // Top center slug
        (mid_x, (bleed.ury + media.ury) * 0.5),
        // Bottom center slug
        (mid_x, (media.lly + bleed.lly) * 0.5),
        // Left center slug
        ((media.llx + bleed.llx) * 0.5, mid_y),
        // Right center slug
        ((bleed.urx + media.urx) * 0.5, mid_y),
    ];

    let mut count = 0usize;
    for (cx, cy) in candidates {
        let target_bbox = PdfBoxRect::new(
            cx - cross_arm,
            cy - cross_arm,
            cx + cross_arm,
            cy + cross_arm,
        );
        if !media.contains_rect(target_bbox, 0.05) || target_bbox.overlaps_interior(trim, 0.01) {
            continue;
        }
        emit_single_bullseye(out, cx, cy, radius, cross_arm);
        tracker.record_rect(target_bbox);
        count += 1;
    }
    count
}

fn emit_single_bullseye(out: &mut String, cx: f64, cy: f64, r: f64, cross_arm: f64) {
    // 1. Outer circle ring (stroked)
    write_bezier_circle_path(out, cx, cy, r);
    out.push_str("S\n");

    // 2. Inner circle (filled solid in Registration /All)
    let r_inner = r * 0.42;
    write_bezier_circle_path(out, cx, cy, r_inner);
    out.push_str("f\n");

    // 3. Outer crosshair arms extending beyond ring
    write_line_seg(out, cx - cross_arm, cy, cx + cross_arm, cy);
    write_line_seg(out, cx, cy - cross_arm, cx, cy + cross_arm);
    out.push_str("S\n");

    // 4. Knocked-out inner white crosshair inside the filled bullseye center for sharp optical loupe alignment
    out.push_str("q 0 0 0 0 K 0.3 w\n");
    write_line_seg(out, cx - r_inner * 0.9, cy, cx + r_inner * 0.9, cy);
    write_line_seg(out, cx, cy - r_inner * 0.9, cx, cy + r_inner * 0.9);
    out.push_str("S Q\n");
}

/// Emit 11-step (0%..=100% in 10% increments) CMYK + RGB grayscale density color bars in the top
/// and/or right slug margin, plus 2-ink RGB overprints and 3-ink neutral gray balance control swatches.
fn emit_density_color_bars(
    out: &mut String,
    bleed: PdfBoxRect,
    media: PdfBoxRect,
    config: &PrinterMarksConfig,
    tracker: &mut MarkBBoxTracker,
) -> usize {
    let top_slug = media.ury - bleed.ury;
    let patch_h = config.color_bar_patch_pt.min((top_slug - 4.0).max(0.0));
    if patch_h < 3.0 {
        return 0;
    }

    // Build patch sequence: (is_rgb, [a, b, c, d])
    let mut patches: Vec<(bool, [f64; 4])> = Vec::with_capacity(64);
    match config.color_bar_style {
        ColorBarStyle::ElevenStepCmykAndRgbGray => {
            // 11-step Cyan ramp (0%, 10%, ..., 100%)
            for step in 0..=10 {
                let t = f64::from(step) * 0.1;
                patches.push((false, [t, 0.0, 0.0, 0.0]));
            }
            // 11-step Magenta ramp
            for step in 0..=10 {
                let t = f64::from(step) * 0.1;
                patches.push((false, [0.0, t, 0.0, 0.0]));
            }
            // 11-step Yellow ramp
            for step in 0..=10 {
                let t = f64::from(step) * 0.1;
                patches.push((false, [0.0, 0.0, t, 0.0]));
            }
            // 11-step Black (K) density ramp
            for step in 0..=10 {
                let t = f64::from(step) * 0.1;
                patches.push((false, [0.0, 0.0, 0.0, t]));
            }
            // 11-step Neutral Grayscale ramp (0%..=100% reflectance -> DeviceGray/RGB neutral)
            for step in 0..=10 {
                let g = 1.0 - f64::from(step) * 0.1;
                patches.push((true, [g, g, g, 0.0]));
            }
            // 2-ink CMYK overprint primaries (Red=M+Y, Green=C+Y, Blue=C+M) + 3-ink CMY Gray Balance
            patches.push((false, [0.0, 1.0, 1.0, 0.0])); // Overprint Red
            patches.push((false, [1.0, 0.0, 1.0, 0.0])); // Overprint Green
            patches.push((false, [1.0, 1.0, 0.0, 0.0])); // Overprint Blue
            patches.push((false, [0.50, 0.40, 0.40, 0.0])); // ISO 12647 50% 3-ink Gray Balance
            patches.push((false, [0.75, 0.66, 0.66, 0.0])); // ISO 12647 75% 3-ink Gray Balance
        }
        ColorBarStyle::CompactCmyk5Step => {
            for &t in &[0.2, 0.4, 0.6, 0.8, 1.0] {
                patches.push((false, [t, 0.0, 0.0, 0.0]));
                patches.push((false, [0.0, t, 0.0, 0.0]));
                patches.push((false, [0.0, 0.0, t, 0.0]));
                patches.push((false, [0.0, 0.0, 0.0, t]));
            }
        }
    }

    // Reserve central region of top slug for top bullseye registration target.
    // Split patches across top-left and top-right segments if needed so zero overlap with bullseye!
    let y0 = bleed.ury + (top_slug - patch_h) * 0.5;
    let total_avail_w = (bleed.width() - 28.0).max(0.0);
    if total_avail_w < 20.0 {
        return 0;
    }
    let patch_w = (total_avail_w / patches.len() as f64)
        .min(config.color_bar_patch_pt)
        .max(2.5);
    let max_per_side = ((bleed.width() * 0.5 - 16.0) / patch_w).floor().max(0.0) as usize;
    let left_count = (patches.len() / 2).min(max_per_side);
    let right_count = (patches.len() - left_count).min(max_per_side);

    out.push_str("0.2 w 0 0 0 1 K\n");
    let mut emitted = 0usize;

    // Left bank starting at bleed.llx + 2.0
    for (idx, &(is_rgb, vals)) in patches.iter().take(left_count).enumerate() {
        let x = bleed.llx + 2.0 + idx as f64 * patch_w;
        write_color_bar_patch(out, x, y0, patch_w, patch_h, is_rgb, vals);
        tracker.record_rect(PdfBoxRect::new(x, y0, x + patch_w, y0 + patch_h));
        emitted += 1;
    }

    // Right bank ending at bleed.urx - 2.0
    let right_start_x = bleed.urx - 2.0 - right_count as f64 * patch_w;
    for (idx, &(is_rgb, vals)) in patches
        .iter()
        .skip(left_count)
        .take(right_count)
        .enumerate()
    {
        let x = right_start_x + idx as f64 * patch_w;
        write_color_bar_patch(out, x, y0, patch_w, patch_h, is_rgb, vals);
        tracker.record_rect(PdfBoxRect::new(x, y0, x + patch_w, y0 + patch_h));
        emitted += 1;
    }

    emitted
}

fn write_color_bar_patch(
    out: &mut String,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    is_rgb_gray: bool,
    vals: [f64; 4],
) {
    if is_rgb_gray {
        write_f3(out, vals[0]);
        out.push(' ');
        write_f3(out, vals[1]);
        out.push(' ');
        write_f3(out, vals[2]);
        out.push_str(" rg ");
    } else {
        write_f3(out, vals[0]);
        out.push(' ');
        write_f3(out, vals[1]);
        out.push(' ');
        write_f3(out, vals[2]);
        out.push(' ');
        write_f3(out, vals[3]);
        out.push_str(" k ");
    }
    write_f2(out, x);
    out.push(' ');
    write_f2(out, y);
    out.push(' ');
    write_f2(out, w);
    out.push(' ');
    write_f2(out, h);
    out.push_str(" re B\n");
}

/// Emit the bottom slug-area job/date/plate/profile metadata strip strictly outside `/BleedBox`.
fn emit_slug_metadata_strip(
    out: &mut String,
    trim: PdfBoxRect,
    bleed: PdfBoxRect,
    media: PdfBoxRect,
    config: &PrinterMarksConfig,
    tracker: &mut MarkBBoxTracker,
) -> usize {
    let bottom_slug = bleed.lly - media.lly;
    let font_sz = config.slug_font_size_pt.clamp(4.0, 9.0);
    if bottom_slug < font_sz + 3.0 {
        return 0;
    }

    let meta = &config.slug_metadata;
    let baseline_y = media.lly + (bottom_slug - font_sz) * 0.5;
    let left_x = bleed.llx + 2.0;

    let left_text = format!(
        "JOB: {} | PAGE {}/{} | {} | {} | SCALE {}",
        meta.job_name,
        meta.page_number,
        meta.total_pages,
        meta.date_iso,
        meta.output_condition,
        meta.scale_label,
    );
    let plates_label = if meta.plate_names.is_empty() {
        "PLATES: CMYK".to_string()
    } else {
        format!("PLATES: {}", meta.plate_names.join(", "))
    };

    let font_res = pdf_escape_name(&config.slug_font_resource_name);
    let mut runs = 0usize;

    // Left slug text run (left of bottom center bullseye)
    out.push_str("BT /");
    out.push_str(&font_res);
    out.push(' ');
    write_f2(out, font_sz);
    out.push_str(" Tf 1 0 0 1 ");
    write_f2(out, left_x);
    out.push(' ');
    write_f2(out, baseline_y);
    out.push_str(" Tm ");
    out.push_str(&pdf_escape_literal(&left_text));
    out.push_str(" Tj ET\n");
    let left_est_w = (left_text.len() as f64 * font_sz * 0.52).min(trim.width() * 0.45);
    tracker.record_rect(PdfBoxRect::new(
        left_x,
        baseline_y,
        left_x + left_est_w,
        baseline_y + font_sz,
    ));
    runs += 1;

    // Right slug plate list (right of bottom center bullseye)
    let right_x = (trim.center().0 + 18.0).min(bleed.urx - 24.0);
    if right_x < bleed.urx - 16.0 {
        out.push_str("BT /");
        out.push_str(&font_res);
        out.push(' ');
        write_f2(out, font_sz);
        out.push_str(" Tf 1 0 0 1 ");
        write_f2(out, right_x);
        out.push(' ');
        write_f2(out, baseline_y);
        out.push_str(" Tm ");
        out.push_str(&pdf_escape_literal(&plates_label));
        out.push_str(" Tj ET\n");
        let right_est_w = (plates_label.len() as f64 * font_sz * 0.52).min(bleed.urx - right_x);
        tracker.record_rect(PdfBoxRect::new(
            right_x,
            baseline_y,
            right_x + right_est_w,
            baseline_y + font_sz,
        ));
        runs += 1;
    }

    runs
}

fn write_line_seg(out: &mut String, x0: f64, y0: f64, x1: f64, y1: f64) {
    write_f2(out, x0);
    out.push(' ');
    write_f2(out, y0);
    out.push_str(" m ");
    write_f2(out, x1);
    out.push(' ');
    write_f2(out, y1);
    out.push_str(" l\n");
}

/// Emit a closed 4-segment cubic Bézier circle path centered at `(cx, cy)` with radius `r`.
fn write_bezier_circle_path(out: &mut String, cx: f64, cy: f64, r: f64) {
    let k = r * BEZIER_CIRCLE_KAPPA;
    // Start at right-most point (cx + r, cy)
    write_f2(out, cx + r);
    out.push(' ');
    write_f2(out, cy);
    out.push_str(" m\n");
    // Q1 -> top (cx, cy + r)
    write_bezier_curve(out, cx + r, cy + k, cx + k, cy + r, cx, cy + r);
    // Q2 -> left (cx - r, cy)
    write_bezier_curve(out, cx - k, cy + r, cx - r, cy + k, cx - r, cy);
    // Q3 -> bottom (cx, cy - r)
    write_bezier_curve(out, cx - r, cy - k, cx - k, cy - r, cx, cy - r);
    // Q4 -> right (cx + r, cy)
    write_bezier_curve(out, cx + k, cy - r, cx + r, cy - k, cx + r, cy);
    out.push_str("h ");
}

fn write_bezier_curve(out: &mut String, x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64) {
    write_f2(out, x1);
    out.push(' ');
    write_f2(out, y1);
    out.push(' ');
    write_f2(out, x2);
    out.push(' ');
    write_f2(out, y2);
    out.push(' ');
    write_f2(out, x3);
    out.push(' ');
    write_f2(out, y3);
    out.push_str(" c\n");
}
