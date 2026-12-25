//! Visual Citation Grounding Engine.
//!
//! Maps any [`RagChunk`] or logical `(section, para, char_start..char_end)` span
//! through [`TextSourceTable`] to exact visual highlight rectangles
//! (`Vec<CitationBox { page_idx, x, y, w, h }>`) and canonical deep-link URIs
//! (`hwp2x://sec/0/para/12#char=5-24`).
//!
//! 100% WASM-safe and deterministic.

use crate::document_core::hit_test::build_text_source_table;
use crate::document_core::rag::chunker::{ChunkId, RagChunk, SourceSpan};
use crate::model::Document;
use crate::paint::{LogicalPos, SelectionRect, TextSourceTable};
use crate::renderer::pagination::paginate_document;
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Exact visual highlight bounding rectangle on a rendered page (CSS / layout px).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitationBox {
    pub page_idx: usize,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl From<SelectionRect> for CitationBox {
    fn from(r: SelectionRect) -> Self {
        Self {
            page_idx: r.page_idx,
            x: r.x,
            y: r.y,
            w: r.width,
            h: r.height,
        }
    }
}

/// Complete grounded citation pairing logical spans, canonical deep-link URIs,
/// and exact visual page highlight rectangles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroundedCitation {
    /// Optional originating [`ChunkId`] when grounded from a [`RagChunk`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_id: Option<ChunkId>,
    /// Primary canonical deep-link URI (e.g. `"hwp2x://sec/0/para/12#char=5-24"`).
    pub uri: String,
    /// All canonical deep-link URIs covered by this citation (one per source span).
    pub uris: Vec<String>,
    /// Logical source spans covered by this citation.
    pub spans: Vec<SourceSpan>,
    /// Visual highlight rectangles ordered by page and reading position.
    pub boxes: Vec<CitationBox>,
    /// Sorted, deduplicated 0-based page indices spanned by `boxes`.
    pub page_indices: Vec<usize>,
    /// Exact text extracted from [`TextSourceTable`] across the grounded spans.
    pub matched_text: String,
}

/// Formats a canonical deep-link URI for a logical character range:
/// `hwp2x://sec/{section}/para/{para}#char={char_start}-{char_end}`.
pub fn format_deep_link(section: usize, para: usize, char_start: usize, char_end: usize) -> String {
    format!("hwp2x://sec/{section}/para/{para}#char={char_start}-{char_end}")
}

/// Formats a canonical paragraph-level deep-link URI when no character range is given:
/// `hwp2x://sec/{section}/para/{para}`.
pub fn format_para_deep_link(section: usize, para: usize) -> String {
    format!("hwp2x://sec/{section}/para/{para}")
}

/// Formats a canonical deep-link URI for a [`SourceSpan`].
pub fn format_span_deep_link(span: &SourceSpan) -> String {
    if span.char_end > span.char_start {
        format_deep_link(
            span.section_idx,
            span.para_idx,
            span.char_start,
            span.char_end,
        )
    } else {
        format_para_deep_link(span.section_idx, span.para_idx)
    }
}

/// Parses a canonical `hwp2x://sec/{s}/para/{p}#char={a}-{b}` (or `hwp2x://sec/{s}/para/{p}`)
/// deep-link URI back into a [`SourceSpan`].
pub fn parse_deep_link(uri: &str) -> Option<SourceSpan> {
    let rest = uri.strip_prefix("hwp2x://sec/")?;
    let (path_part, frag_part) = match rest.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (rest, None),
    };

    let mut segs = path_part.split('/');
    let sec_str = segs.next()?;
    let para_kw = segs.next()?;
    let para_str = segs.next()?;
    if para_kw != "para" || segs.next().is_some() {
        return None;
    }

    let section_idx = sec_str.parse::<usize>().ok()?;
    let para_idx = para_str.parse::<usize>().ok()?;

    let (char_start, char_end) = if let Some(frag) = frag_part {
        let range_str = frag.strip_prefix("char=")?;
        let (s_str, e_str) = range_str.split_once('-')?;
        let s = s_str.parse::<usize>().ok()?;
        let e = e_str.parse::<usize>().ok()?;
        if s <= e { (s, e) } else { (e, s) }
    } else {
        (0, 0)
    };

    Some(SourceSpan::new(section_idx, para_idx, char_start, char_end))
}

/// Convenience helper that paginates `doc` and constructs its [`TextSourceTable`]
/// for repeated citation grounding queries.
pub fn build_citation_table(doc: &Document) -> TextSourceTable {
    let pages = paginate_document(doc);
    build_text_source_table(doc, &pages)
}

/// Maps a logical `(section, para, char_range)` span through `table` into visual highlight rectangles.
pub fn ground_span_boxes(
    table: &TextSourceTable,
    section: usize,
    para: usize,
    char_range: Range<usize>,
) -> Vec<CitationBox> {
    let raw_boxes: Vec<CitationBox> = if char_range.start < char_range.end {
        let start = LogicalPos::new(section, para, char_range.start);
        let end = LogicalPos::new(section, para, char_range.end);
        table
            .selection_rects(start, end)
            .into_iter()
            .map(CitationBox::from)
            .collect()
    } else {
        // Object / whole-paragraph fallback (e.g. table/equation paragraph): collect all visual runs
        // anchored at `(section, para)`.
        table
            .entries()
            .iter()
            .filter(|e| e.logical_start.section_idx == section && e.logical_start.para_idx == para)
            .map(|e| CitationBox {
                page_idx: e.page_idx,
                x: e.x,
                y: e.y,
                w: e.width,
                h: e.height,
            })
            .collect()
    };

    coalesce_citation_boxes(raw_boxes)
}

/// Maps a logical `(section, para, char_range)` span through `table` into a [`GroundedCitation`]
/// containing visual highlight boxes and canonical deep-link URI.
pub fn ground_span(
    table: &TextSourceTable,
    section: usize,
    para: usize,
    char_range: Range<usize>,
) -> GroundedCitation {
    let (lo, hi) = if char_range.start <= char_range.end {
        (char_range.start, char_range.end)
    } else {
        (char_range.end, char_range.start)
    };
    let span = SourceSpan::new(section, para, lo, hi);
    let uri = if hi > lo {
        format_deep_link(section, para, lo, hi)
    } else {
        format_para_deep_link(section, para)
    };
    let boxes = ground_span_boxes(table, section, para, lo..hi);
    let page_indices = collect_page_indices(&boxes);
    let matched_text = if hi > lo {
        table.extract_text(
            LogicalPos::new(section, para, lo),
            LogicalPos::new(section, para, hi),
        )
    } else {
        table
            .entries()
            .iter()
            .filter(|e| e.logical_start.section_idx == section && e.logical_start.para_idx == para)
            .map(|e| e.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };

    GroundedCitation {
        chunk_id: None,
        uri: uri.clone(),
        uris: vec![uri],
        spans: vec![span],
        boxes,
        page_indices,
        matched_text,
    }
}

/// Grounds a [`RagChunk`] through `table` into exact visual highlight rectangles and deep-link URIs.
pub fn ground_chunk(table: &TextSourceTable, chunk: &RagChunk) -> GroundedCitation {
    let mut all_boxes: Vec<CitationBox> = Vec::new();
    let mut uris: Vec<String> = Vec::with_capacity(chunk.spans.len());
    let mut matched_parts: Vec<String> = Vec::new();

    for sp in &chunk.spans {
        uris.push(format_span_deep_link(sp));
        let span_boxes = ground_span_boxes(
            table,
            sp.section_idx,
            sp.para_idx,
            sp.char_start..sp.char_end,
        );
        all_boxes.extend(span_boxes);

        let txt = if sp.char_end > sp.char_start {
            table.extract_text(
                LogicalPos::new(sp.section_idx, sp.para_idx, sp.char_start),
                LogicalPos::new(sp.section_idx, sp.para_idx, sp.char_end),
            )
        } else {
            table
                .entries()
                .iter()
                .filter(|e| {
                    e.logical_start.section_idx == sp.section_idx
                        && e.logical_start.para_idx == sp.para_idx
                })
                .map(|e| e.text.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        if !txt.is_empty() {
            matched_parts.push(txt);
        }
    }

    let boxes = coalesce_citation_boxes(all_boxes);
    let page_indices = collect_page_indices(&boxes);
    let primary_uri = uris
        .first()
        .cloned()
        .unwrap_or_else(|| format_para_deep_link(chunk.section_idx, chunk.para_start));

    GroundedCitation {
        chunk_id: Some(chunk.id.clone()),
        uri: primary_uri,
        uris,
        spans: chunk.spans.clone(),
        boxes,
        page_indices,
        matched_text: matched_parts.join("\n"),
    }
}

/// Grounds a slice of [`RagChunk`]s against a shared [`TextSourceTable`].
pub fn ground_chunks(table: &TextSourceTable, chunks: &[RagChunk]) -> Vec<GroundedCitation> {
    chunks.iter().map(|c| ground_chunk(table, c)).collect()
}

/// Convenience helper that paginates `doc`, builds a [`TextSourceTable`], and grounds `chunk`.
pub fn ground_document_chunk(doc: &Document, chunk: &RagChunk) -> GroundedCitation {
    let table = build_citation_table(doc);
    ground_chunk(&table, chunk)
}

/// Parses a canonical deep-link URI and immediately resolves its visual highlight rectangles.
pub fn ground_deep_link(table: &TextSourceTable, uri: &str) -> Option<GroundedCitation> {
    let span = parse_deep_link(uri)?;
    Some(ground_span(
        table,
        span.section_idx,
        span.para_idx,
        span.char_start..span.char_end,
    ))
}

/// Coalesces touching or overlapping highlight rectangles on the same visual line while
/// preserving distinct lines and multi-page boundaries.
pub fn coalesce_citation_boxes(mut boxes: Vec<CitationBox>) -> Vec<CitationBox> {
    boxes.retain(|b| b.x.is_finite() && b.y.is_finite() && b.w.is_finite() && b.h.is_finite());
    if boxes.len() <= 1 {
        return boxes;
    }

    boxes.sort_by(|a, b| {
        a.page_idx
            .cmp(&b.page_idx)
            .then_with(|| ((a.y * 2.0).round() as i64).cmp(&((b.y * 2.0).round() as i64)))
            .then_with(|| a.x.total_cmp(&b.x))
    });

    let mut merged: Vec<CitationBox> = Vec::with_capacity(boxes.len());
    for b in boxes {
        if let Some(last) = merged.last_mut()
            && last.page_idx == b.page_idx
            && (last.y - b.y).abs() <= 2.5
            && (last.h - b.h).abs() <= 2.5
            && b.x <= last.x + last.w + 4.0
        {
            let new_x = last.x.min(b.x);
            let new_y = last.y.min(b.y);
            let new_right = (last.x + last.w).max(b.x + b.w);
            let new_bottom = (last.y + last.h).max(b.y + b.h);
            last.x = new_x;
            last.y = new_y;
            last.w = (new_right - new_x).max(0.0);
            last.h = (new_bottom - new_y).max(0.0);
            continue;
        }
        merged.push(b);
    }

    merged
}

fn collect_page_indices(boxes: &[CitationBox]) -> Vec<usize> {
    let mut pages: Vec<usize> = boxes.iter().map(|b| b.page_idx).collect();
    pages.sort_unstable();
    pages.dedup();
    pages
}
