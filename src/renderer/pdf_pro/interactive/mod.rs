//! Interactive PDF 1.7 / 2.0 Features Engine (Wave 19).
//!
//! Pure-Rust, 100% deterministic, zero-`unsafe`, `wasm32`-safe interactive PDF compiler and
//! round-trip inspector implementing ISO 32000-1 (PDF 1.7) and ISO 32000-2 (PDF 2.0):
//!
//! - [`outlines_bookmarks`]: Hierarchical `/Outlines` bookmark tree compiler & `Document`
//!   heading/TOC auto-extractor with doubly-linked `/First`/`/Last`/`/Prev`/`/Next`/`/Parent`,
//!   exact signed open/collapsed `/Count` math, UTF-16BE BOM Korean/CJK titles, `/C` RGB colors,
//!   `/F` bold/italic flags, and balanced `/Names /Dests` name trees.
//! - [`links_actions`]: Complete PDF Actions & Link Annotations engine (`/GoTo`, RFC 3986
//!   sanitized `/URI`, `/GoToR`, `/Named`, safety-blocked `/Launch` validator, `/Next` chaining),
//!   wrapped-line multi-rect `/QuadPoints` hit regions, and bidirectional footnote ↔ back-reference
//!   link pairs.
//! - [`ocg_layers`]: Optional Content Groups (`/OCProperties`, `/OCG`, `/OCMD`, `/VE` boolean
//!   visibility expressions), preset semantic layers (`PrintOnly`, `ScreenOnly`, `Watermark`,
//!   `Annotations`, `Redactions`, `DraftGrid`, `KoreanTranslation`, `EnglishTranslation`),
//!   `/D` default configuration (`/ON`, `/OFF`, `/Order`, `/RBGroups`, `/Locked`, `/AS`),
//!   `/Usage` (`/Print`, `/View`, `/Export`, `/Language`, `/Zoom`), and `/OC /ocN BDC ... EMC`
//!   content stream wrappers.
//! - [`attachments_labels`]: Balanced `/Names /EmbeddedFiles` name-tree builder with PDF 2.0 /
//!   PDF/A-3 `/AFRelationship` (`/Source`, `/Data`, `/Alternative`, `/Supplement`), FlateDecode
//!   compression, MD5 `/CheckSum` & `/Size` `/Params`, `/PageLabels` balanced number-tree builder
//!   (roman / decimal / alpha / prefix), `/ViewerPreferences` (`Duplex`, `Direction /R2L`,
//!   `DisplayDocTitle`, `NonFullScreenPageMode`), and `/Trans` slide transitions.

pub mod attachments_labels;
pub mod links_actions;
pub mod ocg_layers;
pub mod outlines_bookmarks;

#[cfg(test)]
mod tests;

pub use attachments_labels::{
    AttachmentRelationship, DEFAULT_INTERACTIVE_DATE, DuplexMode, EmbeddedAttachment,
    EmbeddedFileEmission, EmbeddedFileRegistry, NonFullScreenPageMode, PageBoundaryBox,
    PageLabelRange, PageLabelStyle, PageLabelTree, PageTransition, ParsedEmbeddedAttachment,
    PrintScaling, ReadingDirection, TransitionDimension, TransitionDirection, TransitionMotion,
    TransitionStyle, ViewerPreferences, detect_mime_type, format_alpha_label, format_roman_numeral,
    parse_embedded_files_from_pdf, parse_page_labels_from_pdf, parse_transition_from_dict,
    parse_viewer_preferences_from_pdf,
};
pub use links_actions::{
    ActionSecurityPolicy, ActionValidationReport, FootnoteLinkBuilder, FootnoteLinkPair,
    LaunchPolicy, LaunchSpec, LinkAnnotation, LinkBorderStyle, LinkBorderType, LinkCollection,
    LinkEmission, LinkHighlightMode, LinkQuadBuilder, NamedAction, ParsedLinkAnnotation, PdfAction,
    RemoteDestination, SanitizedUri, extract_links_and_footnotes_from_document,
    parse_links_from_pdf, sanitize_uri, validate_action, validate_launch_spec,
};
pub use ocg_layers::{
    OcgAlternateConfig, OcgBaseState, OcgContentBuilder, OcgCreatorInfo, OcgEmission, OcgIntent,
    OcgLanguageUsage, OcgLayer, OcgListMode, OcgOrderItem, OcgPrintSubtype, OcgPrintUsage,
    OcgRadioGroup, OcgRegistry, OcgUsage, OcgUsageState, OcgZoomRange, OcmdPolicy, OcmdSpec,
    OcmdVisibilityExpr, PageContentLayerWrap, PageContentOverlay, ParsedOcProperties,
    ParsedOcgLayer, StandardLayerKind, parse_oc_properties_from_pdf, verify_ocg_bdc_balance,
    wrap_content_stream_ocg, wrap_content_stream_ocg_bytes,
};
pub use outlines_bookmarks::{
    HeadingLevelStyle, HeadingPageMap, NameTreeVerification, NamedDestEmission, NamedDestRegistry,
    OutlineAction, OutlineEmission, OutlineExtractConfig, OutlineNode, OutlineStyleFlags,
    OutlineTree, OutlineValidationIssue, ParsedOutlineNode, ParsedOutlineTree,
    collect_named_dests_from_pdf, extract_outlines_from_document, lookup_named_dest,
    parse_outlines_from_pdf, verify_catalog_name_tree,
};

use crate::error::{Hwp2xError, Result};
use crate::model::{Document, VerticalTextMode};
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::advanced::{collect_page_object_ids, populate_writer_from_doc};
use crate::renderer::pdf_pro::{
    PdfObjectWriter, build_stream_object, pdf_hex_string, pdf_text_string, serialize_pdf_obj,
    zlib_compress,
};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

/// Default fanout / leaf entry limit for balanced PDF name trees and number trees.
pub const DEFAULT_TREE_LEAF_LIMIT: usize = 16;

/// Default A4 page height in PDF points (`297mm = 841.89pt`) for coordinate helpers.
pub const DEFAULT_A4_HEIGHT_PT: f64 = 841.89;

/// Normalized PDF rectangle `[llx, lly, urx, ury]` in PDF user-space points (bottom-left origin).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PdfRect {
    pub llx: f64,
    pub lly: f64,
    pub urx: f64,
    pub ury: f64,
}

impl PdfRect {
    /// Construct a normalized PDF rectangle ensuring `llx <= urx` and `lly <= ury`.
    pub fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        let (llx, urx) = if x1 <= x2 { (x1, x2) } else { (x2, x1) };
        let (lly, ury) = if y1 <= y2 { (y1, y2) } else { (y2, y1) };
        Self {
            llx: sanitize_coord(llx),
            lly: sanitize_coord(lly),
            urx: sanitize_coord(urx),
            ury: sanitize_coord(ury),
        }
    }

    /// Construct from a raw `[llx, lly, urx, ury]` array.
    pub fn from_array(arr: [f64; 4]) -> Self {
        Self::new(arr[0], arr[1], arr[2], arr[3])
    }

    /// Convert a top-left origin rectangle `(x, y, width, height)` in PDF points into a
    /// bottom-left PDF user-space rectangle for a page of height `page_height_pt`.
    pub fn from_top_left_pt(x: f64, y: f64, width: f64, height: f64, page_height_pt: f64) -> Self {
        let ury = page_height_pt - y;
        let lly = ury - height.abs();
        Self::new(x, lly, x + width.abs(), ury)
    }

    /// Convert a top-left origin CSS-pixel rectangle (`96 DPI`) into PDF user-space points (`72 DPI`).
    pub fn from_top_left_px(
        x_px: f64,
        y_px: f64,
        width_px: f64,
        height_px: f64,
        page_height_pt: f64,
    ) -> Self {
        const PX_TO_PT: f64 = 72.0 / 96.0;
        Self::from_top_left_pt(
            x_px * PX_TO_PT,
            y_px * PX_TO_PT,
            width_px * PX_TO_PT,
            height_px * PX_TO_PT,
            page_height_pt,
        )
    }

    /// Return `[llx, lly, urx, ury]`.
    pub const fn to_array(self) -> [f64; 4] {
        [self.llx, self.lly, self.urx, self.ury]
    }

    /// Width of the rectangle in points.
    pub fn width(self) -> f64 {
        (self.urx - self.llx).max(0.0)
    }

    /// Height of the rectangle in points.
    pub fn height(self) -> f64 {
        (self.ury - self.lly).max(0.0)
    }

    /// Returns `true` if the rectangle has non-zero width and height.
    pub fn is_valid_non_empty(self) -> bool {
        self.width() > 0.0 && self.height() > 0.0
    }

    /// Compute the bounding union of two rectangles.
    pub fn union(self, other: Self) -> Self {
        Self {
            llx: self.llx.min(other.llx),
            lly: self.lly.min(other.lly),
            urx: self.urx.max(other.urx),
            ury: self.ury.max(other.ury),
        }
    }

    /// Expand the rectangle uniformly on all four sides by `pad` points.
    pub fn expand(self, pad: f64) -> Self {
        Self::new(
            self.llx - pad,
            self.lly - pad,
            self.urx + pad,
            self.ury + pad,
        )
    }

    /// Check whether a point `(x, y)` lies inside this rectangle (inclusive).
    pub fn contains_point(self, x: f64, y: f64) -> bool {
        x >= self.llx && x <= self.urx && y >= self.lly && y <= self.ury
    }

    /// Convert this axis-aligned rectangle into a single 8-coordinate PDF quadrilateral
    /// `[ul_x, ul_y, ur_x, ur_y, ll_x, ll_y, lr_x, lr_y]`.
    pub const fn to_quad_points(self) -> [f64; 8] {
        [
            self.llx, self.ury, self.urx, self.ury, self.llx, self.lly, self.urx, self.lly,
        ]
    }

    /// Serialize to a [`PdfObj::Array`] of 4 reals.
    pub fn to_pdf_obj(self) -> PdfObj {
        PdfObj::Array(vec![
            PdfObj::Real(self.llx),
            PdfObj::Real(self.lly),
            PdfObj::Real(self.urx),
            PdfObj::Real(self.ury),
        ])
    }

    /// Serialize to canonical PDF array syntax `[llx lly urx ury]`.
    pub fn to_pdf_syntax(self) -> String {
        format!(
            "[{} {} {} {}]",
            fmt_pdf_real(self.llx),
            fmt_pdf_real(self.lly),
            fmt_pdf_real(self.urx),
            fmt_pdf_real(self.ury)
        )
    }

    /// Parse from a [`PdfObj::Array`] of 4 numbers.
    pub fn from_pdf_obj(obj: &PdfObj) -> Option<Self> {
        let arr = obj.as_array()?;
        if arr.len() != 4 {
            return None;
        }
        Some(Self::new(
            arr[0].as_f64()?,
            arr[1].as_f64()?,
            arr[2].as_f64()?,
            arr[3].as_f64()?,
        ))
    }
}

/// Normalized RGB color (`0.0..=1.0`) for PDF bookmarks (`/C`), link borders, and layers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PdfRgbColor {
    pub r: f64,
    pub g: f64,
    pub b: f64,
}

impl PdfRgbColor {
    pub const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
    };
    pub const NAVY: Self = Self {
        r: 0.08,
        g: 0.20,
        b: 0.42,
    };
    pub const LINK_BLUE: Self = Self {
        r: 0.05,
        g: 0.35,
        b: 0.78,
    };
    pub const CRIMSON: Self = Self {
        r: 0.75,
        g: 0.12,
        b: 0.16,
    };
    pub const FOREST: Self = Self {
        r: 0.12,
        g: 0.48,
        b: 0.24,
    };
    pub const SLATE: Self = Self {
        r: 0.30,
        g: 0.36,
        b: 0.44,
    };
    pub const GOLD: Self = Self {
        r: 0.76,
        g: 0.54,
        b: 0.08,
    };

    /// Construct a normalized RGB color, clamping components to `0.0..=1.0`.
    pub fn new(r: f64, g: f64, b: f64) -> Self {
        Self {
            r: sanitize_unit_channel(r),
            g: sanitize_unit_channel(g),
            b: sanitize_unit_channel(b),
        }
    }

    /// Construct from 8-bit `0..=255` sRGB channels.
    pub fn from_u8(r: u8, g: u8, b: u8) -> Self {
        Self::new(
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
        )
    }

    /// Convert from clean-room [`ColorRef`].
    pub fn from_color_ref(color: ColorRef) -> Self {
        let (r, g, b) = color.to_pdf_rgb();
        Self::new(r, g, b)
    }

    /// Parse a `#RRGGBB` or `RRGGBB` hex color string.
    pub fn from_hex(hex: &str) -> Option<Self> {
        let s = hex.strip_prefix('#').unwrap_or(hex);
        if s.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&s[0..2], 16).ok()?;
        let g = u8::from_str_radix(&s[2..4], 16).ok()?;
        let b = u8::from_str_radix(&s[4..6], 16).ok()?;
        Some(Self::from_u8(r, g, b))
    }

    /// Serialize to a [`PdfObj::Array`] of 3 clamped reals.
    pub fn to_pdf_obj(self) -> PdfObj {
        PdfObj::Array(vec![
            PdfObj::Real(sanitize_unit_channel(self.r)),
            PdfObj::Real(sanitize_unit_channel(self.g)),
            PdfObj::Real(sanitize_unit_channel(self.b)),
        ])
    }

    /// Serialize to PDF array syntax `[r g b]`.
    pub fn to_pdf_syntax(self) -> String {
        format!(
            "[{} {} {}]",
            fmt_pdf_real(sanitize_unit_channel(self.r)),
            fmt_pdf_real(sanitize_unit_channel(self.g)),
            fmt_pdf_real(sanitize_unit_channel(self.b))
        )
    }

    /// Parse from a 3-element [`PdfObj::Array`].
    pub fn from_pdf_obj(obj: &PdfObj) -> Option<Self> {
        let arr = obj.as_array()?;
        if arr.len() != 3 {
            return None;
        }
        Some(Self::new(
            arr[0].as_f64()?,
            arr[1].as_f64()?,
            arr[2].as_f64()?,
        ))
    }
}

/// ISO 32000-1 §12.3.2.2 Explicit or Named PDF Destination.
///
/// Used across `/Outlines` bookmark items, `/Names /Dests` name trees, `/GoTo` link actions,
/// and `/Catalog /OpenAction`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PdfDestination {
    /// `[page /XYZ left top zoom]` — display page with `(left, top)` at upper-left corner
    /// and magnification `zoom` (`None` → `null`, retaining viewer's current coordinate/zoom).
    XYZ {
        page_index: usize,
        left: Option<f64>,
        top: Option<f64>,
        zoom: Option<f64>,
    },
    /// `[page /Fit]` — fit entire page within window horizontally and vertically.
    Fit { page_index: usize },
    /// `[page /FitH top]` — fit page width with vertical coordinate `top` at window top edge.
    FitH { page_index: usize, top: Option<f64> },
    /// `[page /FitV left]` — fit page height with horizontal coordinate `left` at window left edge.
    FitV {
        page_index: usize,
        left: Option<f64>,
    },
    /// `[page /FitR left bottom right top]` — fit specified rectangle entirely within window.
    FitR {
        page_index: usize,
        left: f64,
        bottom: f64,
        right: f64,
        top: f64,
    },
    /// `[page /FitB]` — fit page bounding box within window (PDF 1.1+).
    FitB { page_index: usize },
    /// `[page /FitBH top]` — fit width of page bounding box with `top` at window top edge.
    FitBH { page_index: usize, top: Option<f64> },
    /// `[page /FitBV left]` — fit height of page bounding box with `left` at window left edge.
    FitBV {
        page_index: usize,
        left: Option<f64>,
    },
    /// Named destination string resolving via `/Catalog -> /Names -> /Dests`.
    Named(String),
}

impl PdfDestination {
    /// Create an `/XYZ` destination at `(left, top, zoom)`.
    pub fn xyz(page_index: usize, left: Option<f64>, top: Option<f64>, zoom: Option<f64>) -> Self {
        Self::XYZ {
            page_index,
            left: left.map(sanitize_coord),
            top: top.map(sanitize_coord),
            zoom: zoom.map(sanitize_coord),
        }
    }

    /// Create a `/Fit` destination.
    pub const fn fit(page_index: usize) -> Self {
        Self::Fit { page_index }
    }

    /// Create a `/FitH` destination.
    pub fn fit_h(page_index: usize, top: Option<f64>) -> Self {
        Self::FitH {
            page_index,
            top: top.map(sanitize_coord),
        }
    }

    /// Create a `/FitV` destination.
    pub fn fit_v(page_index: usize, left: Option<f64>) -> Self {
        Self::FitV {
            page_index,
            left: left.map(sanitize_coord),
        }
    }

    /// Create a `/FitR` destination from coordinates.
    pub fn fit_r(page_index: usize, left: f64, bottom: f64, right: f64, top: f64) -> Self {
        let r = PdfRect::new(left, bottom, right, top);
        Self::FitR {
            page_index,
            left: r.llx,
            bottom: r.lly,
            right: r.urx,
            top: r.ury,
        }
    }

    /// Create a `/FitR` destination from a [`PdfRect`].
    pub fn fit_rect(page_index: usize, rect: PdfRect) -> Self {
        Self::FitR {
            page_index,
            left: rect.llx,
            bottom: rect.lly,
            right: rect.urx,
            top: rect.ury,
        }
    }

    /// Create a `/FitB` destination.
    pub const fn fit_b(page_index: usize) -> Self {
        Self::FitB { page_index }
    }

    /// Create a `/FitBH` destination.
    pub fn fit_bh(page_index: usize, top: Option<f64>) -> Self {
        Self::FitBH {
            page_index,
            top: top.map(sanitize_coord),
        }
    }

    /// Create a `/FitBV` destination.
    pub fn fit_bv(page_index: usize, left: Option<f64>) -> Self {
        Self::FitBV {
            page_index,
            left: left.map(sanitize_coord),
        }
    }

    /// Create a named destination reference.
    pub fn named(name: impl Into<String>) -> Self {
        Self::Named(name.into())
    }

    /// Return the 0-based page index if this is an explicit destination.
    pub const fn page_index(&self) -> Option<usize> {
        match self {
            Self::XYZ { page_index, .. }
            | Self::Fit { page_index }
            | Self::FitH { page_index, .. }
            | Self::FitV { page_index, .. }
            | Self::FitR { page_index, .. }
            | Self::FitB { page_index }
            | Self::FitBH { page_index, .. }
            | Self::FitBV { page_index, .. } => Some(*page_index),
            Self::Named(_) => None,
        }
    }

    /// Validate that explicit page indices are within `0..page_count` and named destinations
    /// are non-empty.
    pub fn validate(&self, page_count: usize) -> Result<()> {
        if let Some(idx) = self.page_index() {
            if idx >= page_count {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "PDF destination references page index {idx}, but document only has {page_count} page(s)"
                )));
            }
        } else if let Self::Named(name) = self
            && name.is_empty()
        {
            return Err(Hwp2xError::InvalidFormat(
                "Named PDF destination cannot be empty".to_string(),
            ));
        }
        Ok(())
    }

    /// Convert this destination into a [`PdfObj`] referencing concrete indirect page IDs.
    pub fn to_pdf_obj(&self, page_ids: &[u32]) -> Result<PdfObj> {
        let page_ref = |idx: usize| -> Result<PdfObj> {
            let id = page_ids.get(idx).copied().ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!(
                    "Destination page index {idx} out of bounds (page count: {})",
                    page_ids.len()
                ))
            })?;
            Ok(PdfObj::Ref(id, 0))
        };
        let opt_num = |v: Option<f64>| -> PdfObj {
            match v {
                Some(n) if n.is_finite() => PdfObj::Real(n),
                _ => PdfObj::Null,
            }
        };

        match self {
            Self::XYZ {
                page_index,
                left,
                top,
                zoom,
            } => Ok(PdfObj::Array(vec![
                page_ref(*page_index)?,
                PdfObj::Name("XYZ".to_string()),
                opt_num(*left),
                opt_num(*top),
                opt_num(*zoom),
            ])),
            Self::Fit { page_index } => Ok(PdfObj::Array(vec![
                page_ref(*page_index)?,
                PdfObj::Name("Fit".to_string()),
            ])),
            Self::FitH { page_index, top } => Ok(PdfObj::Array(vec![
                page_ref(*page_index)?,
                PdfObj::Name("FitH".to_string()),
                opt_num(*top),
            ])),
            Self::FitV { page_index, left } => Ok(PdfObj::Array(vec![
                page_ref(*page_index)?,
                PdfObj::Name("FitV".to_string()),
                opt_num(*left),
            ])),
            Self::FitR {
                page_index,
                left,
                bottom,
                right,
                top,
            } => Ok(PdfObj::Array(vec![
                page_ref(*page_index)?,
                PdfObj::Name("FitR".to_string()),
                PdfObj::Real(sanitize_coord(*left)),
                PdfObj::Real(sanitize_coord(*bottom)),
                PdfObj::Real(sanitize_coord(*right)),
                PdfObj::Real(sanitize_coord(*top)),
            ])),
            Self::FitB { page_index } => Ok(PdfObj::Array(vec![
                page_ref(*page_index)?,
                PdfObj::Name("FitB".to_string()),
            ])),
            Self::FitBH { page_index, top } => Ok(PdfObj::Array(vec![
                page_ref(*page_index)?,
                PdfObj::Name("FitBH".to_string()),
                opt_num(*top),
            ])),
            Self::FitBV { page_index, left } => Ok(PdfObj::Array(vec![
                page_ref(*page_index)?,
                PdfObj::Name("FitBV".to_string()),
                opt_num(*left),
            ])),
            Self::Named(name) => {
                if name.is_empty() {
                    return Err(Hwp2xError::InvalidFormat(
                        "Named PDF destination cannot be empty".to_string(),
                    ));
                }
                Ok(PdfObj::String(encode_pdf_text_bytes(name, false)))
            }
        }
    }

    /// Serialize this destination into canonical PDF syntax string.
    pub fn to_pdf_syntax(&self, page_ids: &[u32]) -> Result<String> {
        let opt_s = |v: Option<f64>| -> String {
            match v {
                Some(n) if n.is_finite() => fmt_pdf_real(n),
                _ => "null".to_string(),
            }
        };
        let page_ref = |idx: usize| -> Result<String> {
            let id = page_ids.get(idx).copied().ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!(
                    "Destination page index {idx} out of bounds (page count: {})",
                    page_ids.len()
                ))
            })?;
            Ok(format!("{id} 0 R"))
        };

        match self {
            Self::XYZ {
                page_index,
                left,
                top,
                zoom,
            } => Ok(format!(
                "[{} /XYZ {} {} {}]",
                page_ref(*page_index)?,
                opt_s(*left),
                opt_s(*top),
                opt_s(*zoom)
            )),
            Self::Fit { page_index } => Ok(format!("[{} /Fit]", page_ref(*page_index)?)),
            Self::FitH { page_index, top } => Ok(format!(
                "[{} /FitH {}]",
                page_ref(*page_index)?,
                opt_s(*top)
            )),
            Self::FitV { page_index, left } => Ok(format!(
                "[{} /FitV {}]",
                page_ref(*page_index)?,
                opt_s(*left)
            )),
            Self::FitR {
                page_index,
                left,
                bottom,
                right,
                top,
            } => Ok(format!(
                "[{} /FitR {} {} {} {}]",
                page_ref(*page_index)?,
                fmt_pdf_real(*left),
                fmt_pdf_real(*bottom),
                fmt_pdf_real(*right),
                fmt_pdf_real(*top)
            )),
            Self::FitB { page_index } => Ok(format!("[{} /FitB]", page_ref(*page_index)?)),
            Self::FitBH { page_index, top } => Ok(format!(
                "[{} /FitBH {}]",
                page_ref(*page_index)?,
                opt_s(*top)
            )),
            Self::FitBV { page_index, left } => Ok(format!(
                "[{} /FitBV {}]",
                page_ref(*page_index)?,
                opt_s(*left)
            )),
            Self::Named(name) => {
                if name.is_empty() {
                    return Err(Hwp2xError::InvalidFormat(
                        "Named PDF destination cannot be empty".to_string(),
                    ));
                }
                Ok(pdf_text_string(name))
            }
        }
    }

    /// Parse a [`PdfDestination`] back from a parsed PDF object (either explicit destination array,
    /// dictionary containing `/D`, or named destination string/name).
    pub fn parse_from_pdf_obj(
        doc: &PdfDocument,
        obj: &PdfObj,
        page_id_to_index: &HashMap<u32, usize>,
    ) -> Option<Self> {
        let resolved = doc.resolve(obj)?;
        match resolved {
            PdfObj::String(bytes) => Some(Self::Named(
                crate::pdf_import::cmap::decode_pdf_text_string(bytes),
            )),
            PdfObj::Name(name) => Some(Self::Named(name.clone())),
            PdfObj::Dict(d) => {
                let inner = d.get("D")?;
                Self::parse_from_pdf_obj(doc, inner, page_id_to_index)
            }
            PdfObj::Array(arr) => {
                if arr.len() < 2 {
                    return None;
                }
                let page_index = if let Some((pid, _)) = arr[0].as_ref() {
                    *page_id_to_index.get(&pid)?
                } else {
                    let idx = arr[0].as_i64()?;
                    usize::try_from(idx).ok()?
                };
                let mode = arr[1].as_name()?;
                let opt_f64 = |i: usize| -> Option<f64> {
                    match arr.get(i) {
                        Some(PdfObj::Null) | None => None,
                        Some(v) => v.as_f64(),
                    }
                };
                match mode {
                    "XYZ" => Some(Self::XYZ {
                        page_index,
                        left: opt_f64(2),
                        top: opt_f64(3),
                        zoom: opt_f64(4),
                    }),
                    "Fit" => Some(Self::Fit { page_index }),
                    "FitH" => Some(Self::FitH {
                        page_index,
                        top: opt_f64(2),
                    }),
                    "FitV" => Some(Self::FitV {
                        page_index,
                        left: opt_f64(2),
                    }),
                    "FitR" => Some(Self::FitR {
                        page_index,
                        left: opt_f64(2)?,
                        bottom: opt_f64(3)?,
                        right: opt_f64(4)?,
                        top: opt_f64(5)?,
                    }),
                    "FitB" => Some(Self::FitB { page_index }),
                    "FitBH" => Some(Self::FitBH {
                        page_index,
                        top: opt_f64(2),
                    }),
                    "FitBV" => Some(Self::FitBV {
                        page_index,
                        left: opt_f64(2),
                    }),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// ISO 32000-1 §7.7.2 Catalog `/PageMode` controlling which navigation panel opens initially.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PageMode {
    /// Neither document outline nor thumbnail images visible.
    #[default]
    UseNone,
    /// Document outline (`/Outlines` bookmarks panel) visible.
    UseOutlines,
    /// Page thumbnail images visible.
    UseThumbs,
    /// Full-screen presentation mode with no menu bar or window controls.
    FullScreen,
    /// Optional content group (`/OCProperties` Layers panel) visible (PDF 1.5+).
    UseOC,
    /// Attachments panel visible (PDF 1.6+).
    UseAttachments,
}

impl PageMode {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::UseNone => "UseNone",
            Self::UseOutlines => "UseOutlines",
            Self::UseThumbs => "UseThumbs",
            Self::FullScreen => "FullScreen",
            Self::UseOC => "UseOC",
            Self::UseAttachments => "UseAttachments",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "UseNone" => Some(Self::UseNone),
            "UseOutlines" => Some(Self::UseOutlines),
            "UseThumbs" => Some(Self::UseThumbs),
            "FullScreen" => Some(Self::FullScreen),
            "UseOC" => Some(Self::UseOC),
            "UseAttachments" => Some(Self::UseAttachments),
            _ => None,
        }
    }
}

/// ISO 32000-1 §7.7.2 Catalog `/PageLayout` controlling page display arrangement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PageLayout {
    #[default]
    SinglePage,
    OneColumn,
    TwoColumnLeft,
    TwoColumnRight,
    TwoPageLeft,
    TwoPageRight,
}

impl PageLayout {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::SinglePage => "SinglePage",
            Self::OneColumn => "OneColumn",
            Self::TwoColumnLeft => "TwoColumnLeft",
            Self::TwoColumnRight => "TwoColumnRight",
            Self::TwoPageLeft => "TwoPageLeft",
            Self::TwoPageRight => "TwoPageRight",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "SinglePage" => Some(Self::SinglePage),
            "OneColumn" => Some(Self::OneColumn),
            "TwoColumnLeft" => Some(Self::TwoColumnLeft),
            "TwoColumnRight" => Some(Self::TwoColumnRight),
            "TwoPageLeft" => Some(Self::TwoPageLeft),
            "TwoPageRight" => Some(Self::TwoPageRight),
            _ => None,
        }
    }
}

/// Catalog `/OpenAction` specification (ISO 32000-1 §7.7.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OpenActionSpec {
    Destination(PdfDestination),
    Action(PdfAction),
}

/// Emitted catalog & per-page patch descriptor ready to attach onto a PDF document.
#[derive(Debug, Clone, Default)]
pub struct PdfCatalogPatch {
    pub outlines_ref: Option<u32>,
    pub dests_name_tree_ref: Option<u32>,
    pub embedded_files_name_tree_ref: Option<u32>,
    pub associated_files_refs: Vec<u32>,
    pub oc_properties_ref: Option<u32>,
    pub page_labels_ref: Option<u32>,
    pub viewer_preferences_ref: Option<u32>,
    pub page_mode: Option<PageMode>,
    pub page_layout: Option<PageLayout>,
    pub open_action: Option<PdfObj>,
    /// Per-page (0-based page index) new `/Annots` indirect object IDs.
    pub page_annots: BTreeMap<usize, Vec<u32>>,
    /// Per-page `/Resources -> /Properties` OCG/OCMD resource bindings (`"oc1" -> obj_id`).
    pub page_ocg_resources: BTreeMap<usize, BTreeMap<String, u32>>,
    /// Per-page `/Trans` indirect object ID and optional `/Dur` auto-advance seconds.
    pub page_transitions: BTreeMap<usize, (u32, Option<f64>)>,
    /// Per-page optional content stream wrapping directives.
    pub page_content_wraps: BTreeMap<usize, PageContentLayerWrap>,
    /// Target PDF header version (`"1.7"` or `"2.0"`).
    pub pdf_version: String,
    /// Optional OCG emission summary (maps layer/OCMD key → `(resource_name, obj_id)`).
    pub ocg_map: BTreeMap<String, (String, u32)>,
}

impl PdfCatalogPatch {
    /// Returns `true` if this patch modifies nothing in the catalog or pages.
    pub fn is_empty(&self) -> bool {
        self.outlines_ref.is_none()
            && self.dests_name_tree_ref.is_none()
            && self.embedded_files_name_tree_ref.is_none()
            && self.associated_files_refs.is_empty()
            && self.oc_properties_ref.is_none()
            && self.page_labels_ref.is_none()
            && self.viewer_preferences_ref.is_none()
            && self.page_mode.is_none()
            && self.page_layout.is_none()
            && self.open_action.is_none()
            && self.page_annots.is_empty()
            && self.page_ocg_resources.is_empty()
            && self.page_transitions.is_empty()
            && self.page_content_wraps.is_empty()
    }

    /// Merge all interactive dictionary patches cleanly onto `doc` and `writer`, preserving
    /// pre-existing `/Names`, `/AF`, `/Annots`, `/Resources -> /Properties`, `/Metadata`,
    /// `/StructTreeRoot`, and `/Info`. Returns the Catalog object ID.
    pub fn apply_to_document(
        &self,
        doc: &mut PdfDocument,
        writer: &mut PdfObjectWriter,
        page_ids: &[u32],
    ) -> Result<u32> {
        let root_id = doc
            .trailer
            .get("Root")
            .and_then(PdfObj::as_ref)
            .map(|(n, _)| n)
            .ok_or_else(|| Hwp2xError::InvalidFormat("PDF missing /Root catalog".to_string()))?;

        // 1. Patch per-page dictionaries: /Annots, /Resources /Properties, /Trans, /Dur, /Contents.
        let mut touched_pages: HashSet<usize> = HashSet::new();
        touched_pages.extend(self.page_annots.keys().copied());
        touched_pages.extend(self.page_ocg_resources.keys().copied());
        touched_pages.extend(self.page_transitions.keys().copied());
        touched_pages.extend(self.page_content_wraps.keys().copied());

        let mut sorted_pages: Vec<usize> = touched_pages.into_iter().collect();
        sorted_pages.sort_unstable();

        for p_idx in sorted_pages {
            let Some(&page_id) = page_ids.get(p_idx) else {
                continue;
            };

            // Resolve pre-existing /Annots array before mutating page dict.
            let mut merged_annots: Option<Vec<PdfObj>> =
                if let Some(new_annots) = self.page_annots.get(&p_idx) {
                    if new_annots.is_empty() {
                        None
                    } else {
                        let mut existing = doc
                            .objects
                            .get(&page_id)
                            .and_then(PdfObj::as_dict)
                            .and_then(|d| d.get("Annots"))
                            .and_then(|a| doc.resolve(a))
                            .and_then(PdfObj::as_array)
                            .map(ToOwned::to_owned)
                            .unwrap_or_default();
                        for &aid in new_annots {
                            existing.push(PdfObj::Ref(aid, 0));
                        }
                        Some(existing)
                    }
                } else {
                    None
                };

            // Resolve pre-existing /Resources dict and /Properties subdict before mutating.
            let merged_resources: Option<BTreeMap<String, PdfObj>> =
                if let Some(ocg_props) = self.page_ocg_resources.get(&p_idx) {
                    if ocg_props.is_empty() {
                        None
                    } else {
                        let mut res_dict = doc
                            .objects
                            .get(&page_id)
                            .and_then(PdfObj::as_dict)
                            .and_then(|d| d.get("Resources"))
                            .and_then(|r| doc.resolve(r))
                            .and_then(PdfObj::as_dict)
                            .cloned()
                            .unwrap_or_default();
                        let mut props_dict = res_dict
                            .get("Properties")
                            .and_then(|p| doc.resolve(p))
                            .and_then(PdfObj::as_dict)
                            .cloned()
                            .unwrap_or_default();
                        for (res_name, &ocg_id) in ocg_props {
                            props_dict.insert(res_name.clone(), PdfObj::Ref(ocg_id, 0));
                        }
                        res_dict.insert("Properties".to_string(), PdfObj::Dict(props_dict));
                        Some(res_dict)
                    }
                } else {
                    None
                };

            // Optionally wrap existing content stream or append layered content stream.
            let new_contents_obj: Option<PdfObj> = self
                .page_content_wraps
                .get(&p_idx)
                .and_then(|wrap| apply_content_layer_wrap(doc, writer, page_id, wrap));

            if let Some(PdfObj::Dict(page_dict)) = doc.objects.get_mut(&page_id) {
                if let Some(annots) = merged_annots.take() {
                    page_dict.insert("Annots".to_string(), PdfObj::Array(annots));
                }
                if let Some(res) = merged_resources {
                    page_dict.insert("Resources".to_string(), PdfObj::Dict(res));
                }
                if let Some(&(trans_id, dur_opt)) = self.page_transitions.get(&p_idx) {
                    page_dict.insert("Trans".to_string(), PdfObj::Ref(trans_id, 0));
                    if let Some(dur) = dur_opt
                        && dur.is_finite()
                        && dur >= 0.0
                    {
                        page_dict.insert("Dur".to_string(), PdfObj::Real(dur));
                    }
                }
                if let Some(contents) = new_contents_obj {
                    page_dict.insert("Contents".to_string(), contents);
                }
                writer.set_slot(page_id, serialize_pdf_obj(&PdfObj::Dict(page_dict.clone())));
            }
        }

        // 2. Resolve existing Catalog /Names and /AF before mutable borrow of catalog.
        let existing_names: BTreeMap<String, PdfObj> = doc
            .objects
            .get(&root_id)
            .and_then(PdfObj::as_dict)
            .and_then(|c| c.get("Names"))
            .and_then(|n| doc.resolve(n))
            .and_then(PdfObj::as_dict)
            .cloned()
            .unwrap_or_default();

        let existing_af: Vec<PdfObj> = doc
            .objects
            .get(&root_id)
            .and_then(PdfObj::as_dict)
            .and_then(|c| c.get("AF"))
            .and_then(|a| doc.resolve(a))
            .and_then(PdfObj::as_array)
            .map(ToOwned::to_owned)
            .unwrap_or_default();

        // 3. Patch Catalog dictionary cleanly.
        let Some(PdfObj::Dict(catalog)) = doc.objects.get_mut(&root_id) else {
            return Err(Hwp2xError::InvalidFormat(
                "PDF /Root catalog is not a dictionary".to_string(),
            ));
        };

        if let Some(outlines_id) = self.outlines_ref {
            catalog.insert("Outlines".to_string(), PdfObj::Ref(outlines_id, 0));
        }

        if self.dests_name_tree_ref.is_some() || self.embedded_files_name_tree_ref.is_some() {
            let mut names = existing_names;
            if let Some(dests_id) = self.dests_name_tree_ref {
                names.insert("Dests".to_string(), PdfObj::Ref(dests_id, 0));
            }
            if let Some(ef_id) = self.embedded_files_name_tree_ref {
                names.insert("EmbeddedFiles".to_string(), PdfObj::Ref(ef_id, 0));
            }
            catalog.insert("Names".to_string(), PdfObj::Dict(names));
        }

        if !self.associated_files_refs.is_empty() {
            let mut af = existing_af;
            let mut seen: HashSet<u32> = af
                .iter()
                .filter_map(|o| o.as_ref().map(|(n, _)| n))
                .collect();
            for &fs_id in &self.associated_files_refs {
                if seen.insert(fs_id) {
                    af.push(PdfObj::Ref(fs_id, 0));
                }
            }
            catalog.insert("AF".to_string(), PdfObj::Array(af));
        }

        if let Some(oc_id) = self.oc_properties_ref {
            catalog.insert("OCProperties".to_string(), PdfObj::Ref(oc_id, 0));
        }
        if let Some(pl_id) = self.page_labels_ref {
            catalog.insert("PageLabels".to_string(), PdfObj::Ref(pl_id, 0));
        }
        if let Some(vp_id) = self.viewer_preferences_ref {
            catalog.insert("ViewerPreferences".to_string(), PdfObj::Ref(vp_id, 0));
        }
        if let Some(pm) = self.page_mode {
            catalog.insert(
                "PageMode".to_string(),
                PdfObj::Name(pm.as_pdf_name().to_string()),
            );
        }
        if let Some(pl) = self.page_layout {
            catalog.insert(
                "PageLayout".to_string(),
                PdfObj::Name(pl.as_pdf_name().to_string()),
            );
        }
        if let Some(ref open_action) = self.open_action {
            catalog.insert("OpenAction".to_string(), open_action.clone());
        }

        writer.set_slot(root_id, serialize_pdf_obj(&PdfObj::Dict(catalog.clone())));
        Ok(root_id)
    }
}

fn apply_content_layer_wrap(
    doc: &PdfDocument,
    writer: &mut PdfObjectWriter,
    page_id: u32,
    wrap: &PageContentLayerWrap,
) -> Option<PdfObj> {
    let existing_contents = doc
        .objects
        .get(&page_id)
        .and_then(PdfObj::as_dict)
        .and_then(|d| d.get("Contents"))
        .cloned();

    let mut stream_refs: Vec<PdfObj> = match existing_contents {
        Some(PdfObj::Ref(n, g)) => vec![PdfObj::Ref(n, g)],
        Some(PdfObj::Array(arr)) => arr,
        _ => Vec::new(),
    };

    if let Some(ref wrap_res) = wrap.wrap_existing_with_resource {
        let open_bytes = format!(
            "/OC /{} BDC\n",
            crate::renderer::pdf_pro::pdf_escape_name(wrap_res)
        )
        .into_bytes();
        let close_bytes = b"\nEMC\n".to_vec();
        let open_id = alloc_content_stream(writer, &open_bytes, false);
        let close_id = alloc_content_stream(writer, &close_bytes, false);
        let mut wrapped = Vec::with_capacity(stream_refs.len() + 2);
        wrapped.push(PdfObj::Ref(open_id, 0));
        wrapped.extend(stream_refs);
        wrapped.push(PdfObj::Ref(close_id, 0));
        stream_refs = wrapped;
    }

    for overlay in &wrap.appended_streams {
        let wrapped_bytes = wrap_content_stream_ocg_bytes(&overlay.resource_name, &overlay.content);
        let sid = alloc_content_stream(writer, &wrapped_bytes, overlay.compress);
        stream_refs.push(PdfObj::Ref(sid, 0));
    }

    if stream_refs.is_empty() {
        None
    } else if stream_refs.len() == 1 {
        stream_refs.into_iter().next()
    } else {
        Some(PdfObj::Array(stream_refs))
    }
}

fn alloc_content_stream(writer: &mut PdfObjectWriter, raw: &[u8], compress: bool) -> u32 {
    if compress && raw.len() > 64 {
        let compressed = zlib_compress(raw);
        let dict = format!("<< /Filter /FlateDecode /Length {} >>", compressed.len());
        writer.alloc(build_stream_object(&dict, &compressed))
    } else {
        let dict = format!("<< /Length {} >>", raw.len());
        writer.alloc(build_stream_object(&dict, raw))
    }
}

/// Validation severity for [`InteractiveValidationReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InteractiveIssueSeverity {
    Warning,
    Error,
}

/// A single validation diagnostic emitted by [`PdfInteractiveBundle::validate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveValidationIssue {
    pub severity: InteractiveIssueSeverity,
    pub subsystem: String,
    pub message: String,
}

/// Aggregated validation report for a [`PdfInteractiveBundle`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveValidationReport {
    pub issues: Vec<InteractiveValidationIssue>,
}

impl InteractiveValidationReport {
    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|i| i.severity == InteractiveIssueSeverity::Error)
    }

    pub fn is_clean(&self) -> bool {
        self.issues.is_empty()
    }

    pub fn push_error(&mut self, subsystem: impl Into<String>, message: impl Into<String>) {
        self.issues.push(InteractiveValidationIssue {
            severity: InteractiveIssueSeverity::Error,
            subsystem: subsystem.into(),
            message: message.into(),
        });
    }

    pub fn push_warning(&mut self, subsystem: impl Into<String>, message: impl Into<String>) {
        self.issues.push(InteractiveValidationIssue {
            severity: InteractiveIssueSeverity::Warning,
            subsystem: subsystem.into(),
            message: message.into(),
        });
    }
}

/// Quantitative summary of all interactive features configured in a [`PdfInteractiveBundle`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveStats {
    pub outline_item_count: usize,
    pub named_destination_count: usize,
    pub link_annotation_count: usize,
    pub ocg_layer_count: usize,
    pub ocmd_count: usize,
    pub embedded_file_count: usize,
    pub page_label_range_count: usize,
    pub page_transition_count: usize,
    pub has_viewer_preferences: bool,
}

/// Complete declarative bundle of all Interactive PDF 1.7 / 2.0 features.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfInteractiveBundle {
    pub outlines: OutlineTree,
    pub named_destinations: NamedDestRegistry,
    pub links: LinkCollection,
    pub ocg: OcgRegistry,
    pub attachments: EmbeddedFileRegistry,
    pub page_labels: PageLabelTree,
    pub viewer_preferences: Option<ViewerPreferences>,
    pub page_mode: Option<PageMode>,
    pub page_layout: Option<PageLayout>,
    pub open_action: Option<OpenActionSpec>,
    /// Per-page (0-based) `/Trans` slide transitions.
    pub transitions: BTreeMap<usize, PageTransition>,
    /// Per-page (0-based) OCG content stream wrapping directives.
    pub page_content_wraps: BTreeMap<usize, PageContentLayerWrap>,
    /// Action security policy enforced during emission (blocks `/Launch` by default).
    pub security_policy: ActionSecurityPolicy,
    /// Output PDF version (`"1.7"` or `"2.0"`).
    pub pdf_version: String,
}

impl Default for PdfInteractiveBundle {
    fn default() -> Self {
        Self {
            outlines: OutlineTree::default(),
            named_destinations: NamedDestRegistry::default(),
            links: LinkCollection::default(),
            ocg: OcgRegistry::default(),
            attachments: EmbeddedFileRegistry::default(),
            page_labels: PageLabelTree::default(),
            viewer_preferences: None,
            page_mode: None,
            page_layout: None,
            open_action: None,
            transitions: BTreeMap::new(),
            page_content_wraps: BTreeMap::new(),
            security_policy: ActionSecurityPolicy::default(),
            pdf_version: "1.7".to_string(),
        }
    }
}

impl PdfInteractiveBundle {
    pub fn new() -> Self {
        Self::default()
    }

    /// Compute quantitative feature counts for telemetry and diagnostics.
    pub fn stats(&self) -> InteractiveStats {
        InteractiveStats {
            outline_item_count: self.outlines.total_item_count(),
            named_destination_count: self.named_destinations.len(),
            link_annotation_count: self.links.len(),
            ocg_layer_count: self.ocg.layer_count(),
            ocmd_count: self.ocg.ocmd_count(),
            embedded_file_count: self.attachments.len(),
            page_label_range_count: self.page_labels.len(),
            page_transition_count: self.transitions.len(),
            has_viewer_preferences: self.viewer_preferences.is_some(),
        }
    }

    /// Validate all interactive structures against a document with `page_count` pages.
    pub fn validate(&self, page_count: usize) -> InteractiveValidationReport {
        let mut report = InteractiveValidationReport::default();

        for issue in self
            .outlines
            .validate(page_count, Some(&self.named_destinations))
        {
            report.push_error("outlines", issue.message);
        }

        for (name, dest) in self.named_destinations.iter() {
            if let Err(e) = dest.validate(page_count) {
                report.push_error("named_destinations", format!("'{name}': {e}"));
            }
        }

        for (idx, link) in self.links.iter().enumerate() {
            if link.page_index >= page_count {
                report.push_error(
                    "links",
                    format!(
                        "Link #{idx} targets page index {} >= page count {page_count}",
                        link.page_index
                    ),
                );
            }
            if let Err(e) = validate_action(&link.action, &self.security_policy) {
                report.push_error(
                    "links",
                    format!("Link #{idx} security/validation error: {e}"),
                );
            }
            if let PdfAction::GoTo(dest) = &link.action
                && let Err(e) = dest.validate(page_count)
            {
                report.push_error("links", format!("Link #{idx} destination error: {e}"));
            }
            if let Some(ref layer_key) = link.ocg_key
                && !self.ocg.contains_key(layer_key)
            {
                report.push_warning(
                    "links",
                    format!("Link #{idx} references unknown OCG layer key '{layer_key}'"),
                );
            }
        }

        for warn in self.ocg.validate() {
            report.push_warning("ocg", warn);
        }

        for &p_idx in self.transitions.keys() {
            if p_idx >= page_count {
                report.push_error(
                    "transitions",
                    format!(
                        "Slide transition targets page index {p_idx} >= page count {page_count}"
                    ),
                );
            }
        }

        if let Some(ref open_action) = self.open_action {
            match open_action {
                OpenActionSpec::Destination(dest) => {
                    if let Err(e) = dest.validate(page_count) {
                        report.push_error("open_action", format!("{e}"));
                    }
                }
                OpenActionSpec::Action(act) => {
                    if let Err(e) = validate_action(act, &self.security_policy) {
                        report.push_error("open_action", format!("{e}"));
                    }
                }
            }
        }

        report
    }

    /// Emit all interactive indirect objects into `writer` for a PDF whose leaf page object IDs
    /// are `page_ids`, returning a [`PdfCatalogPatch`] ready to attach to the Catalog & pages.
    pub fn emit_into_writer(
        &self,
        writer: &mut PdfObjectWriter,
        page_ids: &[u32],
    ) -> Result<PdfCatalogPatch> {
        let mut patch = PdfCatalogPatch {
            pdf_version: self.pdf_version.clone(),
            page_mode: self.page_mode,
            page_layout: self.page_layout,
            ..PdfCatalogPatch::default()
        };

        // 1. Optional Content Groups (/OCProperties) — emit first so links & pages can reference /OC IDs.
        let mut ocg_key_to_obj: HashMap<String, u32> = HashMap::new();
        if let Some(ocg_emit) = self.ocg.emit(writer)? {
            patch.oc_properties_ref = Some(ocg_emit.oc_properties_id);
            for (key, (res_name, obj_id)) in &ocg_emit.resource_map {
                ocg_key_to_obj.insert(key.clone(), *obj_id);
                patch
                    .ocg_map
                    .insert(key.clone(), (res_name.clone(), *obj_id));
            }
            // Bind OCG resources on pages that use content layer wraps or all pages when configured.
            for (&p_idx, wrap) in &self.page_content_wraps {
                let mut resolved_wrap = wrap.clone();
                let entry = patch.page_ocg_resources.entry(p_idx).or_default();
                if let Some(ref key) = wrap.wrap_existing_with_resource
                    && let Some((res_name, obj_id)) = ocg_emit.resource_map.get(key)
                {
                    resolved_wrap.wrap_existing_with_resource = Some(res_name.clone());
                    entry.insert(res_name.clone(), *obj_id);
                }
                for ov in &mut resolved_wrap.appended_streams {
                    if let Some((res_name, obj_id)) = ocg_emit.resource_map.get(&ov.resource_name) {
                        ov.resource_name = res_name.clone();
                        entry.insert(res_name.clone(), *obj_id);
                    }
                }
                patch.page_content_wraps.insert(p_idx, resolved_wrap);
            }
            if self.ocg.register_resources_on_all_pages {
                for p_idx in 0..page_ids.len() {
                    let entry = patch.page_ocg_resources.entry(p_idx).or_default();
                    for (res_name, obj_id) in ocg_emit.resource_map.values() {
                        entry.insert(res_name.clone(), *obj_id);
                    }
                }
            }
        }

        // 2. Hierarchical /Outlines bookmark tree.
        if let Some(outline_emit) = self.outlines.emit(writer, page_ids)? {
            patch.outlines_ref = Some(outline_emit.root_id);
            if patch.page_mode.is_none() {
                patch.page_mode = Some(PageMode::UseOutlines);
            }
        }

        // 3. Balanced /Names /Dests name tree.
        if let Some(dests_emit) = self.named_destinations.emit(writer, page_ids)? {
            patch.dests_name_tree_ref = Some(dests_emit.root_id);
        }

        // 4. Link annotations & actions (/GoTo, /URI, /GoToR, /Named, /QuadPoints, footnote pairs).
        if !self.links.is_empty() {
            let link_emit = self.links.emit_for_writer(
                writer,
                page_ids,
                &self.security_policy,
                &ocg_key_to_obj,
            )?;
            for (p_idx, annot_ids) in link_emit.per_page_annot_ids.into_iter().enumerate() {
                if !annot_ids.is_empty() {
                    patch
                        .page_annots
                        .entry(p_idx)
                        .or_default()
                        .extend(annot_ids);
                }
            }
        }

        // 5. Balanced /Names /EmbeddedFiles name tree + /AF associated files.
        if let Some(ef_emit) = self.attachments.emit(writer)? {
            patch.embedded_files_name_tree_ref = Some(ef_emit.name_tree_id);
            patch.associated_files_refs = ef_emit.af_refs;
        }

        // 6. /PageLabels balanced number tree.
        if let Some(pl_id) = self.page_labels.emit(writer)? {
            patch.page_labels_ref = Some(pl_id);
        }

        // 7. /ViewerPreferences dictionary.
        if let Some(ref vp) = self.viewer_preferences {
            patch.viewer_preferences_ref = Some(vp.emit(writer));
        }

        // 8. /OpenAction on Catalog.
        if let Some(ref open_action) = self.open_action {
            match open_action {
                OpenActionSpec::Destination(dest) => {
                    patch.open_action = Some(dest.to_pdf_obj(page_ids)?);
                }
                OpenActionSpec::Action(act) => {
                    validate_action(act, &self.security_policy)?;
                    let act_id = act.emit_indirect(writer, page_ids, &self.security_policy)?;
                    patch.open_action = Some(PdfObj::Ref(act_id, 0));
                }
            }
        }

        // 9. Per-page /Trans slide transitions & /Dur auto-advance.
        for (&p_idx, trans) in &self.transitions {
            if p_idx < page_ids.len() {
                let tid = trans.emit(writer);
                patch
                    .page_transitions
                    .insert(p_idx, (tid, trans.display_duration_secs));
            }
        }

        Ok(patch)
    }

    /// Attach all interactive features in this bundle onto an existing PDF byte stream.
    pub fn apply_to_pdf_bytes(&self, pdf_bytes: &[u8]) -> Result<Vec<u8>> {
        let mut doc = PdfDocument::parse(pdf_bytes, &PdfResourceProfile::standard())?;
        let page_ids = collect_page_object_ids(&doc);
        if page_ids.is_empty() {
            return Err(Hwp2xError::InvalidFormat(
                "PDF contains no /Page objects to attach interactive features".to_string(),
            ));
        }
        let info_ref = doc.trailer.get("Info").and_then(PdfObj::as_ref);

        let mut writer = populate_writer_from_doc(&doc);
        let patch = self.emit_into_writer(&mut writer, &page_ids)?;
        let root_id = patch.apply_to_document(&mut doc, &mut writer, &page_ids)?;

        let mut extra_trailer = BTreeMap::new();
        if let Some((iid, igen)) = info_ref {
            extra_trailer.insert("Info".to_string(), format!("{iid} {igen} R"));
        }

        let version = if patch.pdf_version.is_empty() {
            "1.7"
        } else {
            patch.pdf_version.as_str()
        };
        Ok(writer.finish(version, root_id, None, &extra_trailer, true))
    }
}

/// Options governing automatic extraction of interactive PDF features from a clean-room [`Document`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InteractiveExtractOptions {
    pub outline_config: OutlineExtractConfig,
    /// Automatically extract `FieldKind::Hyperlink` and `InlineControl::Footnote` items into links.
    pub extract_links_and_footnotes: bool,
    /// Automatically configure `ViewerPreferences` (`DisplayDocTitle`, `Direction /R2L` for vertical text).
    pub auto_viewer_preferences: bool,
    /// Target PDF header version (`"1.7"` or `"2.0"`).
    pub pdf_version: String,
}

impl Default for InteractiveExtractOptions {
    fn default() -> Self {
        Self {
            outline_config: OutlineExtractConfig::default(),
            extract_links_and_footnotes: true,
            auto_viewer_preferences: true,
            pdf_version: "1.7".to_string(),
        }
    }
}

/// Fluent builder for constructing a [`PdfInteractiveBundle`] and attaching it onto any PDF.
#[derive(Debug, Clone, Default)]
pub struct PdfInteractiveBuilder {
    bundle: PdfInteractiveBundle,
}

impl PdfInteractiveBuilder {
    /// Start an empty interactive PDF builder.
    pub fn new() -> Self {
        Self {
            bundle: PdfInteractiveBundle::new(),
        }
    }

    /// Wrap an existing [`PdfInteractiveBundle`].
    pub fn from_bundle(bundle: PdfInteractiveBundle) -> Self {
        Self { bundle }
    }

    /// Automatically extract bookmarks, named destinations, hyperlinks, footnote link pairs, and
    /// viewer preferences from a clean-room [`Document`].
    pub fn from_document(
        doc: &Document,
        page_map: Option<&HeadingPageMap>,
        options: &InteractiveExtractOptions,
    ) -> Self {
        let mut builder = Self::new();
        builder.bundle.pdf_version = options.pdf_version.clone();

        let (outlines, named_dests) =
            extract_outlines_from_document(doc, page_map, &options.outline_config);
        builder.bundle.outlines = outlines;
        builder.bundle.named_destinations = named_dests;

        if !builder.bundle.outlines.is_empty() {
            builder.bundle.page_mode = Some(PageMode::UseOutlines);
        }

        if options.extract_links_and_footnotes {
            let (extracted_links, fn_dests) = extract_links_and_footnotes_from_document(doc);
            builder.bundle.links = extracted_links;
            for (name, dest) in fn_dests {
                builder.bundle.named_destinations.insert(name, dest);
            }
        }

        if options.auto_viewer_preferences {
            let has_vertical = doc
                .sections
                .iter()
                .any(|s| !matches!(s.vertical_mode, VerticalTextMode::Horizontal));
            let mut vp = ViewerPreferences::default();
            if !doc.summary.title.trim().is_empty() {
                vp.display_doc_title = true;
            }
            if has_vertical {
                vp.direction = Some(ReadingDirection::R2L);
            }
            if !builder.bundle.outlines.is_empty() {
                vp.non_full_screen_page_mode = Some(NonFullScreenPageMode::UseOutlines);
            }
            builder.bundle.viewer_preferences = Some(vp);
        }

        builder
    }

    /// Set the target PDF version (`"1.7"` or `"2.0"`).
    pub fn pdf_version(mut self, version: impl Into<String>) -> Self {
        self.bundle.pdf_version = version.into();
        self
    }

    /// Replace the outline bookmark tree.
    pub fn with_outlines(mut self, outlines: OutlineTree) -> Self {
        self.bundle.outlines = outlines;
        self
    }

    /// Append a top-level outline bookmark node.
    pub fn add_outline(mut self, node: OutlineNode) -> Self {
        self.bundle.outlines.push_root(node);
        self
    }

    /// Register a named destination in `/Names /Dests`.
    pub fn add_named_destination(mut self, name: impl Into<String>, dest: PdfDestination) -> Self {
        self.bundle.named_destinations.insert(name, dest);
        self
    }

    /// Configure the leaf size limit for the `/Names /Dests` balanced name tree.
    pub fn dests_leaf_limit(mut self, max_leaf_size: usize) -> Self {
        self.bundle
            .named_destinations
            .set_max_leaf_size(max_leaf_size);
        self
    }

    /// Add a link annotation.
    pub fn add_link(mut self, link: LinkAnnotation) -> Self {
        self.bundle.links.push(link);
        self
    }

    /// Add a bidirectional footnote ↔ back-reference link pair and register its named destinations.
    pub fn add_footnote_pair(mut self, pair: &FootnoteLinkPair) -> Self {
        let (fwd, back, dests) = pair.build_links_and_dests();
        self.bundle.links.push(fwd);
        self.bundle.links.push(back);
        for (name, dest) in dests {
            self.bundle.named_destinations.insert(name, dest);
        }
        self
    }

    /// Set the action security policy (defaults to blocking `/Launch`).
    pub fn with_security_policy(mut self, policy: ActionSecurityPolicy) -> Self {
        self.bundle.security_policy = policy;
        self
    }

    /// Add an Optional Content Group layer.
    pub fn add_ocg_layer(mut self, layer: OcgLayer) -> Self {
        self.bundle.ocg.add_layer(layer);
        self
    }

    /// Add a standard semantic OCG layer preset (`PrintOnly`, `Watermark`, etc.).
    pub fn add_standard_layer(mut self, kind: StandardLayerKind) -> Self {
        self.bundle.ocg.add_preset(kind);
        self
    }

    /// Register a mutually-exclusive OCG radio button group (`/RBGroups`).
    pub fn add_ocg_radio_group<I, S>(mut self, keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.bundle.ocg.add_radio_group(keys);
        self
    }

    /// Add an Optional Content Membership Dictionary (`/OCMD`).
    pub fn add_ocmd(mut self, spec: OcmdSpec) -> Self {
        self.bundle.ocg.add_ocmd(spec);
        self
    }

    /// Register a page content stream layer wrap (`BDC /OC /ocN ... EMC`).
    pub fn add_page_content_wrap(mut self, page_index: usize, wrap: PageContentLayerWrap) -> Self {
        self.bundle.page_content_wraps.insert(page_index, wrap);
        self
    }

    /// Attach an embedded file to `/Names /EmbeddedFiles` (and optionally `/AF`).
    pub fn add_attachment(mut self, attachment: EmbeddedAttachment) -> Self {
        self.bundle.attachments.add(attachment);
        self
    }

    /// Add a `/PageLabels` numbering range starting at `start_page_index`.
    pub fn add_page_label_range(mut self, range: PageLabelRange) -> Self {
        self.bundle.page_labels.add_range(range);
        self
    }

    /// Set the complete `/PageLabels` number tree.
    pub fn with_page_labels(mut self, labels: PageLabelTree) -> Self {
        self.bundle.page_labels = labels;
        self
    }

    /// Set `/ViewerPreferences`.
    pub fn with_viewer_preferences(mut self, prefs: ViewerPreferences) -> Self {
        self.bundle.viewer_preferences = Some(prefs);
        self
    }

    /// Set Catalog `/PageMode`.
    pub fn with_page_mode(mut self, mode: PageMode) -> Self {
        self.bundle.page_mode = Some(mode);
        self
    }

    /// Set Catalog `/PageLayout`.
    pub fn with_page_layout(mut self, layout: PageLayout) -> Self {
        self.bundle.page_layout = Some(layout);
        self
    }

    /// Set Catalog `/OpenAction`.
    pub fn with_open_action(mut self, open_action: OpenActionSpec) -> Self {
        self.bundle.open_action = Some(open_action);
        self
    }

    /// Attach a `/Trans` slide transition to a 0-based page index.
    pub fn add_page_transition(mut self, page_index: usize, transition: PageTransition) -> Self {
        self.bundle.transitions.insert(page_index, transition);
        self
    }

    /// Mutable access to the underlying bundle for advanced customization.
    pub fn bundle_mut(&mut self) -> &mut PdfInteractiveBundle {
        &mut self.bundle
    }

    /// Read-only access to the underlying bundle.
    pub fn bundle(&self) -> &PdfInteractiveBundle {
        &self.bundle
    }

    /// Consume the builder and return the constructed [`PdfInteractiveBundle`].
    pub fn build(self) -> PdfInteractiveBundle {
        self.bundle
    }

    /// Emit all interactive objects into `writer`, returning a [`PdfCatalogPatch`].
    pub fn emit_into_writer(
        &self,
        writer: &mut PdfObjectWriter,
        page_ids: &[u32],
    ) -> Result<PdfCatalogPatch> {
        self.bundle.emit_into_writer(writer, page_ids)
    }

    /// Apply all interactive features directly onto an existing PDF byte buffer.
    pub fn apply_to_pdf_bytes(&self, pdf_bytes: &[u8]) -> Result<Vec<u8>> {
        self.bundle.apply_to_pdf_bytes(pdf_bytes)
    }
}

// ============================================================================
// Shared Low-Level PDF Encoding, Name-Tree & Number-Tree Utilities
// ============================================================================

#[inline]
pub(crate) fn sanitize_coord(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
pub(crate) fn sanitize_unit_channel(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Canonical PDF real number formatter (matches `serialize_pdf_obj` precision and `-0` trimming).
pub(crate) fn fmt_pdf_real(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let s = format!("{v:.6}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Extract a boolean value from a [`PdfObj`].
pub(crate) const fn pdf_obj_as_bool(obj: &PdfObj) -> Option<bool> {
    match obj {
        PdfObj::Bool(b) => Some(*b),
        _ => None,
    }
}

/// Encode text as raw bytes suitable for [`PdfObj::String`]: pure printable ASCII stays single-byte
/// PDFDocEncoding unless `force_utf16be` is true; any Unicode / Korean / CJK string is encoded
/// as UTF-16BE with leading BOM (`0xFE, 0xFF`) per ISO 32000-1 §7.9.2.2.
pub fn encode_pdf_text_bytes(s: &str, force_utf16be: bool) -> Vec<u8> {
    let is_pure_ascii = s.chars().all(|c| (0x20..=0x7E).contains(&(c as u32)));
    if !force_utf16be && is_pure_ascii {
        return s.as_bytes().to_vec();
    }
    encode_utf16be_bom_bytes(s)
}

/// Always encode a string as UTF-16BE bytes prefixed with BOM `0xFE, 0xFF`.
pub fn encode_utf16be_bom_bytes(s: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + s.len() * 2);
    bytes.push(0xFE);
    bytes.push(0xFF);
    for unit in s.encode_utf16() {
        bytes.extend_from_slice(&unit.to_be_bytes());
    }
    bytes
}

/// Encode a string into PDF syntax: `(...)` for pure printable ASCII (unless `force_utf16be`),
/// or `<FEFF...>` UTF-16BE hex string for Unicode / Korean / CJK text.
pub fn encode_pdf_text_syntax(s: &str, force_utf16be: bool) -> String {
    if force_utf16be {
        return pdf_hex_string(&encode_utf16be_bom_bytes(s));
    }
    pdf_text_string(s)
}

/// Build a balanced PDF Name Tree (ISO 32000-1 §7.9.6) from `(key_bytes, value_obj)` pairs.
///
/// Entries are strictly sorted in ascending raw byte-lexicographical order (per ISO 32000-1
/// §7.9.6: "Strings shall be compared byte by byte, treating each byte as an unsigned integer").
/// When `entries.len() <= max_leaf_size`, emits a single root leaf `<< /Names [...] >>`;
/// otherwise builds a balanced multi-level B-tree of intermediate `/Kids` nodes and leaf `/Names`
/// nodes, each carrying exact `/Limits [min_key max_key]` bounds for O(log N) binary search!
pub(crate) fn build_balanced_name_tree(
    writer: &mut PdfObjectWriter,
    mut entries: Vec<(Vec<u8>, PdfObj)>,
    max_leaf_size: usize,
) -> u32 {
    let leaf_cap = max_leaf_size.max(2);
    // Strict unsigned byte-order sorting & deterministic deduplication (last wins if duplicate key).
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut deduped: Vec<(Vec<u8>, PdfObj)> = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        if let Some(last) = deduped.last_mut()
            && last.0 == k
        {
            last.1 = v;
        } else {
            deduped.push((k, v));
        }
    }

    if deduped.len() <= leaf_cap {
        let mut arr = Vec::with_capacity(deduped.len() * 2);
        for (k, v) in deduped {
            arr.push(PdfObj::String(k));
            arr.push(v);
        }
        let mut dict = BTreeMap::new();
        dict.insert("Names".to_string(), PdfObj::Array(arr));
        return writer.alloc(serialize_pdf_obj(&PdfObj::Dict(dict)));
    }

    // Build leaf nodes with /Limits and /Names.
    let mut current_level: Vec<(u32, Vec<u8>, Vec<u8>)> = Vec::new();
    for chunk in deduped.chunks(leaf_cap) {
        let min_key = chunk[0].0.clone();
        let max_key = chunk[chunk.len() - 1].0.clone();
        let mut names_arr = Vec::with_capacity(chunk.len() * 2);
        for (k, v) in chunk {
            names_arr.push(PdfObj::String(k.clone()));
            names_arr.push(v.clone());
        }
        let mut leaf = BTreeMap::new();
        leaf.insert(
            "Limits".to_string(),
            PdfObj::Array(vec![
                PdfObj::String(min_key.clone()),
                PdfObj::String(max_key.clone()),
            ]),
        );
        leaf.insert("Names".to_string(), PdfObj::Array(names_arr));
        let leaf_id = writer.alloc(serialize_pdf_obj(&PdfObj::Dict(leaf)));
        current_level.push((leaf_id, min_key, max_key));
    }

    // Build balanced intermediate /Kids levels up to a single root node.
    while current_level.len() > 1 {
        let is_root_level = current_level.len() <= leaf_cap;
        let mut next_level: Vec<(u32, Vec<u8>, Vec<u8>)> = Vec::new();
        for chunk in current_level.chunks(leaf_cap) {
            let min_key = chunk[0].1.clone();
            let max_key = chunk[chunk.len() - 1].2.clone();
            let kids: Vec<PdfObj> = chunk.iter().map(|(id, _, _)| PdfObj::Ref(*id, 0)).collect();
            let mut node = BTreeMap::new();
            node.insert("Kids".to_string(), PdfObj::Array(kids));
            // Per ISO 32000-1 Table 36: root node shall NOT have /Limits; intermediate nodes MUST.
            if !is_root_level {
                node.insert(
                    "Limits".to_string(),
                    PdfObj::Array(vec![
                        PdfObj::String(min_key.clone()),
                        PdfObj::String(max_key.clone()),
                    ]),
                );
            }
            let node_id = writer.alloc(serialize_pdf_obj(&PdfObj::Dict(node)));
            next_level.push((node_id, min_key, max_key));
        }
        current_level = next_level;
    }

    current_level[0].0
}

/// Binary-search lookup in a PDF Name Tree (`/Kids` + `/Limits` + `/Names`) using unsigned
/// byte-order key comparisons per ISO 32000-1 §7.9.6.
pub(crate) fn lookup_name_tree<'a>(
    doc: &'a PdfDocument,
    node_obj: &'a PdfObj,
    target_key: &[u8],
) -> Option<&'a PdfObj> {
    let mut visited = HashSet::new();
    lookup_name_tree_inner(doc, node_obj, target_key, &mut visited, 0)
}

fn lookup_name_tree_inner<'a>(
    doc: &'a PdfDocument,
    node_obj: &'a PdfObj,
    target_key: &[u8],
    visited: &mut HashSet<u32>,
    depth: usize,
) -> Option<&'a PdfObj> {
    if depth > 64 {
        return None;
    }
    if let Some((id, _)) = node_obj.as_ref()
        && !visited.insert(id)
    {
        return None;
    }
    let dict = doc.resolve(node_obj)?.as_dict()?;

    // Check /Limits if present to short-circuit out-of-range subtrees.
    if let Some(limits) = dict
        .get("Limits")
        .and_then(|l| doc.resolve(l))
        .and_then(PdfObj::as_array)
        && limits.len() == 2
        && let (Some(min_b), Some(max_b)) = (
            doc.resolve(&limits[0]).and_then(PdfObj::as_bytes),
            doc.resolve(&limits[1]).and_then(PdfObj::as_bytes),
        )
        && (target_key < min_b || target_key > max_b)
    {
        return None;
    }

    // Leaf node: binary search `/Names [k0 v0 k1 v1 ...]`.
    if let Some(names) = dict
        .get("Names")
        .and_then(|n| doc.resolve(n))
        .and_then(PdfObj::as_array)
    {
        let pair_count = names.len() / 2;
        let mut lo = 0usize;
        let mut hi = pair_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let k_bytes = doc
                .resolve(&names[mid * 2])
                .and_then(PdfObj::as_bytes)
                .unwrap_or(&[]);
            match k_bytes.cmp(target_key) {
                std::cmp::Ordering::Equal => return Some(&names[mid * 2 + 1]),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        return None;
    }

    // Intermediate / root node: binary search `/Kids` using each child's `/Limits`.
    if let Some(kids) = dict
        .get("Kids")
        .and_then(|k| doc.resolve(k))
        .and_then(PdfObj::as_array)
    {
        let mut lo = 0usize;
        let mut hi = kids.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let child_dict = doc.resolve(&kids[mid]).and_then(PdfObj::as_dict);
            let child_limits = child_dict
                .and_then(|d| d.get("Limits"))
                .and_then(|l| doc.resolve(l))
                .and_then(PdfObj::as_array);
            if let Some(lim) = child_limits
                && lim.len() == 2
                && let (Some(min_b), Some(max_b)) = (
                    doc.resolve(&lim[0]).and_then(PdfObj::as_bytes),
                    doc.resolve(&lim[1]).and_then(PdfObj::as_bytes),
                )
            {
                if target_key < min_b {
                    hi = mid;
                } else if target_key > max_b {
                    lo = mid + 1;
                } else {
                    return lookup_name_tree_inner(doc, &kids[mid], target_key, visited, depth + 1);
                }
            } else {
                // Fallback linear scan if a kid omits `/Limits`.
                for kid in kids {
                    if let Some(found) =
                        lookup_name_tree_inner(doc, kid, target_key, visited, depth + 1)
                    {
                        return Some(found);
                    }
                }
                return None;
            }
        }
    }

    None
}

/// Collect all `(key_bytes, value_obj)` entries in-order from a PDF Name Tree.
pub(crate) fn collect_name_tree_entries<'a>(
    doc: &'a PdfDocument,
    node_obj: &'a PdfObj,
) -> Vec<(Vec<u8>, &'a PdfObj)> {
    let mut visited = HashSet::new();
    let mut out = Vec::new();
    collect_name_tree_inner(doc, node_obj, &mut visited, &mut out, 0);
    out
}

fn collect_name_tree_inner<'a>(
    doc: &'a PdfDocument,
    node_obj: &'a PdfObj,
    visited: &mut HashSet<u32>,
    out: &mut Vec<(Vec<u8>, &'a PdfObj)>,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    if let Some((id, _)) = node_obj.as_ref()
        && !visited.insert(id)
    {
        return;
    }
    let Some(dict) = doc.resolve(node_obj).and_then(PdfObj::as_dict) else {
        return;
    };
    if let Some(names) = dict
        .get("Names")
        .and_then(|n| doc.resolve(n))
        .and_then(PdfObj::as_array)
    {
        for pair in names.as_chunks::<2>().0 {
            if let Some(k) = doc.resolve(&pair[0]).and_then(PdfObj::as_bytes) {
                out.push((k.to_vec(), &pair[1]));
            }
        }
    }
    if let Some(kids) = dict
        .get("Kids")
        .and_then(|k| doc.resolve(k))
        .and_then(PdfObj::as_array)
    {
        for kid in kids {
            collect_name_tree_inner(doc, kid, visited, out, depth + 1);
        }
    }
}

/// Build a balanced PDF Number Tree (ISO 32000-1 §7.9.7) from `(integer_key, value_obj)` pairs.
pub(crate) fn build_balanced_number_tree(
    writer: &mut PdfObjectWriter,
    mut entries: Vec<(i64, PdfObj)>,
    max_leaf_size: usize,
) -> u32 {
    let leaf_cap = max_leaf_size.max(2);
    entries.sort_by_key(|(k, _)| *k);
    let mut deduped: Vec<(i64, PdfObj)> = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        if let Some(last) = deduped.last_mut()
            && last.0 == k
        {
            last.1 = v;
        } else {
            deduped.push((k, v));
        }
    }

    if deduped.len() <= leaf_cap {
        let mut arr = Vec::with_capacity(deduped.len() * 2);
        for (k, v) in deduped {
            arr.push(PdfObj::Int(k));
            arr.push(v);
        }
        let mut dict = BTreeMap::new();
        dict.insert("Nums".to_string(), PdfObj::Array(arr));
        return writer.alloc(serialize_pdf_obj(&PdfObj::Dict(dict)));
    }

    let mut current_level: Vec<(u32, i64, i64)> = Vec::new();
    for chunk in deduped.chunks(leaf_cap) {
        let min_key = chunk[0].0;
        let max_key = chunk[chunk.len() - 1].0;
        let mut nums_arr = Vec::with_capacity(chunk.len() * 2);
        for (k, v) in chunk {
            nums_arr.push(PdfObj::Int(*k));
            nums_arr.push(v.clone());
        }
        let mut leaf = BTreeMap::new();
        leaf.insert(
            "Limits".to_string(),
            PdfObj::Array(vec![PdfObj::Int(min_key), PdfObj::Int(max_key)]),
        );
        leaf.insert("Nums".to_string(), PdfObj::Array(nums_arr));
        let leaf_id = writer.alloc(serialize_pdf_obj(&PdfObj::Dict(leaf)));
        current_level.push((leaf_id, min_key, max_key));
    }

    while current_level.len() > 1 {
        let is_root_level = current_level.len() <= leaf_cap;
        let mut next_level: Vec<(u32, i64, i64)> = Vec::new();
        for chunk in current_level.chunks(leaf_cap) {
            let min_key = chunk[0].1;
            let max_key = chunk[chunk.len() - 1].2;
            let kids: Vec<PdfObj> = chunk.iter().map(|(id, _, _)| PdfObj::Ref(*id, 0)).collect();
            let mut node = BTreeMap::new();
            node.insert("Kids".to_string(), PdfObj::Array(kids));
            if !is_root_level {
                node.insert(
                    "Limits".to_string(),
                    PdfObj::Array(vec![PdfObj::Int(min_key), PdfObj::Int(max_key)]),
                );
            }
            let node_id = writer.alloc(serialize_pdf_obj(&PdfObj::Dict(node)));
            next_level.push((node_id, min_key, max_key));
        }
        current_level = next_level;
    }

    current_level[0].0
}

/// Collect all `(integer_key, value_obj)` entries in ascending order from a PDF Number Tree.
pub(crate) fn collect_number_tree_entries<'a>(
    doc: &'a PdfDocument,
    node_obj: &'a PdfObj,
) -> Vec<(i64, &'a PdfObj)> {
    let mut visited = HashSet::new();
    let mut out = Vec::new();
    collect_number_tree_inner(doc, node_obj, &mut visited, &mut out, 0);
    out
}

fn collect_number_tree_inner<'a>(
    doc: &'a PdfDocument,
    node_obj: &'a PdfObj,
    visited: &mut HashSet<u32>,
    out: &mut Vec<(i64, &'a PdfObj)>,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    if let Some((id, _)) = node_obj.as_ref()
        && !visited.insert(id)
    {
        return;
    }
    let Some(dict) = doc.resolve(node_obj).and_then(PdfObj::as_dict) else {
        return;
    };
    if let Some(nums) = dict
        .get("Nums")
        .and_then(|n| doc.resolve(n))
        .and_then(PdfObj::as_array)
    {
        for pair in nums.as_chunks::<2>().0 {
            if let Some(k) = doc.resolve(&pair[0]).and_then(PdfObj::as_i64) {
                out.push((k, &pair[1]));
            }
        }
    }
    if let Some(kids) = dict
        .get("Kids")
        .and_then(|k| doc.resolve(k))
        .and_then(PdfObj::as_array)
    {
        for kid in kids {
            collect_number_tree_inner(doc, kid, visited, out, depth + 1);
        }
    }
}

/// Helper to build a mapping from leaf `/Page` indirect object ID to 0-based page index.
pub(crate) fn build_page_id_to_index(doc: &PdfDocument) -> HashMap<u32, usize> {
    collect_page_object_ids(doc)
        .into_iter()
        .enumerate()
        .map(|(idx, id)| (id, idx))
        .collect()
}

/// Format a PDF string literal or UTF-16BE hex string for diagnostic output.
pub(crate) fn format_pdf_ascii_fallback(filename: &str, fallback: &str) -> String {
    let ascii: String = filename
        .chars()
        .map(|c| {
            if (0x21..=0x7E).contains(&(c as u32)) && c != '/' && c != '\\' && c != ':' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if ascii.is_empty() {
        fallback.to_string()
    } else {
        ascii
    }
}

/// Format a PDF date string ensuring `D:YYYYMMDDHHMMSSZ` format.
pub(crate) fn normalize_pdf_date(input: &str) -> String {
    if input.starts_with("D:") {
        return input.to_string();
    }
    let digits: String = input.chars().filter(char::is_ascii_digit).collect();
    if digits.len() >= 14 {
        let mut out = String::with_capacity(17);
        let _ = write!(out, "D:{}Z", &digits[..14]);
        out
    } else {
        DEFAULT_INTERACTIVE_DATE.to_string()
    }
}
