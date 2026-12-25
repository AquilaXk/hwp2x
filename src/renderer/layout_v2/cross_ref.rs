//! 3-Pass Fixed-Point Convergence Engine for `TotalPage`, `PageNum`, Bookmark `CrossRef`, and Live TOC.
//!
//! Implements Spec §2.1.2 document-level fixed-point convergence (hard-capped at 3 passes so
//! pathological self-referential fields stabilize deterministically without looping).

use crate::model::{
    AutoNumKind, FieldControl, FieldKind, InlineControl, NumberFormat, Paragraph, ParagraphExt,
    RichFieldKind, RichInlineControl, Run,
};
use crate::paint::BookmarkNode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Hard upper bound on fixed-point convergence passes (Spec §2.1.2).
pub const MAX_CONVERGENCE_PASSES: usize = 3;

/// Resolved physical location of a named bookmark destination.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookmarkLocation {
    pub name: String,
    /// 0-based page index inside `PaintDocument.pages`.
    pub page_index: usize,
    /// 1-based display page number (honoring section `start_numbers.page` and `NewNum`).
    pub page_number: u32,
    pub section_index: usize,
    pub para_index: usize,
    pub x_px: f64,
    pub y_px: f64,
}

/// Resolved Table-of-Contents entry extracted from document outline headings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TocEntry {
    /// 0-based outline heading level (`0` = Heading 1, `1` = Heading 2, ...).
    pub level: u8,
    pub title: String,
    pub section_index: usize,
    pub para_index: usize,
    /// 0-based page index in `PaintDocument.pages`.
    pub page_index: usize,
    /// 1-based display page number.
    pub page_number: u32,
    pub y_px: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark_name: Option<String>,
}

/// Document-wide resolved cross-reference & pagination symbol table produced by [`super::LayoutEngineV2`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CrossRefTable {
    /// Resolved total page count across the document.
    pub total_pages: u32,
    /// Named bookmark destinations sorted deterministically by name.
    pub bookmarks: BTreeMap<String, BookmarkLocation>,
    /// Resolved display strings for dynamic fields keyed by `(section_idx, para_idx, field_seq)`.
    pub resolved_fields: BTreeMap<(usize, usize, usize), String>,
}

impl CrossRefTable {
    pub fn new(estimated_total_pages: u32) -> Self {
        Self {
            total_pages: estimated_total_pages.max(1),
            bookmarks: BTreeMap::new(),
            resolved_fields: BTreeMap::new(),
        }
    }

    /// Record or update a bookmark's resolved page location.
    pub fn record_bookmark(&mut self, loc: BookmarkLocation) {
        self.bookmarks.entry(loc.name.clone()).or_insert(loc);
    }

    /// Look up the display page number for a named bookmark target.
    pub fn resolve_bookmark_page(&self, target_name: &str) -> Option<u32> {
        let trimmed = target_name.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.bookmarks
            .get(trimmed)
            .or_else(|| {
                // Fallback case-insensitive match for robustness across HWP5/HWPX sources.
                self.bookmarks
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(trimmed))
                    .map(|(_, v)| v)
            })
            .map(|loc| loc.page_number)
    }

    /// Format `total_pages` using a Hancom [`NumberFormat`].
    pub fn format_total_page(&self, format: NumberFormat) -> String {
        format.format_number(self.total_pages.max(1), None)
    }

    /// Format a display `page_number` using a Hancom [`NumberFormat`].
    pub fn format_page_num(page_number: u32, format: NumberFormat) -> String {
        format.format_number(page_number.max(1), None)
    }

    /// Returns `true` when all externally observable page-number strings (`total_pages`, every
    /// bookmark's `page_number`, and every resolved dynamic field string) have stabilized identically.
    pub fn is_stabilized_against(&self, previous: &Self) -> bool {
        if self.total_pages != previous.total_pages {
            return false;
        }
        if self.bookmarks.len() != previous.bookmarks.len() {
            return false;
        }
        for (name, loc) in &self.bookmarks {
            match previous.bookmarks.get(name) {
                Some(prev_loc) if prev_loc.page_number == loc.page_number => {}
                _ => return false,
            }
        }
        self.resolved_fields == previous.resolved_fields
    }
}

/// Telemetry from the 3-pass fixed-point cross-reference convergence loop.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConvergenceReport {
    pub passes_executed: usize,
    pub converged: bool,
    pub total_pages_per_pass: Vec<u32>,
    pub dirty_ref_pages: Vec<usize>,
}

/// Check whether two TOC snapshots have stabilized on identical titles, levels, and page numbers.
pub fn toc_entries_stabilized(prev: &[TocEntry], curr: &[TocEntry]) -> bool {
    if prev.len() != curr.len() {
        return false;
    }
    prev.iter().zip(curr.iter()).all(|(a, b)| {
        a.level == b.level
            && a.title == b.title
            && a.page_number == b.page_number
            && a.page_index == b.page_index
    })
}

/// Extract the referenced bookmark target name from a cross-reference field's metadata.
pub fn extract_crossref_target(name: &str, command: &str, text: &str) -> String {
    let cmd = command.trim();
    if let Some(rest) = strip_prefix_ignore_ascii_case(cmd, "crossref:") {
        let target = rest.split([';', '|', ' ']).next().unwrap_or("").trim();
        if !target.is_empty() {
            return target.to_string();
        }
    }
    if let Some(idx) = cmd.to_ascii_lowercase().find("target=") {
        let rest = &cmd[idx + "target=".len()..];
        let target = rest.split([';', '&', ' ', '|']).next().unwrap_or("").trim();
        if !target.is_empty() {
            return target.to_string();
        }
    }
    if !name.trim().is_empty() {
        return name.trim().to_string();
    }
    text.trim().to_string()
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Determine whether a legacy [`FieldControl`] represents a `TotalPage` query.
pub fn is_total_page_field(f: &FieldControl) -> bool {
    let name_up = f.name.trim().to_ascii_uppercase();
    let cmd_up = f.command.trim().to_ascii_uppercase();
    match &f.kind {
        FieldKind::PageNum => {
            name_up.contains("TOTAL")
                || cmd_up.contains("TOTAL")
                || f.name.contains("총쪽수")
                || f.command.contains("총쪽수")
        }
        FieldKind::Unknown(k) => {
            let ku = k.trim().to_ascii_uppercase();
            ku == "TOTALPAGE" || ku == "TOTAL_PAGE" || ku == "TOTALPAGES"
        }
        _ => false,
    }
}

/// Determine whether a legacy [`FieldControl`] represents a bookmark `CrossRef` query.
pub fn is_cross_ref_field(f: &FieldControl) -> bool {
    let cmd_up = f.command.trim().to_ascii_uppercase();
    match &f.kind {
        FieldKind::Unknown(k) => {
            let ku = k.trim().to_ascii_uppercase();
            ku == "CROSSREF" || ku == "CROSS_REF" || ku == "%XRF"
        }
        _ => cmd_up.starts_with("CROSSREF:"),
    }
}

/// Determine whether a legacy [`FieldControl`] represents a live `TableOfContents` field.
pub fn is_toc_field(f: &FieldControl) -> bool {
    let cmd_up = f.command.trim().to_ascii_uppercase();
    match &f.kind {
        FieldKind::Unknown(k) => {
            let ku = k.trim().to_ascii_uppercase();
            ku == "TOC" || ku == "TABLE_OF_CONTENTS" || ku == "%TOC"
        }
        _ => cmd_up == "TOC" || cmd_up.starts_with("TOC:"),
    }
}

/// Format live [`TocEntry`] lines for insertion into a `TableOfContents` field.
pub fn format_toc_text(toc: &[TocEntry]) -> String {
    if toc.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(toc.len());
    for entry in toc {
        let indent = "  ".repeat(usize::from(entry.level.min(6)));
        lines.push(format!(
            "{}{} ...... {}",
            indent, entry.title, entry.page_number
        ));
    }
    lines.join("\n")
}

/// Result of resolving dynamic pagination fields (`PageNum`, `TotalPage`, `CrossRef`, `TOC`)
/// inside a single paragraph prior to shaping & line-breaking.
#[derive(Debug, Clone)]
pub struct SubstitutedParagraph {
    pub paragraph: Paragraph,
    /// `true` if this paragraph references a global/forward-looking field (`TotalPage`, `CrossRef`, `TOC`)
    /// that may require pass 2/3 re-convergence.
    pub references_dynamic_field: bool,
    /// Resolved field strings `(field_seq, resolved_display)` recorded into `CrossRefTable`.
    pub resolved_fields: Vec<(usize, String)>,
}

/// Substitute `PageNum`, `TotalPage`, `CrossRef`, `AutoNum(Page|TotalPage)`, and `TableOfContents`
/// fields in `para` (and `p_ext`) using the current pass's `cross_ref` & `toc` snapshots.
pub fn substitute_paragraph_fields(
    para: &Paragraph,
    p_ext: Option<&ParagraphExt>,
    page_number: u32,
    cross_ref: &CrossRefTable,
    toc: &[TocEntry],
) -> SubstitutedParagraph {
    let mut out = para.clone();
    let mut references_dynamic = false;
    let mut resolved_fields: Vec<(usize, String)> = Vec::new();
    let mut field_seq = 0usize;

    for run in &mut out.runs {
        if let Some(InlineControl::Field(ref mut f)) = run.control {
            if is_total_page_field(f) {
                let s = cross_ref.total_pages.max(1).to_string();
                f.text = s.clone();
                references_dynamic = true;
                resolved_fields.push((field_seq, s));
                field_seq += 1;
            } else if is_cross_ref_field(f) {
                let target = extract_crossref_target(&f.name, &f.command, &f.text);
                let resolved = cross_ref
                    .resolve_bookmark_page(&target)
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "?".to_string());
                f.text = resolved.clone();
                references_dynamic = true;
                resolved_fields.push((field_seq, resolved));
                field_seq += 1;
            } else if is_toc_field(f) {
                let resolved = format_toc_text(toc);
                if !resolved.is_empty() {
                    f.text = resolved.clone();
                }
                references_dynamic = true;
                resolved_fields.push((field_seq, f.text.clone()));
                field_seq += 1;
            } else if f.kind == FieldKind::PageNum {
                let s = page_number.max(1).to_string();
                f.text = s.clone();
                resolved_fields.push((field_seq, s));
                field_seq += 1;
            }
        }
    }

    // Also inspect lossless `ParagraphExt.rich_controls` for `AutoNum(Page|TotalPage)`,
    // `RichFieldKind::CrossRef`, `RichFieldKind::PageNum`, and `RichFieldKind::TableOfContents`.
    if let Some(ext) = p_ext {
        let cs_id = para.runs.first().map(|r| r.char_shape_id).unwrap_or(0);
        for rc in &ext.rich_controls {
            match rc {
                RichInlineControl::AutoNum(an) if an.kind == AutoNumKind::TotalPage => {
                    let s = an.format_value(cross_ref.total_pages.max(1));
                    out.runs.push(Run::text(cs_id, s.clone()));
                    references_dynamic = true;
                    resolved_fields.push((field_seq, s));
                    field_seq += 1;
                }
                RichInlineControl::AutoNum(an) if an.kind == AutoNumKind::Page => {
                    let s = an.format_value(page_number.max(1));
                    out.runs.push(Run::text(cs_id, s.clone()));
                    resolved_fields.push((field_seq, s));
                    field_seq += 1;
                }
                RichInlineControl::Field(rf) if rf.kind == RichFieldKind::CrossRef => {
                    let target = rf
                        .parameters
                        .get_str("Target")
                        .or_else(|| rf.parameters.get_str("Bookmark"))
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            extract_crossref_target(&rf.name, &rf.command, &rf.text)
                        });
                    let resolved = cross_ref
                        .resolve_bookmark_page(&target)
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "?".to_string());
                    out.runs.push(Run::text(cs_id, resolved.clone()));
                    references_dynamic = true;
                    resolved_fields.push((field_seq, resolved));
                    field_seq += 1;
                }
                RichInlineControl::Field(rf) if rf.kind == RichFieldKind::TableOfContents => {
                    let resolved = format_toc_text(toc);
                    if !resolved.is_empty() {
                        out.runs.push(Run::text(cs_id, resolved.clone()));
                    }
                    references_dynamic = true;
                    resolved_fields.push((field_seq, resolved));
                    field_seq += 1;
                }
                RichInlineControl::Field(rf) if rf.kind == RichFieldKind::PageNum => {
                    let is_total = rf.name.to_ascii_uppercase().contains("TOTAL")
                        || rf.command.to_ascii_uppercase().contains("TOTAL");
                    let resolved = if is_total {
                        references_dynamic = true;
                        cross_ref.total_pages.max(1).to_string()
                    } else {
                        page_number.max(1).to_string()
                    };
                    out.runs.push(Run::text(cs_id, resolved.clone()));
                    resolved_fields.push((field_seq, resolved));
                    field_seq += 1;
                }
                _ => {}
            }
        }
    }

    SubstitutedParagraph {
        paragraph: out,
        references_dynamic_field: references_dynamic,
        resolved_fields,
    }
}

/// Build a valid hierarchical [`BookmarkNode`] outline tree for `PaintDocument.bookmarks`
/// from resolved TOC entries and named bookmark locations, strictly clamping page indices
/// to `0..page_count` so `PaintValidator` reports 0 errors.
pub fn build_bookmark_outline(
    toc: &[TocEntry],
    bookmarks: &BTreeMap<String, BookmarkLocation>,
    page_count: usize,
) -> Vec<BookmarkNode> {
    if page_count == 0 {
        return Vec::new();
    }
    let max_page = page_count - 1;

    if toc.is_empty() {
        return bookmarks
            .values()
            .map(|loc| BookmarkNode {
                title: loc.name.clone(),
                page: loc.page_index.min(max_page),
                y: if loc.y_px.is_finite() {
                    loc.y_px.max(0.0)
                } else {
                    0.0
                },
                children: Vec::new(),
            })
            .collect();
    }

    let mut roots: Vec<BookmarkNode> = Vec::new();
    let mut stack: Vec<(u8, BookmarkNode)> = Vec::new();

    for entry in toc {
        let node = BookmarkNode {
            title: entry.title.clone(),
            page: entry.page_index.min(max_page),
            y: if entry.y_px.is_finite() {
                entry.y_px.max(0.0)
            } else {
                0.0
            },
            children: Vec::new(),
        };
        while let Some(&(top_level, _)) = stack.last() {
            if top_level >= entry.level {
                let (_, finished) = stack.pop().expect("checked");
                if let Some((_, parent)) = stack.last_mut() {
                    parent.children.push(finished);
                } else {
                    roots.push(finished);
                }
            } else {
                break;
            }
        }
        stack.push((entry.level, node));
    }

    while let Some((_, finished)) = stack.pop() {
        if let Some((_, parent)) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }

    roots
}
