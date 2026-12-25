//! Full PDF 1.7 Annotation Builder (ISO 32000-1 §12.5).
//!
//! Pure-Rust, 100% deterministic, WASM-safe builder supporting:
//! - `Text` sticky notes (including automatic extraction from Hancom HWP memos & hidden comments)
//! - `Highlight`, `Underline`, `Squiggly`, and `StrikeOut` text markup with exact `/QuadPoints`
//!   computed directly from [`TextSourceTable`] selection rectangles
//! - `FreeText` callouts (`/IT /FreeTextCallout`, `/CL` callout knee line, `/LE /OpenArrow`, `/AP`)
//! - `Ink` freehand strokes (`/InkList`, `/BS`, deterministic vector `/AP` stream)
//! - `Stamp` rubber stamps (`Confidential`, `Draft`, `Approved`, etc. with bordered `/AP` stream)
//! - `FileAttachment` annotations (`/FS` `/Filespec` + Flate-compressed `/EmbeddedFile` with MD5 `/CheckSum`)

use crate::error::{Hwp2xError, Result};
use crate::model::{DocumentLossless, Paragraph, RichFieldKind, RichInlineControl};
use crate::paint::text_source::{LogicalPos, SelectionRect, TextSourceTable};
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::crypto::md5;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::fast_fmt::{write_f2, write_f3};
use crate::renderer::pdf_pro::advanced::{collect_page_object_ids, populate_writer_from_doc};
use crate::renderer::pdf_pro::{
    PdfObjectWriter, build_stream_object, pdf_escape_literal, pdf_escape_name, pdf_hex_string,
    pdf_text_string, serialize_pdf_obj, zlib_compress,
};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Paint IR CSS pixel (`96 DPI`) to PDF user-space point (`72 DPI`) scale factor.
pub const PX_TO_PT: f64 = 72.0 / 96.0;

/// Default deterministic PDF date string (ISO 32000-1 §7.9.4).
pub const DEFAULT_ANNOT_DATE: &str = "D:20260101000000Z";

/// ISO 32000-1 Table 165 annotation flag bitmasks (`/F`).
pub mod annot_flags {
    pub const INVISIBLE: u32 = 1 << 0;
    pub const HIDDEN: u32 = 1 << 1;
    pub const PRINT: u32 = 1 << 2;
    pub const NO_ZOOM: u32 = 1 << 3;
    pub const NO_ROTATE: u32 = 1 << 4;
    pub const NO_VIEW: u32 = 1 << 5;
    pub const READ_ONLY: u32 = 1 << 6;
    pub const LOCKED: u32 = 1 << 7;
    pub const TOGGLE_NO_VIEW: u32 = 1 << 8;
    pub const LOCKED_CONTENTS: u32 = 1 << 9;
}

/// Normalized RGB color (`0.0..=1.0`) for PDF annotation `/C` entries and appearance streams.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AnnotColor {
    pub r: f64,
    pub g: f64,
    pub b: f64,
}

impl AnnotColor {
    pub const YELLOW: Self = Self {
        r: 1.0,
        g: 0.92,
        b: 0.23,
    };
    pub const RED: Self = Self {
        r: 0.85,
        g: 0.16,
        b: 0.16,
    };
    pub const GREEN: Self = Self {
        r: 0.15,
        g: 0.62,
        b: 0.28,
    };
    pub const BLUE: Self = Self {
        r: 0.14,
        g: 0.42,
        b: 0.84,
    };
    pub const ORANGE: Self = Self {
        r: 0.94,
        g: 0.52,
        b: 0.12,
    };
    pub const GRAY: Self = Self {
        r: 0.45,
        g: 0.45,
        b: 0.45,
    };

    pub const fn rgb(r: f64, g: f64, b: f64) -> Self {
        Self { r, g, b }
    }

    pub fn from_color_ref(color: ColorRef) -> Self {
        let (r, g, b) = color.to_pdf_rgb();
        Self { r, g, b }
    }

    fn clamped(self) -> (f64, f64, f64) {
        (
            self.r.clamp(0.0, 1.0),
            self.g.clamp(0.0, 1.0),
            self.b.clamp(0.0, 1.0),
        )
    }
}

impl Default for AnnotColor {
    fn default() -> Self {
        Self::YELLOW
    }
}

/// Standard icon names for PDF `/Subtype /Text` sticky notes (ISO 32000-1 Table 172).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextNoteIcon {
    Comment,
    Key,
    #[default]
    Note,
    Help,
    NewParagraph,
    Paragraph,
    Insert,
}

impl TextNoteIcon {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::Comment => "Comment",
            Self::Key => "Key",
            Self::Note => "Note",
            Self::Help => "Help",
            Self::NewParagraph => "NewParagraph",
            Self::Paragraph => "Paragraph",
            Self::Insert => "Insert",
        }
    }
}

/// PDF 1.7 text markup annotation subtypes (ISO 32000-1 Table 179).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextMarkupKind {
    #[default]
    Highlight,
    Underline,
    Squiggly,
    StrikeOut,
}

impl TextMarkupKind {
    pub const fn as_pdf_subtype(self) -> &'static str {
        match self {
            Self::Highlight => "Highlight",
            Self::Underline => "Underline",
            Self::Squiggly => "Squiggly",
            Self::StrikeOut => "StrikeOut",
        }
    }
}

/// Intent value (`/IT`) for `/Subtype /FreeText` annotations (ISO 32000-1 Table 174).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FreeTextIntent {
    FreeText,
    #[default]
    FreeTextCallout,
    FreeTextTypeWriter,
}

impl FreeTextIntent {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::FreeText => "FreeText",
            Self::FreeTextCallout => "FreeTextCallout",
            Self::FreeTextTypeWriter => "FreeTextTypeWriter",
        }
    }
}

/// Configuration for a `/Subtype /FreeText` callout annotation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FreeTextCallout {
    /// Callout leader polyline (`2` or `3` points: `[anchor, knee, box_edge]` in PDF user space).
    pub knee_points: Vec<(f64, f64)>,
    pub intent: FreeTextIntent,
    pub font_size_pt: f64,
    pub border_width: f64,
    /// Optional line-ending style name (e.g. `"OpenArrow"`, `"ClosedArrow"`, `"None"`).
    pub line_ending: Option<String>,
}

impl Default for FreeTextCallout {
    fn default() -> Self {
        Self {
            knee_points: Vec::new(),
            intent: FreeTextIntent::FreeTextCallout,
            font_size_pt: 10.0,
            border_width: 1.0,
            line_ending: Some("OpenArrow".to_string()),
        }
    }
}

/// Standard rubber stamp names (ISO 32000-1 §12.5.6.12).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StampName {
    Approved,
    Experimental,
    NotApproved,
    AsIs,
    Expired,
    NotForPublicRelease,
    Confidential,
    Final,
    Sold,
    Departmental,
    ForComment,
    TopSecret,
    #[default]
    Draft,
    ForPublicRelease,
    Custom(String),
}

impl StampName {
    pub fn as_pdf_name(&self) -> &str {
        match self {
            Self::Approved => "Approved",
            Self::Experimental => "Experimental",
            Self::NotApproved => "NotApproved",
            Self::AsIs => "AsIs",
            Self::Expired => "Expired",
            Self::NotForPublicRelease => "NotForPublicRelease",
            Self::Confidential => "Confidential",
            Self::Final => "Final",
            Self::Sold => "Sold",
            Self::Departmental => "Departmental",
            Self::ForComment => "ForComment",
            Self::TopSecret => "TopSecret",
            Self::Draft => "Draft",
            Self::ForPublicRelease => "ForPublicRelease",
            Self::Custom(name) => name.as_str(),
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            Self::Approved => "APPROVED".to_string(),
            Self::Experimental => "EXPERIMENTAL".to_string(),
            Self::NotApproved => "NOT APPROVED".to_string(),
            Self::AsIs => "AS IS".to_string(),
            Self::Expired => "EXPIRED".to_string(),
            Self::NotForPublicRelease => "NOT FOR PUBLIC RELEASE".to_string(),
            Self::Confidential => "CONFIDENTIAL".to_string(),
            Self::Final => "FINAL".to_string(),
            Self::Sold => "SOLD".to_string(),
            Self::Departmental => "DEPARTMENTAL".to_string(),
            Self::ForComment => "FOR COMMENT".to_string(),
            Self::TopSecret => "TOP SECRET".to_string(),
            Self::Draft => "DRAFT".to_string(),
            Self::ForPublicRelease => "FOR PUBLIC RELEASE".to_string(),
            Self::Custom(name) => name.to_uppercase(),
        }
    }
}

/// Standard icon names for `/Subtype /FileAttachment` annotations (ISO 32000-1 Table 184).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FileAttachmentIcon {
    Graph,
    PushPin,
    #[default]
    Paperclip,
    Tag,
}

impl FileAttachmentIcon {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::Graph => "Graph",
            Self::PushPin => "PushPin",
            Self::Paperclip => "Paperclip",
            Self::Tag => "Tag",
        }
    }
}

/// Specific PDF 1.7 annotation subtype payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AnnotationKind {
    /// `/Subtype /Text` sticky note.
    Text { icon: TextNoteIcon, open: bool },
    /// `/Subtype /Highlight`, `/Underline`, `/Squiggly`, or `/StrikeOut` with `/QuadPoints`.
    TextMarkup {
        kind: TextMarkupKind,
        /// Each quad is `[x1, y1, x2, y2, x3, y3, x4, y4]` in PDF user space
        /// (top-left, top-right, bottom-left, bottom-right per ISO 32000-1 §12.5.6.10).
        quad_points: Vec<[f64; 8]>,
    },
    /// `/Subtype /FreeText` callout box.
    FreeText { callout: FreeTextCallout },
    /// `/Subtype /Ink` freehand polyline strokes.
    Ink {
        strokes: Vec<Vec<(f64, f64)>>,
        line_width: f64,
    },
    /// `/Subtype /Stamp` rubber stamp.
    Stamp { name: StampName },
    /// `/Subtype /FileAttachment` embedded file annotation.
    FileAttachment {
        filename: String,
        mime_type: String,
        description: String,
        data: Vec<u8>,
        icon: FileAttachmentIcon,
    },
}

/// Complete PDF 1.7 annotation specification targeting a 0-based page index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfAnnotation {
    pub page_index: usize,
    /// Bounding rectangle `[llx, lly, urx, ury]` in PDF bottom-left user space points.
    pub rect: [f64; 4],
    pub contents: String,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub modified_date: String,
    pub creation_date: String,
    pub color: Option<AnnotColor>,
    pub opacity: Option<f64>,
    pub flags: u32,
    pub unique_name: Option<String>,
    pub kind: AnnotationKind,
}

impl PdfAnnotation {
    pub fn new(page_index: usize, rect: [f64; 4], kind: AnnotationKind) -> Self {
        Self {
            page_index,
            rect: normalize_rect(rect),
            contents: String::new(),
            author: None,
            subject: None,
            modified_date: DEFAULT_ANNOT_DATE.to_string(),
            creation_date: DEFAULT_ANNOT_DATE.to_string(),
            color: Some(AnnotColor::YELLOW),
            opacity: None,
            flags: annot_flags::PRINT,
            unique_name: None,
            kind,
        }
    }

    pub fn with_contents(mut self, contents: impl Into<String>) -> Self {
        self.contents = contents.into();
        self
    }

    pub fn with_author(mut self, author: impl Into<String>) -> Self {
        let s = author.into();
        self.author = (!s.is_empty()).then_some(s);
        self
    }

    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        let s = subject.into();
        self.subject = (!s.is_empty()).then_some(s);
        self
    }

    pub fn with_color(mut self, color: AnnotColor) -> Self {
        self.color = Some(color);
        self
    }

    pub fn with_opacity(mut self, opacity: f64) -> Self {
        self.opacity = Some(opacity.clamp(0.0, 1.0));
        self
    }

    pub fn with_flags(mut self, flags: u32) -> Self {
        self.flags = flags;
        self
    }

    pub fn with_unique_name(mut self, name: impl Into<String>) -> Self {
        let s = name.into();
        self.unique_name = (!s.is_empty()).then_some(s);
        self
    }
}

/// Convert a top-left Paint IR rectangle `(x, y, width, height)` in CSS px (`96 DPI`)
/// to a PDF bottom-left `[llx, lly, urx, ury]` rectangle in points (`72 DPI`).
pub fn rect_from_top_left_px(
    x_px: f64,
    y_px: f64,
    width_px: f64,
    height_px: f64,
    page_height_pt: f64,
) -> [f64; 4] {
    rect_from_top_left_scaled(x_px, y_px, width_px, height_px, page_height_pt, PX_TO_PT)
}

/// Convert a top-left rectangle using an explicit scale factor (`PX_TO_PT` for px, `1.0` for pt).
pub fn rect_from_top_left_scaled(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    page_height_pt: f64,
    scale: f64,
) -> [f64; 4] {
    let llx = x * scale;
    let urx = (x + width.max(0.0)) * scale;
    let ury = page_height_pt - (y * scale);
    let lly = page_height_pt - ((y + height.max(0.0)) * scale);
    normalize_rect([llx, lly, urx, ury])
}

/// Convert a [`SelectionRect`] from [`TextSourceTable`] into an ISO 32000-1 §12.5.6.10
/// 8-coordinate `/QuadPoints` array `[x1, y2, x2, y2, x1, y1, x2, y1]` (top-left, top-right,
/// bottom-left, bottom-right) in PDF user-space points.
pub fn selection_rect_to_quad_points(rect: &SelectionRect, page_height_pt: f64) -> [f64; 8] {
    selection_rect_to_quad_points_scaled(rect, page_height_pt, PX_TO_PT)
}

/// Convert a [`SelectionRect`] into `/QuadPoints` using a custom coordinate scale (`scale`).
pub fn selection_rect_to_quad_points_scaled(
    rect: &SelectionRect,
    page_height_pt: f64,
    scale: f64,
) -> [f64; 8] {
    let [x1, y1, x2, y2] = rect_from_top_left_scaled(
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        page_height_pt,
        scale,
    );
    // Adobe / PDF 1.7 QuadPoints ordering: UL, UR, LL, LR
    [x1, y2, x2, y2, x1, y1, x2, y1]
}

/// Compute the tight bounding `/Rect [llx, lly, urx, ury]` covering a slice of `/QuadPoints`.
pub fn bounding_rect_from_quads(quads: &[[f64; 8]]) -> [f64; 4] {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for q in quads {
        for pair in q.as_chunks::<2>().0 {
            let (x, y) = (pair[0], pair[1]);
            if x.is_finite() && y.is_finite() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !min_x.is_finite() {
        return [0.0, 0.0, 0.0, 0.0];
    }
    [min_x, min_y, max_x, max_y]
}

/// Compute the tight bounding `/Rect` covering a list of ink strokes, inflated by `pad`.
pub fn bounding_rect_from_strokes(strokes: &[Vec<(f64, f64)>], pad: f64) -> [f64; 4] {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for stroke in strokes {
        for &(x, y) in stroke {
            if x.is_finite() && y.is_finite() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !min_x.is_finite() {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let p = pad.max(0.0);
    [min_x - p, min_y - p, max_x + p, max_y + p]
}

fn normalize_rect(r: [f64; 4]) -> [f64; 4] {
    let x0 = if r[0].is_finite() { r[0] } else { 0.0 };
    let y0 = if r[1].is_finite() { r[1] } else { 0.0 };
    let x1 = if r[2].is_finite() { r[2] } else { 0.0 };
    let y1 = if r[3].is_finite() { r[3] } else { 0.0 };
    [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]
}

/// Fluent builder for assembling PDF 1.7 annotations and injecting them into PDFs.
#[derive(Debug, Clone, Default)]
pub struct AnnotationBuilder {
    annotations: Vec<PdfAnnotation>,
}

impl AnnotationBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.annotations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.annotations.is_empty()
    }

    pub fn annotations(&self) -> &[PdfAnnotation] {
        &self.annotations
    }

    pub fn into_annotations(self) -> Vec<PdfAnnotation> {
        self.annotations
    }

    pub fn add(&mut self, annotation: PdfAnnotation) -> &mut Self {
        self.annotations.push(annotation);
        self
    }

    /// Add a `/Subtype /Text` sticky note annotation.
    pub fn add_sticky_note(
        &mut self,
        page_index: usize,
        rect: [f64; 4],
        author: impl Into<String>,
        contents: impl Into<String>,
    ) -> &mut Self {
        let annot = PdfAnnotation::new(
            page_index,
            rect,
            AnnotationKind::Text {
                icon: TextNoteIcon::Note,
                open: false,
            },
        )
        .with_author(author)
        .with_contents(contents)
        .with_color(AnnotColor::YELLOW);
        self.annotations.push(annot);
        self
    }

    /// Add text markup annotations (`Highlight`/`Underline`/`Squiggly`/`StrikeOut`) spanning
    /// logical range `[start, end)` using exact `/QuadPoints` from [`TextSourceTable`].
    ///
    /// Returns the number of per-page annotations created (multi-page ranges produce one
    /// annotation per spanned page).
    #[allow(clippy::too_many_arguments)]
    pub fn add_text_markup_from_table(
        &mut self,
        table: &TextSourceTable,
        start: LogicalPos,
        end: LogicalPos,
        page_heights_pt: &[f64],
        kind: TextMarkupKind,
        color: AnnotColor,
        author: Option<&str>,
        contents: &str,
    ) -> usize {
        let rects = table.selection_rects(start, end);
        if rects.is_empty() {
            return 0;
        }
        let mut by_page: BTreeMap<usize, Vec<[f64; 8]>> = BTreeMap::new();
        for sr in &rects {
            let page_h = page_heights_pt.get(sr.page_idx).copied().unwrap_or(841.89);
            let quad = selection_rect_to_quad_points(sr, page_h);
            by_page.entry(sr.page_idx).or_default().push(quad);
        }
        let mut created = 0usize;
        for (page_idx, quads) in by_page {
            let bbox = bounding_rect_from_quads(&quads);
            let mut annot = PdfAnnotation::new(
                page_idx,
                bbox,
                AnnotationKind::TextMarkup {
                    kind,
                    quad_points: quads,
                },
            )
            .with_color(color)
            .with_contents(contents);
            if let Some(a) = author {
                annot = annot.with_author(a);
            }
            self.annotations.push(annot);
            created += 1;
        }
        created
    }

    /// Add a text markup annotation directly from precomputed PDF-space `/QuadPoints`.
    pub fn add_text_markup_quads(
        &mut self,
        page_index: usize,
        kind: TextMarkupKind,
        quad_points: Vec<[f64; 8]>,
        color: AnnotColor,
        author: Option<&str>,
        contents: impl Into<String>,
    ) -> &mut Self {
        let bbox = bounding_rect_from_quads(&quad_points);
        let mut annot = PdfAnnotation::new(
            page_index,
            bbox,
            AnnotationKind::TextMarkup { kind, quad_points },
        )
        .with_color(color)
        .with_contents(contents);
        if let Some(a) = author {
            annot = annot.with_author(a);
        }
        self.annotations.push(annot);
        self
    }

    /// Add a `/Subtype /FreeText` callout annotation with leader knee polyline (`/CL`).
    pub fn add_freetext_callout(
        &mut self,
        page_index: usize,
        rect: [f64; 4],
        knee_points: Vec<(f64, f64)>,
        contents: impl Into<String>,
        color: AnnotColor,
    ) -> &mut Self {
        let intent = if knee_points.len() >= 2 {
            FreeTextIntent::FreeTextCallout
        } else {
            FreeTextIntent::FreeText
        };
        let mut bbox = normalize_rect(rect);
        for &(kx, ky) in &knee_points {
            if kx.is_finite() && ky.is_finite() {
                bbox[0] = bbox[0].min(kx);
                bbox[1] = bbox[1].min(ky);
                bbox[2] = bbox[2].max(kx);
                bbox[3] = bbox[3].max(ky);
            }
        }
        let annot = PdfAnnotation::new(
            page_index,
            bbox,
            AnnotationKind::FreeText {
                callout: FreeTextCallout {
                    knee_points,
                    intent,
                    ..FreeTextCallout::default()
                },
            },
        )
        .with_color(color)
        .with_contents(contents);
        self.annotations.push(annot);
        self
    }

    /// Add an `/Subtype /Ink` freehand stroke annotation.
    pub fn add_ink(
        &mut self,
        page_index: usize,
        strokes: Vec<Vec<(f64, f64)>>,
        color: AnnotColor,
        line_width: f64,
        contents: impl Into<String>,
    ) -> &mut Self {
        let lw = line_width.clamp(0.25, 32.0);
        let bbox = bounding_rect_from_strokes(&strokes, lw.max(2.0));
        let annot = PdfAnnotation::new(
            page_index,
            bbox,
            AnnotationKind::Ink {
                strokes,
                line_width: lw,
            },
        )
        .with_color(color)
        .with_contents(contents);
        self.annotations.push(annot);
        self
    }

    /// Add a `/Subtype /Stamp` rubber stamp annotation (`Confidential`, `Draft`, `Approved`, etc.).
    pub fn add_stamp(
        &mut self,
        page_index: usize,
        rect: [f64; 4],
        name: StampName,
        color: AnnotColor,
    ) -> &mut Self {
        let label = name.display_label();
        let annot = PdfAnnotation::new(page_index, rect, AnnotationKind::Stamp { name })
            .with_color(color)
            .with_contents(label);
        self.annotations.push(annot);
        self
    }

    /// Add a `/Subtype /FileAttachment` annotation carrying an embedded file stream.
    pub fn add_file_attachment(
        &mut self,
        page_index: usize,
        rect: [f64; 4],
        filename: impl Into<String>,
        mime_type: impl Into<String>,
        data: Vec<u8>,
        description: impl Into<String>,
    ) -> &mut Self {
        let desc = description.into();
        let annot = PdfAnnotation::new(
            page_index,
            rect,
            AnnotationKind::FileAttachment {
                filename: filename.into(),
                mime_type: mime_type.into(),
                description: desc.clone(),
                data,
                icon: FileAttachmentIcon::Paperclip,
            },
        )
        .with_color(AnnotColor::BLUE)
        .with_contents(desc);
        self.annotations.push(annot);
        self
    }

    /// Extract HWP memos (`MemoEntry` / `RichFieldKind::Memo`), hidden comments (`HiddenComment`),
    /// and highlighter markpen spans (`MarkpenMark`) from a [`DocumentLossless`] and convert them
    /// into PDF `Text` sticky notes and `Highlight` markup annotations.
    ///
    /// When `text_table` is provided, sticky notes are anchored at the paragraph's rendered visual
    /// line and markpen highlights receive exact `/QuadPoints`.
    pub fn add_from_hwp_lossless(
        &mut self,
        lossless: &DocumentLossless,
        text_table: Option<&TextSourceTable>,
        page_heights_pt: &[f64],
    ) -> usize {
        let mut added = 0usize;
        let mut margin_slot = 0usize;

        for (&(sec_idx, para_idx), ext) in &lossless.paragraph_exts {
            let anchor = text_table
                .and_then(|tbl| tbl.lookup_logical(LogicalPos::new(sec_idx, para_idx, 0)));
            let page_idx = anchor.map_or(0, |b| b.page_idx);
            let page_h = page_heights_pt.get(page_idx).copied().unwrap_or(841.89);

            let mut next_note_rect = || -> [f64; 4] {
                let rect = if let Some(b) = anchor {
                    let y_top_pt = page_h - (b.y * PX_TO_PT);
                    let x_right_pt = ((b.x + b.width) * PX_TO_PT + 8.0).min(560.0);
                    [
                        x_right_pt,
                        (y_top_pt - 20.0).max(18.0),
                        x_right_pt + 20.0,
                        y_top_pt.max(38.0),
                    ]
                } else {
                    let y = (page_h - 72.0 - (margin_slot as f64) * 28.0).max(36.0);
                    [540.0, y, 560.0, y + 20.0]
                };
                margin_slot += 1;
                rect
            };

            // 1. Rich inline controls: Memos & Hidden Comments
            for ctrl in &ext.rich_controls {
                match ctrl {
                    RichInlineControl::Memo(memo) => {
                        let body = join_paragraphs_text(&memo.paragraphs);
                        let rect = next_note_rect();
                        let mut annot = PdfAnnotation::new(
                            page_idx,
                            rect,
                            AnnotationKind::Text {
                                icon: TextNoteIcon::Note,
                                open: false,
                            },
                        )
                        .with_contents(body)
                        .with_author(if memo.author.is_empty() {
                            "HWP Memo".to_string()
                        } else {
                            memo.author.clone()
                        })
                        .with_subject(format!("Memo #{}", memo.number))
                        .with_color(AnnotColor::YELLOW);
                        if !memo.timestamp.is_empty() {
                            annot.modified_date =
                                crate::renderer::pdf_pro::advanced::iso8601_to_pdf_date(
                                    &memo.timestamp,
                                );
                        }
                        self.annotations.push(annot);
                        added += 1;
                    }
                    RichInlineControl::HiddenComment(comment) => {
                        let body = join_paragraphs_text(&comment.paragraphs);
                        let rect = next_note_rect();
                        let annot = PdfAnnotation::new(
                            page_idx,
                            rect,
                            AnnotationKind::Text {
                                icon: TextNoteIcon::Comment,
                                open: false,
                            },
                        )
                        .with_contents(body)
                        .with_author("Editor")
                        .with_subject("Hidden Comment")
                        .with_color(AnnotColor::ORANGE);
                        self.annotations.push(annot);
                        added += 1;
                    }
                    RichInlineControl::Field(field)
                        if field.kind == RichFieldKind::Memo
                            || !field.memo_paragraphs.is_empty() =>
                    {
                        let body = if !field.memo_paragraphs.is_empty() {
                            join_paragraphs_text(&field.memo_paragraphs)
                        } else {
                            field.text.clone()
                        };
                        let rect = next_note_rect();
                        let annot = PdfAnnotation::new(
                            page_idx,
                            rect,
                            AnnotationKind::Text {
                                icon: TextNoteIcon::Note,
                                open: false,
                            },
                        )
                        .with_contents(body)
                        .with_author(if field.name.is_empty() {
                            "Memo Field".to_string()
                        } else {
                            field.name.clone()
                        })
                        .with_subject("HWP Field Memo")
                        .with_color(AnnotColor::YELLOW);
                        self.annotations.push(annot);
                        added += 1;
                    }
                    _ => {}
                }
            }

            // 2. Highlighter / Markpen spans -> /Subtype /Highlight with exact /QuadPoints
            if let Some(tbl) = text_table {
                for mark in &ext.markpen_marks {
                    if mark.end <= mark.start {
                        continue;
                    }
                    let start = LogicalPos::new(sec_idx, para_idx, mark.start as usize);
                    let end = LogicalPos::new(sec_idx, para_idx, mark.end as usize);
                    let color = AnnotColor::from_color_ref(mark.color);
                    let created = self.add_text_markup_from_table(
                        tbl,
                        start,
                        end,
                        page_heights_pt,
                        TextMarkupKind::Highlight,
                        color,
                        None,
                        "",
                    );
                    added += created;
                }
            }
        }

        added
    }

    /// Emit all annotations into `writer` (allocating any `/AP` streams and `/Filespec` +
    /// `/EmbeddedFile` streams as needed), returning per-page annotation object IDs.
    pub fn emit_for_writer(&self, writer: &mut PdfObjectWriter, page_ids: &[u32]) -> Vec<Vec<u32>> {
        let mut per_page: Vec<Vec<u32>> = vec![Vec::new(); page_ids.len()];
        if page_ids.is_empty() {
            return per_page;
        }

        // Lazy shared Helvetica font object for FreeText / Stamp appearance streams
        let mut ap_font_id: Option<u32> = None;

        for (seq_idx, annot) in self.annotations.iter().enumerate() {
            if annot.page_index >= page_ids.len() {
                continue;
            }
            let page_obj_id = page_ids[annot.page_index];
            let annot_id =
                emit_single_annotation(writer, annot, page_obj_id, seq_idx, &mut ap_font_id);
            per_page[annot.page_index].push(annot_id);
        }

        per_page
    }

    /// Inject all built annotations into an existing PDF byte buffer, preserving all existing
    /// pages, content streams, structure trees, and existing `/Annots` entries.
    pub fn inject_into_pdf(&self, pdf_bytes: &[u8]) -> Result<Vec<u8>> {
        inject_annotations_into_pdf(pdf_bytes, &self.annotations)
    }
}

/// Inject a slice of [`PdfAnnotation`] items into an existing PDF byte stream.
pub fn inject_annotations_into_pdf(
    pdf_bytes: &[u8],
    annotations: &[PdfAnnotation],
) -> Result<Vec<u8>> {
    let mut doc = PdfDocument::parse(pdf_bytes, &PdfResourceProfile::standard())?;
    let root_ref = doc
        .trailer
        .get("Root")
        .and_then(PdfObj::as_ref)
        .ok_or_else(|| Hwp2xError::InvalidFormat("PDF missing /Root catalog".to_string()))?;
    let info_ref = doc.trailer.get("Info").and_then(PdfObj::as_ref);
    let page_ids = collect_page_object_ids(&doc);
    if page_ids.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "PDF contains no /Page objects to attach annotations".to_string(),
        ));
    }

    let mut writer = populate_writer_from_doc(&doc);
    let builder = AnnotationBuilder {
        annotations: annotations.to_vec(),
    };
    let per_page_annots = builder.emit_for_writer(&mut writer, &page_ids);

    // Append new annotation references to each page's `/Annots` array (preserving existing entries).
    for (p_idx, new_ids) in per_page_annots.into_iter().enumerate() {
        if new_ids.is_empty() {
            continue;
        }
        let page_id = page_ids[p_idx];
        let mut existing: Vec<PdfObj> = doc
            .objects
            .get(&page_id)
            .and_then(PdfObj::as_dict)
            .and_then(|d| d.get("Annots"))
            .and_then(|a| doc.resolve(a))
            .and_then(PdfObj::as_array)
            .map(ToOwned::to_owned)
            .unwrap_or_default();
        for aid in new_ids {
            existing.push(PdfObj::Ref(aid, 0));
        }
        if let Some(PdfObj::Dict(page_dict)) = doc.objects.get_mut(&page_id) {
            page_dict.insert("Annots".to_string(), PdfObj::Array(existing));
            writer.set_slot(page_id, serialize_pdf_obj(&PdfObj::Dict(page_dict.clone())));
        }
    }

    let mut extra_trailer = BTreeMap::new();
    if let Some((iid, igen)) = info_ref {
        extra_trailer.insert("Info".to_string(), format!("{iid} {igen} R"));
    }

    Ok(writer.finish("1.7", root_ref.0, None, &extra_trailer, true))
}

fn emit_single_annotation(
    writer: &mut PdfObjectWriter,
    annot: &PdfAnnotation,
    page_obj_id: u32,
    seq_idx: usize,
    ap_font_id: &mut Option<u32>,
) -> u32 {
    let mut ensure_ap_font = |w: &mut PdfObjectWriter| -> u32 {
        if let Some(fid) = *ap_font_id {
            fid
        } else {
            let fid = w.alloc(
                b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
                    .to_vec(),
            );
            *ap_font_id = Some(fid);
            fid
        }
    };

    let [llx, lly, urx, ury] = normalize_rect(annot.rect);
    let mut d = String::with_capacity(384);
    d.push_str("<< /Type /Annot ");

    match &annot.kind {
        AnnotationKind::Text { icon, open } => {
            let _ = write!(
                d,
                "/Subtype /Text /Name /{} /Open {} ",
                icon.as_pdf_name(),
                if *open { "true" } else { "false" }
            );
        }
        AnnotationKind::TextMarkup { kind, quad_points } => {
            let _ = write!(d, "/Subtype /{} /QuadPoints [", kind.as_pdf_subtype());
            for (qi, quad) in quad_points.iter().enumerate() {
                for (ci, &val) in quad.iter().enumerate() {
                    if qi > 0 || ci > 0 {
                        d.push(' ');
                    }
                    write_f2(&mut d, val);
                }
            }
            d.push_str("] ");
        }
        AnnotationKind::FreeText { callout } => {
            let color = annot.color.unwrap_or(AnnotColor::BLUE);
            let (r, g, b) = color.clamped();
            let font_sz = callout.font_size_pt.clamp(6.0, 48.0);
            let mut da = String::with_capacity(64);
            da.push_str("/Helv ");
            write_f2(&mut da, font_sz);
            da.push_str(" Tf ");
            write_f3(&mut da, r);
            da.push(' ');
            write_f3(&mut da, g);
            da.push(' ');
            write_f3(&mut da, b);
            da.push_str(" rg");

            let _ = write!(
                d,
                "/Subtype /FreeText /IT /{} /DA {} /BS << /W ",
                callout.intent.as_pdf_name(),
                pdf_escape_literal(&da)
            );
            write_f2(&mut d, callout.border_width.max(0.5));
            d.push_str(" /S /S >> ");

            if callout.knee_points.len() >= 2 {
                d.push_str("/CL [");
                for (i, &(x, y)) in callout.knee_points.iter().enumerate() {
                    if i > 0 {
                        d.push(' ');
                    }
                    write_f2(&mut d, x);
                    d.push(' ');
                    write_f2(&mut d, y);
                }
                d.push_str("] ");
                if let Some(le) = &callout.line_ending {
                    let _ = write!(d, "/LE /{} ", pdf_escape_name(le));
                }
            }

            let fid = ensure_ap_font(writer);
            let ap_id = emit_freetext_appearance(
                writer,
                [llx, lly, urx, ury],
                callout,
                &annot.contents,
                color,
                fid,
            );
            let _ = write!(d, "/AP << /N {ap_id} 0 R >> ");
        }
        AnnotationKind::Ink {
            strokes,
            line_width,
        } => {
            let color = annot.color.unwrap_or(AnnotColor::RED);
            d.push_str("/Subtype /Ink /InkList [");
            for (si, stroke) in strokes.iter().enumerate() {
                if si > 0 {
                    d.push(' ');
                }
                d.push('[');
                for (pi, &(x, y)) in stroke.iter().enumerate() {
                    if pi > 0 {
                        d.push(' ');
                    }
                    write_f2(&mut d, x);
                    d.push(' ');
                    write_f2(&mut d, y);
                }
                d.push(']');
            }
            d.push_str("] /BS << /W ");
            write_f2(&mut d, line_width.clamp(0.25, 32.0));
            d.push_str(" /S /S >> ");

            let ap_id = emit_ink_appearance(
                writer,
                [llx, lly, urx, ury],
                strokes,
                color,
                line_width.clamp(0.25, 32.0),
            );
            let _ = write!(d, "/AP << /N {ap_id} 0 R >> ");
        }
        AnnotationKind::Stamp { name } => {
            let color = annot.color.unwrap_or(AnnotColor::RED);
            let _ = write!(
                d,
                "/Subtype /Stamp /Name /{} ",
                pdf_escape_name(name.as_pdf_name())
            );
            let fid = ensure_ap_font(writer);
            let ap_id = emit_stamp_appearance(
                writer,
                [llx, lly, urx, ury],
                &name.display_label(),
                color,
                fid,
            );
            let _ = write!(d, "/AP << /N {ap_id} 0 R >> ");
        }
        AnnotationKind::FileAttachment {
            filename,
            mime_type,
            description,
            data,
            icon,
        } => {
            let fs_id = emit_attachment_filespec(
                writer,
                filename,
                mime_type,
                description,
                data,
                &annot.modified_date,
            );
            let _ = write!(
                d,
                "/Subtype /FileAttachment /Name /{} /FS {fs_id} 0 R ",
                icon.as_pdf_name()
            );
        }
    }

    // Common annotation dictionary fields
    d.push_str("/Rect [");
    write_f2(&mut d, llx);
    d.push(' ');
    write_f2(&mut d, lly);
    d.push(' ');
    write_f2(&mut d, urx);
    d.push(' ');
    write_f2(&mut d, ury);
    let _ = write!(d, "] /P {page_obj_id} 0 R /F {} ", annot.flags);

    if !annot.contents.is_empty() {
        let _ = write!(d, "/Contents {} ", pdf_text_string(&annot.contents));
    }
    if let Some(author) = &annot.author {
        let _ = write!(d, "/T {} ", pdf_text_string(author));
    }
    if let Some(subject) = &annot.subject {
        let _ = write!(d, "/Subj {} ", pdf_text_string(subject));
    }
    if !annot.modified_date.is_empty() {
        let _ = write!(d, "/M {} ", pdf_escape_literal(&annot.modified_date));
    }
    if !annot.creation_date.is_empty() {
        let _ = write!(
            d,
            "/CreationDate {} ",
            pdf_escape_literal(&annot.creation_date)
        );
    }
    if let Some(color) = annot.color {
        let (r, g, b) = color.clamped();
        d.push_str("/C [");
        write_f3(&mut d, r);
        d.push(' ');
        write_f3(&mut d, g);
        d.push(' ');
        write_f3(&mut d, b);
        d.push_str("] ");
    }
    if let Some(ca) = annot.opacity {
        d.push_str("/CA ");
        write_f3(&mut d, ca.clamp(0.0, 1.0));
        d.push(' ');
    }
    let nm = annot
        .unique_name
        .clone()
        .unwrap_or_else(|| format!("hwp2x-annot-{}-{}", annot.page_index + 1, seq_idx + 1));
    let _ = write!(d, "/NM {} >>", pdf_escape_literal(&nm));

    writer.alloc(d.into_bytes())
}

fn emit_freetext_appearance(
    writer: &mut PdfObjectWriter,
    rect: [f64; 4],
    callout: &FreeTextCallout,
    contents: &str,
    color: AnnotColor,
    font_id: u32,
) -> u32 {
    let w = (rect[2] - rect[0]).max(12.0);
    let h = (rect[3] - rect[1]).max(12.0);
    let (r, g, b) = color.clamped();
    let lw = callout.border_width.clamp(0.5, 6.0);
    let mut s = String::with_capacity(256);
    s.push_str("q 1 1 0.96 rg ");
    write_f3(&mut s, r);
    s.push(' ');
    write_f3(&mut s, g);
    s.push(' ');
    write_f3(&mut s, b);
    s.push_str(" RG ");
    write_f2(&mut s, lw);
    s.push_str(" w ");
    write_f2(&mut s, lw * 0.5);
    s.push(' ');
    write_f2(&mut s, lw * 0.5);
    s.push(' ');
    write_f2(&mut s, (w - lw).max(2.0));
    s.push(' ');
    write_f2(&mut s, (h - lw).max(2.0));
    s.push_str(" re B ");

    if callout.knee_points.len() >= 2 {
        for (i, &(x, y)) in callout.knee_points.iter().enumerate() {
            write_f2(&mut s, x - rect[0]);
            s.push(' ');
            write_f2(&mut s, y - rect[1]);
            s.push_str(if i == 0 { " m " } else { " l " });
        }
        s.push_str("S ");
    }

    let safe = sanitize_ascii_appearance(contents);
    if !safe.is_empty() {
        let fs = callout.font_size_pt.clamp(6.0, 24.0);
        s.push_str("BT ");
        write_f3(&mut s, r);
        s.push(' ');
        write_f3(&mut s, g);
        s.push(' ');
        write_f3(&mut s, b);
        s.push_str(" rg /F1 ");
        write_f2(&mut s, fs);
        s.push_str(" Tf 4.00 ");
        write_f2(&mut s, (h - fs - 4.0).max(3.0));
        s.push_str(" Td ");
        s.push_str(&pdf_escape_literal(&safe));
        s.push_str(" Tj ET ");
    }
    s.push('Q');

    let mut dict = String::with_capacity(192);
    dict.push_str("<< /Type /XObject /Subtype /Form /BBox [0 0 ");
    write_f2(&mut dict, w);
    dict.push(' ');
    write_f2(&mut dict, h);
    let _ = write!(
        dict,
        "] /Resources << /Font << /F1 {font_id} 0 R >> >> /Length {} >>",
        s.len()
    );
    writer.alloc(build_stream_object(&dict, s.as_bytes()))
}

fn emit_ink_appearance(
    writer: &mut PdfObjectWriter,
    rect: [f64; 4],
    strokes: &[Vec<(f64, f64)>],
    color: AnnotColor,
    line_width: f64,
) -> u32 {
    let w = (rect[2] - rect[0]).max(4.0);
    let h = (rect[3] - rect[1]).max(4.0);
    let (r, g, b) = color.clamped();
    let mut s = String::with_capacity(256);
    s.push_str("q 1 J 1 j ");
    write_f3(&mut s, r);
    s.push(' ');
    write_f3(&mut s, g);
    s.push(' ');
    write_f3(&mut s, b);
    s.push_str(" RG ");
    write_f2(&mut s, line_width);
    s.push_str(" w ");
    for stroke in strokes {
        if stroke.is_empty() {
            continue;
        }
        for (i, &(x, y)) in stroke.iter().enumerate() {
            write_f2(&mut s, x - rect[0]);
            s.push(' ');
            write_f2(&mut s, y - rect[1]);
            s.push_str(if i == 0 { " m " } else { " l " });
        }
        s.push_str("S ");
    }
    s.push('Q');

    let mut dict = String::with_capacity(144);
    dict.push_str("<< /Type /XObject /Subtype /Form /BBox [0 0 ");
    write_f2(&mut dict, w);
    dict.push(' ');
    write_f2(&mut dict, h);
    let _ = write!(dict, "] /Length {} >>", s.len());
    writer.alloc(build_stream_object(&dict, s.as_bytes()))
}

fn emit_stamp_appearance(
    writer: &mut PdfObjectWriter,
    rect: [f64; 4],
    label: &str,
    color: AnnotColor,
    font_id: u32,
) -> u32 {
    let w = (rect[2] - rect[0]).max(40.0);
    let h = (rect[3] - rect[1]).max(18.0);
    let (r, g, b) = color.clamped();
    let safe = sanitize_ascii_appearance(label);
    let fs = (h * 0.45).clamp(8.0, 22.0);
    let est_text_w = (safe.len() as f64) * fs * 0.58;
    let tx = ((w - est_text_w) * 0.5).max(6.0);
    let ty = ((h - fs) * 0.5 + fs * 0.15).max(4.0);

    let mut s = String::with_capacity(256);
    s.push_str("q ");
    write_f3(&mut s, r);
    s.push(' ');
    write_f3(&mut s, g);
    s.push(' ');
    write_f3(&mut s, b);
    s.push_str(" RG 2.00 w 2.00 2.00 ");
    write_f2(&mut s, (w - 4.0).max(4.0));
    s.push(' ');
    write_f2(&mut s, (h - 4.0).max(4.0));
    s.push_str(" re S BT ");
    write_f3(&mut s, r);
    s.push(' ');
    write_f3(&mut s, g);
    s.push(' ');
    write_f3(&mut s, b);
    s.push_str(" rg /F1 ");
    write_f2(&mut s, fs);
    s.push_str(" Tf ");
    write_f2(&mut s, tx);
    s.push(' ');
    write_f2(&mut s, ty);
    s.push_str(" Td ");
    s.push_str(&pdf_escape_literal(&safe));
    s.push_str(" Tj ET Q");

    let mut dict = String::with_capacity(192);
    dict.push_str("<< /Type /XObject /Subtype /Form /BBox [0 0 ");
    write_f2(&mut dict, w);
    dict.push(' ');
    write_f2(&mut dict, h);
    let _ = write!(
        dict,
        "] /Resources << /Font << /F1 {font_id} 0 R >> >> /Length {} >>",
        s.len()
    );
    writer.alloc(build_stream_object(&dict, s.as_bytes()))
}

fn emit_attachment_filespec(
    writer: &mut PdfObjectWriter,
    filename: &str,
    mime_type: &str,
    description: &str,
    data: &[u8],
    mod_date: &str,
) -> u32 {
    let checksum = md5(data);
    let compressed = zlib_compress(data);
    let subtype_escaped = pdf_escape_name(if mime_type.is_empty() {
        "application/octet-stream"
    } else {
        mime_type
    });
    let date_str = if mod_date.is_empty() {
        DEFAULT_ANNOT_DATE
    } else {
        mod_date
    };

    let ef_dict = format!(
        "<< /Type /EmbeddedFile /Subtype /{subtype_escaped} /Filter /FlateDecode /Params << /Size {} /CheckSum {} /CreationDate {} /ModDate {} >> /Length {} >>",
        data.len(),
        pdf_hex_string(&checksum),
        pdf_escape_literal(date_str),
        pdf_escape_literal(date_str),
        compressed.len()
    );
    let ef_id = writer.alloc(build_stream_object(&ef_dict, &compressed));

    let ascii_name = sanitize_ascii_filename(filename);
    let mut fs = format!(
        "<< /Type /Filespec /F {} /UF {} /EF << /F {ef_id} 0 R /UF {ef_id} 0 R >>",
        pdf_escape_literal(&ascii_name),
        pdf_text_string(filename)
    );
    if !description.is_empty() {
        let _ = write!(fs, " /Desc {}", pdf_text_string(description));
    }
    fs.push_str(" >>");
    writer.alloc(fs.into_bytes())
}

fn join_paragraphs_text(paragraphs: &[Paragraph]) -> String {
    let mut out = String::new();
    for p in paragraphs {
        let t = p.plain_text();
        if !t.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&t);
        }
    }
    out
}

fn sanitize_ascii_appearance(s: &str) -> String {
    s.chars()
        .map(|c| {
            if (0x20..=0x7E).contains(&(c as u32)) {
                c
            } else if c.is_whitespace() {
                ' '
            } else {
                '?'
            }
        })
        .collect()
}

fn sanitize_ascii_filename(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| {
            if (0x21..=0x7E).contains(&(c as u32)) && c != '/' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        out.push_str("attachment.bin");
    }
    out
}
