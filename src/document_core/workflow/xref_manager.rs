//! Live Bookmark, Cross-Reference, Footnote/Endnote & Outline Manager (`xref_manager`).
//!
//! Provides:
//! - Atomic [`rename_bookmark`] updating every referencing `CrossRef` and internal `#bookmark` link
//! - [`find_broken_references`] detecting dangling cross-references and internal links
//! - [`renumber_notes`] for sequential footnote & endnote renumbering
//! - [`generate_toc_outline`] for hierarchical Table of Contents extraction
//! - [`generate_list_of_tables`] & [`generate_list_of_figures`] (LOT / LOF)
//! - [`renumber_captions`] updating Table/Figure/Equation captions and referencing cross-refs in-place

use crate::error::{Hwp2xError, Result};
use crate::model::{
    Document, DocumentLossless, FieldControl, FieldKind, HeadingKind, InlineControl, Paragraph, Run,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// A bookmark discovered in a [`Document`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkEntry {
    pub name: String,
    pub section: usize,
    pub paragraph: usize,
    pub location: String,
}

/// A cross-reference or internal bookmark link discovered in a [`Document`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossRefEntry {
    pub target: String,
    pub display_text: String,
    pub is_internal_hyperlink: bool,
    pub section: usize,
    pub paragraph: usize,
    pub location: String,
}

/// Report returned by atomic [`rename_bookmark`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkRenameReport {
    pub old_name: String,
    pub new_name: String,
    pub bookmarks_renamed: usize,
    pub cross_refs_updated: usize,
    pub internal_links_updated: usize,
}

/// Classification of a broken reference reported by [`find_broken_references`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BrokenReferenceKind {
    CrossRef,
    InternalHyperlink,
    NoteReference,
}

/// A dangling cross-reference or internal link whose target does not exist in the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrokenReference {
    pub kind: BrokenReferenceKind,
    pub target: String,
    pub display_text: String,
    pub section: usize,
    pub paragraph: usize,
    pub location: String,
}

/// Summary returned by [`renumber_notes`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteRenumberReport {
    pub footnotes_renumbered: usize,
    pub endnotes_renumbered: usize,
    pub cross_refs_updated: usize,
}

/// A single entry in a generated Table of Contents outline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TocEntry {
    /// 1-based heading level (`1` = H1, `2` = H2, ...).
    pub level: u8,
    /// Hierarchical outline number (e.g. `"1"`, `"1.1"`, `"2.3.1"`).
    pub number: String,
    pub title: String,
    pub section: usize,
    pub paragraph: usize,
    /// 1-based estimated page number based on section and page breaks.
    pub estimated_page: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark: Option<String>,
}

/// Category of captioned object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptionCategory {
    Table,
    Figure,
    Equation,
}

/// Entry in a List of Tables (LOT) or List of Figures (LOF).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionEntry {
    pub category: CaptionCategory,
    /// 1-based sequential index in document order.
    pub sequence_index: usize,
    /// Label number parsed from caption text (e.g. `"1"`, `"2-1"`) or sequential fallback.
    pub label_number: String,
    /// Full caption label (e.g. `"표 1"`, `"Table 1"`, `"그림 2"`, `"Figure 2"`).
    pub label: String,
    /// Caption description text following the label.
    pub title: String,
    pub has_explicit_caption: bool,
    pub section: usize,
    pub object_paragraph: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_paragraph: Option<usize>,
    pub estimated_page: usize,
}

/// Options controlling [`renumber_captions_with_options`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionRenumberOptions {
    /// When `true`, numbers captions as `<chapter>-<seq>` (e.g., `1-1`, `1-2`, `2-1`)
    /// resetting on each level-1 outline heading.
    pub by_chapter: bool,
    /// Starting number for each category (defaults to `1` when `0`).
    pub start_at: usize,
}

/// A single caption modification recorded during [`renumber_captions`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionChange {
    pub category: CaptionCategory,
    pub section: usize,
    pub paragraph: usize,
    pub old_label: String,
    pub new_label: String,
    pub old_text: String,
    pub new_text: String,
}

/// Summary report returned by [`renumber_captions`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionRenumberReport {
    pub tables_renumbered: usize,
    pub figures_renumbered: usize,
    pub equations_renumbered: usize,
    pub cross_refs_updated: usize,
    pub changes: Vec<CaptionChange>,
}

// ---------------------------------------------------------------------------
// Bookmark & Cross-Reference Helpers
// ---------------------------------------------------------------------------

/// Inserts a named bookmark into `(section, paragraph)`, rejecting empty or duplicate names.
pub fn insert_bookmark(
    doc: &mut Document,
    section: usize,
    paragraph: usize,
    name: &str,
) -> Result<()> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(Hwp2xError::Command(
            "Bookmark name must not be empty".to_string(),
        ));
    }
    if list_bookmarks(doc).iter().any(|b| b.name == trimmed) {
        return Err(Hwp2xError::Command(format!(
            "Bookmark '{trimmed}' already exists"
        )));
    }
    let para = doc
        .sections
        .get_mut(section)
        .and_then(|s| s.paragraphs.get_mut(paragraph))
        .ok_or_else(|| {
            Hwp2xError::InvalidIndex(format!("Paragraph s{section}:p{paragraph} not found"))
        })?;
    para.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Bookmark,
            name: trimmed.to_string(),
            command: format!("bookmark:{trimmed}"),
            instruction: String::new(),
            text: String::new(),
        }),
    ));
    Ok(())
}

/// Inserts a canonical Hancom `CROSS_REF` field targeting `target_bookmark` into `(section, paragraph)`.
pub fn insert_cross_ref(
    doc: &mut Document,
    section: usize,
    paragraph: usize,
    target_bookmark: &str,
    display_text: &str,
) -> Result<()> {
    let target = target_bookmark.trim();
    if target.is_empty() {
        return Err(Hwp2xError::Command(
            "Cross-reference target must not be empty".to_string(),
        ));
    }
    let para = doc
        .sections
        .get_mut(section)
        .and_then(|s| s.paragraphs.get_mut(paragraph))
        .ok_or_else(|| {
            Hwp2xError::InvalidIndex(format!("Paragraph s{section}:p{paragraph} not found"))
        })?;
    para.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Unknown("CROSS_REF".to_string()),
            name: format!("xref:{target}"),
            command: format!("xref:{target}"),
            instruction: target.to_string(),
            text: display_text.to_string(),
        }),
    ));
    Ok(())
}

/// Lists all bookmarks defined anywhere in `doc`.
pub fn list_bookmarks(doc: &Document) -> Vec<BookmarkEntry> {
    let mut out = Vec::new();
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            collect_bookmarks_in_para(p, s_idx, p_idx, &format!("s{s_idx}:p{p_idx}"), &mut out);
        }
        for (h_idx, h) in sec.headers.iter().enumerate() {
            for (p_idx, p) in h.paragraphs.iter().enumerate() {
                collect_bookmarks_in_para(
                    p,
                    s_idx,
                    p_idx,
                    &format!("s{s_idx}:header{h_idx}:p{p_idx}"),
                    &mut out,
                );
            }
        }
        for (f_idx, f) in sec.footers.iter().enumerate() {
            for (p_idx, p) in f.paragraphs.iter().enumerate() {
                collect_bookmarks_in_para(
                    p,
                    s_idx,
                    p_idx,
                    &format!("s{s_idx}:footer{f_idx}:p{p_idx}"),
                    &mut out,
                );
            }
        }
    }
    out
}

fn collect_bookmarks_in_para(
    p: &Paragraph,
    section: usize,
    paragraph: usize,
    loc: &str,
    out: &mut Vec<BookmarkEntry>,
) {
    for (r_idx, run) in p.runs.iter().enumerate() {
        match &run.control {
            Some(InlineControl::Field(f)) if f.kind == FieldKind::Bookmark => {
                if let Some(name) = extract_bookmark_name(f) {
                    out.push(BookmarkEntry {
                        name,
                        section,
                        paragraph,
                        location: format!("{loc}:r{r_idx}"),
                    });
                }
            }
            Some(InlineControl::Table(tbl)) => {
                for (ri, row) in tbl.rows.iter().enumerate() {
                    for cell in &row.cells {
                        for (cpi, cp) in cell.paragraphs.iter().enumerate() {
                            collect_bookmarks_in_para(
                                cp,
                                section,
                                paragraph,
                                &format!("{loc}:r{r_idx}:tbl:r{ri}c{}:p{cpi}", cell.col),
                                out,
                            );
                        }
                    }
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for (cpi, cp) in tb.paragraphs.iter().enumerate() {
                    collect_bookmarks_in_para(
                        cp,
                        section,
                        paragraph,
                        &format!("{loc}:r{r_idx}:tb:p{cpi}"),
                        out,
                    );
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for (cpi, cp) in sh.paragraphs.iter().enumerate() {
                    collect_bookmarks_in_para(
                        cp,
                        section,
                        paragraph,
                        &format!("{loc}:r{r_idx}:sh:p{cpi}"),
                        out,
                    );
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for (cpi, cp) in fn_obj.paragraphs.iter().enumerate() {
                    collect_bookmarks_in_para(
                        cp,
                        section,
                        paragraph,
                        &format!("{loc}:r{r_idx}:note{}:p{cpi}", fn_obj.number),
                        out,
                    );
                }
            }
            _ => {}
        }
    }
}

/// Lists all `CrossRef` fields and internal `#bookmark` hyperlinks anywhere in `doc`.
pub fn list_cross_refs(doc: &Document) -> Vec<CrossRefEntry> {
    let mut out = Vec::new();
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            collect_xrefs_in_para(p, s_idx, p_idx, &format!("s{s_idx}:p{p_idx}"), &mut out);
        }
        for (h_idx, h) in sec.headers.iter().enumerate() {
            for (p_idx, p) in h.paragraphs.iter().enumerate() {
                collect_xrefs_in_para(
                    p,
                    s_idx,
                    p_idx,
                    &format!("s{s_idx}:header{h_idx}:p{p_idx}"),
                    &mut out,
                );
            }
        }
        for (f_idx, f) in sec.footers.iter().enumerate() {
            for (p_idx, p) in f.paragraphs.iter().enumerate() {
                collect_xrefs_in_para(
                    p,
                    s_idx,
                    p_idx,
                    &format!("s{s_idx}:footer{f_idx}:p{p_idx}"),
                    &mut out,
                );
            }
        }
    }
    out
}

fn collect_xrefs_in_para(
    p: &Paragraph,
    section: usize,
    paragraph: usize,
    loc: &str,
    out: &mut Vec<CrossRefEntry>,
) {
    for (r_idx, run) in p.runs.iter().enumerate() {
        match &run.control {
            Some(InlineControl::Field(f)) => {
                if is_cross_ref_field(f) {
                    if let Some(target) = extract_cross_ref_target(f) {
                        out.push(CrossRefEntry {
                            target,
                            display_text: f.text.clone(),
                            is_internal_hyperlink: false,
                            section,
                            paragraph,
                            location: format!("{loc}:r{r_idx}"),
                        });
                    }
                } else if f.kind == FieldKind::Hyperlink
                    && let Some(target) = extract_internal_link_target(f)
                {
                    out.push(CrossRefEntry {
                        target,
                        display_text: f.text.clone(),
                        is_internal_hyperlink: true,
                        section,
                        paragraph,
                        location: format!("{loc}:r{r_idx}"),
                    });
                }
            }
            Some(InlineControl::Table(tbl)) => {
                for (ri, row) in tbl.rows.iter().enumerate() {
                    for cell in &row.cells {
                        for (cpi, cp) in cell.paragraphs.iter().enumerate() {
                            collect_xrefs_in_para(
                                cp,
                                section,
                                paragraph,
                                &format!("{loc}:r{r_idx}:tbl:r{ri}c{}:p{cpi}", cell.col),
                                out,
                            );
                        }
                    }
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for (cpi, cp) in tb.paragraphs.iter().enumerate() {
                    collect_xrefs_in_para(
                        cp,
                        section,
                        paragraph,
                        &format!("{loc}:r{r_idx}:tb:p{cpi}"),
                        out,
                    );
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for (cpi, cp) in sh.paragraphs.iter().enumerate() {
                    collect_xrefs_in_para(
                        cp,
                        section,
                        paragraph,
                        &format!("{loc}:r{r_idx}:sh:p{cpi}"),
                        out,
                    );
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for (cpi, cp) in fn_obj.paragraphs.iter().enumerate() {
                    collect_xrefs_in_para(
                        cp,
                        section,
                        paragraph,
                        &format!("{loc}:r{r_idx}:note{}:p{cpi}", fn_obj.number),
                        out,
                    );
                }
            }
            _ => {}
        }
    }
}

/// Atomically renames bookmark `old_name` -> `new_name` and updates every referencing
/// `CrossRef` field and internal `#bookmark` hyperlink across the entire document.
///
/// Fails without modifying `doc` if `new_name` is empty, `old_name` does not exist,
/// or a bookmark named `new_name` already exists.
pub fn rename_bookmark(
    doc: &mut Document,
    old_name: &str,
    new_name: &str,
) -> Result<BookmarkRenameReport> {
    let old_trimmed = old_name.trim();
    let new_trimmed = new_name.trim();
    if old_trimmed.is_empty() || new_trimmed.is_empty() {
        return Err(Hwp2xError::Command(
            "Bookmark old_name and new_name must not be empty".to_string(),
        ));
    }

    let existing = list_bookmarks(doc);
    let has_old = existing.iter().any(|b| b.name == old_trimmed);
    if !has_old {
        return Err(Hwp2xError::Command(format!(
            "Bookmark '{old_trimmed}' not found"
        )));
    }
    if old_trimmed == new_trimmed {
        return Ok(BookmarkRenameReport {
            old_name: old_trimmed.to_string(),
            new_name: new_trimmed.to_string(),
            bookmarks_renamed: 0,
            cross_refs_updated: 0,
            internal_links_updated: 0,
        });
    }
    if existing.iter().any(|b| b.name == new_trimmed) {
        return Err(Hwp2xError::Command(format!(
            "Cannot rename bookmark '{old_trimmed}' to '{new_trimmed}': destination already exists"
        )));
    }

    let mut report = BookmarkRenameReport {
        old_name: old_trimmed.to_string(),
        new_name: new_trimmed.to_string(),
        bookmarks_renamed: 0,
        cross_refs_updated: 0,
        internal_links_updated: 0,
    };

    for sec in &mut doc.sections {
        for p in &mut sec.paragraphs {
            rename_bookmark_in_para(p, old_trimmed, new_trimmed, &mut report);
        }
        for h in &mut sec.headers {
            for p in &mut h.paragraphs {
                rename_bookmark_in_para(p, old_trimmed, new_trimmed, &mut report);
            }
        }
        for f in &mut sec.footers {
            for p in &mut f.paragraphs {
                rename_bookmark_in_para(p, old_trimmed, new_trimmed, &mut report);
            }
        }
    }

    Ok(report)
}

fn rename_bookmark_in_para(
    p: &mut Paragraph,
    old_name: &str,
    new_name: &str,
    report: &mut BookmarkRenameReport,
) {
    for run in &mut p.runs {
        match &mut run.control {
            Some(InlineControl::Field(f)) => {
                if f.kind == FieldKind::Bookmark {
                    if extract_bookmark_name(f).as_deref() == Some(old_name) {
                        f.name = new_name.to_string();
                        f.command =
                            rewrite_prefixed_target(&f.command, old_name, new_name, "bookmark:");
                        report.bookmarks_renamed += 1;
                    }
                } else if is_cross_ref_field(f) {
                    if extract_cross_ref_target(f).as_deref() == Some(old_name) {
                        f.name = rewrite_prefixed_target(&f.name, old_name, new_name, "xref:");
                        f.command =
                            rewrite_prefixed_target(&f.command, old_name, new_name, "xref:");
                        if strip_target_prefix(&f.instruction) == old_name {
                            f.instruction =
                                rewrite_prefixed_target(&f.instruction, old_name, new_name, "");
                        }
                        report.cross_refs_updated += 1;
                    }
                } else if f.kind == FieldKind::Hyperlink
                    && extract_internal_link_target(f).as_deref() == Some(old_name)
                {
                    f.command = rewrite_prefixed_target(&f.command, old_name, new_name, "#");
                    if strip_target_prefix(&f.name) == old_name {
                        f.name = rewrite_prefixed_target(&f.name, old_name, new_name, "#");
                    }
                    report.internal_links_updated += 1;
                }
            }
            Some(InlineControl::Table(tbl)) => {
                for row in &mut tbl.rows {
                    for cell in &mut row.cells {
                        for cp in &mut cell.paragraphs {
                            rename_bookmark_in_para(cp, old_name, new_name, report);
                        }
                    }
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for cp in &mut tb.paragraphs {
                    rename_bookmark_in_para(cp, old_name, new_name, report);
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for cp in &mut sh.paragraphs {
                    rename_bookmark_in_para(cp, old_name, new_name, report);
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for cp in &mut fn_obj.paragraphs {
                    rename_bookmark_in_para(cp, old_name, new_name, report);
                }
            }
            _ => {}
        }
    }
}

/// Finds all dangling `CrossRef` fields, internal `#bookmark` hyperlinks, and
/// `footnote:<n>` / `endnote:<n>` references whose target does not exist in `doc`.
pub fn find_broken_references(doc: &Document) -> Vec<BrokenReference> {
    let bookmarks: BTreeSet<String> = list_bookmarks(doc).into_iter().map(|b| b.name).collect();
    let (footnote_nums, endnote_nums) = collect_note_numbers(doc);

    let mut broken = Vec::new();
    for xref in list_cross_refs(doc) {
        if let Some(num_str) = xref.target.strip_prefix("footnote:") {
            let valid = num_str
                .parse::<u16>()
                .is_ok_and(|n| footnote_nums.contains(&n));
            if !valid {
                broken.push(BrokenReference {
                    kind: BrokenReferenceKind::NoteReference,
                    target: xref.target,
                    display_text: xref.display_text,
                    section: xref.section,
                    paragraph: xref.paragraph,
                    location: xref.location,
                });
            }
        } else if let Some(num_str) = xref.target.strip_prefix("endnote:") {
            let valid = num_str
                .parse::<u16>()
                .is_ok_and(|n| endnote_nums.contains(&n));
            if !valid {
                broken.push(BrokenReference {
                    kind: BrokenReferenceKind::NoteReference,
                    target: xref.target,
                    display_text: xref.display_text,
                    section: xref.section,
                    paragraph: xref.paragraph,
                    location: xref.location,
                });
            }
        } else if !bookmarks.contains(&xref.target) {
            broken.push(BrokenReference {
                kind: if xref.is_internal_hyperlink {
                    BrokenReferenceKind::InternalHyperlink
                } else {
                    BrokenReferenceKind::CrossRef
                },
                target: xref.target,
                display_text: xref.display_text,
                section: xref.section,
                paragraph: xref.paragraph,
                location: xref.location,
            });
        }
    }
    broken
}

/// Renumbers all footnotes (`1..=N`) and endnotes (`1..=M`) sequentially in document reading
/// order, updating any `footnote:<old>` / `endnote:<old>` cross-references atomically.
pub fn renumber_notes(doc: &mut Document) -> NoteRenumberReport {
    let mut fn_counter = 0u16;
    let mut en_counter = 0u16;
    let mut fn_remap: BTreeMap<u16, u16> = BTreeMap::new();
    let mut en_remap: BTreeMap<u16, u16> = BTreeMap::new();
    let mut report = NoteRenumberReport::default();

    for sec in &mut doc.sections {
        for p in &mut sec.paragraphs {
            renumber_notes_in_para(
                p,
                &mut fn_counter,
                &mut en_counter,
                &mut fn_remap,
                &mut en_remap,
                &mut report,
            );
        }
    }

    if !fn_remap.is_empty() || !en_remap.is_empty() {
        for sec in &mut doc.sections {
            for p in &mut sec.paragraphs {
                update_note_xrefs_in_para(p, &fn_remap, &en_remap, &mut report.cross_refs_updated);
            }
        }
    }

    report
}

fn renumber_notes_in_para(
    p: &mut Paragraph,
    fn_counter: &mut u16,
    en_counter: &mut u16,
    fn_remap: &mut BTreeMap<u16, u16>,
    en_remap: &mut BTreeMap<u16, u16>,
    report: &mut NoteRenumberReport,
) {
    for run in &mut p.runs {
        match &mut run.control {
            Some(InlineControl::Footnote(fn_obj)) => {
                if fn_obj.is_endnote {
                    *en_counter = en_counter.saturating_add(1);
                    if fn_obj.number != *en_counter {
                        en_remap.entry(fn_obj.number).or_insert(*en_counter);
                        fn_obj.number = *en_counter;
                        report.endnotes_renumbered += 1;
                    }
                } else {
                    *fn_counter = fn_counter.saturating_add(1);
                    if fn_obj.number != *fn_counter {
                        fn_remap.entry(fn_obj.number).or_insert(*fn_counter);
                        fn_obj.number = *fn_counter;
                        report.footnotes_renumbered += 1;
                    }
                }
            }
            Some(InlineControl::Table(tbl)) => {
                for row in &mut tbl.rows {
                    for cell in &mut row.cells {
                        for cp in &mut cell.paragraphs {
                            renumber_notes_in_para(
                                cp, fn_counter, en_counter, fn_remap, en_remap, report,
                            );
                        }
                    }
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for cp in &mut tb.paragraphs {
                    renumber_notes_in_para(cp, fn_counter, en_counter, fn_remap, en_remap, report);
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for cp in &mut sh.paragraphs {
                    renumber_notes_in_para(cp, fn_counter, en_counter, fn_remap, en_remap, report);
                }
            }
            _ => {}
        }
    }
}

fn update_note_xrefs_in_para(
    p: &mut Paragraph,
    fn_remap: &BTreeMap<u16, u16>,
    en_remap: &BTreeMap<u16, u16>,
    updated: &mut usize,
) {
    for run in &mut p.runs {
        match &mut run.control {
            Some(InlineControl::Field(f)) if is_cross_ref_field(f) => {
                if let Some(target) = extract_cross_ref_target(f) {
                    let replacement = if let Some(rest) = target.strip_prefix("footnote:") {
                        rest.parse::<u16>()
                            .ok()
                            .and_then(|old| fn_remap.get(&old).copied())
                            .map(|new_n| {
                                (
                                    format!("footnote:{new_n}"),
                                    rest.to_string(),
                                    new_n.to_string(),
                                )
                            })
                    } else if let Some(rest) = target.strip_prefix("endnote:") {
                        rest.parse::<u16>()
                            .ok()
                            .and_then(|old| en_remap.get(&old).copied())
                            .map(|new_n| {
                                (
                                    format!("endnote:{new_n}"),
                                    rest.to_string(),
                                    new_n.to_string(),
                                )
                            })
                    } else {
                        None
                    };
                    if let Some((new_target, old_num, new_num)) = replacement {
                        f.name = rewrite_prefixed_target(&f.name, &target, &new_target, "xref:");
                        f.command =
                            rewrite_prefixed_target(&f.command, &target, &new_target, "xref:");
                        if strip_target_prefix(&f.instruction) == target {
                            f.instruction = new_target;
                        }
                        if !f.text.is_empty() {
                            f.text = f.text.replace(&old_num, &new_num);
                        }
                        *updated += 1;
                    }
                }
            }
            Some(InlineControl::Table(tbl)) => {
                for row in &mut tbl.rows {
                    for cell in &mut row.cells {
                        for cp in &mut cell.paragraphs {
                            update_note_xrefs_in_para(cp, fn_remap, en_remap, updated);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_note_numbers(doc: &Document) -> (BTreeSet<u16>, BTreeSet<u16>) {
    let mut fns = BTreeSet::new();
    let mut ens = BTreeSet::new();
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            collect_note_numbers_in_para(p, &mut fns, &mut ens);
        }
    }
    (fns, ens)
}

fn collect_note_numbers_in_para(p: &Paragraph, fns: &mut BTreeSet<u16>, ens: &mut BTreeSet<u16>) {
    for run in &p.runs {
        match &run.control {
            Some(InlineControl::Footnote(f)) => {
                if f.is_endnote {
                    ens.insert(f.number);
                } else {
                    fns.insert(f.number);
                }
            }
            Some(InlineControl::Table(tbl)) => {
                for row in &tbl.rows {
                    for cell in &row.cells {
                        for cp in &cell.paragraphs {
                            collect_note_numbers_in_para(cp, fns, ens);
                        }
                    }
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for cp in &tb.paragraphs {
                    collect_note_numbers_in_para(cp, fns, ens);
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for cp in &sh.paragraphs {
                    collect_note_numbers_in_para(cp, fns, ens);
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// TOC / Outline Generation
// ---------------------------------------------------------------------------

/// Generates a hierarchical Table of Contents outline from all heading paragraphs in `doc`.
pub fn generate_toc_outline(doc: &Document) -> Vec<TocEntry> {
    generate_toc_outline_with_max_level(doc, 9)
}

/// Generates a Table of Contents outline capped at `max_level` (1-based, e.g. `3` for H1..H3).
pub fn generate_toc_outline_with_max_level(doc: &Document, max_level: u8) -> Vec<TocEntry> {
    let mut entries = Vec::new();
    let mut counters = [0usize; 9];
    let mut est_page = 1usize;

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        if s_idx > 0 {
            est_page += 1;
        }
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let ps = doc.doc_info.para_shape(p.para_shape_id);
            if p_idx > 0 && (p.page_break || ps.page_break_before) {
                est_page += 1;
            }
            if let Some(level) = heading_level_for_para(doc, p)
                && level <= max_level
            {
                let idx = (level.saturating_sub(1) as usize).min(8);
                counters[idx] += 1;
                for slot in &mut counters[idx + 1..] {
                    *slot = 0;
                }
                let number = counters[..=idx]
                    .iter()
                    .map(|n| n.max(&1).to_string())
                    .collect::<Vec<_>>()
                    .join(".");
                let title = p.plain_text().trim().to_string();
                let bookmark = first_bookmark_in_para(p);
                entries.push(TocEntry {
                    level,
                    number,
                    title,
                    section: s_idx,
                    paragraph: p_idx,
                    estimated_page: est_page,
                    bookmark,
                });
            }
            if p.runs
                .iter()
                .any(|r| matches!(r.control, Some(InlineControl::PageBreak)))
            {
                est_page += 1;
            }
        }
    }

    entries
}

/// Formats a [`TocEntry`] slice as clean indented Markdown.
pub fn render_toc_markdown(entries: &[TocEntry]) -> String {
    let mut out = String::new();
    for entry in entries {
        let indent = "  ".repeat(entry.level.saturating_sub(1) as usize);
        if let Some(bmk) = &entry.bookmark {
            out.push_str(&format!(
                "{indent}- [{} {}](#{bmk}) (p.{})\n",
                entry.number, entry.title, entry.estimated_page
            ));
        } else {
            out.push_str(&format!(
                "{indent}- {} {} (p.{})\n",
                entry.number, entry.title, entry.estimated_page
            ));
        }
    }
    out
}

fn heading_level_for_para(doc: &Document, p: &Paragraph) -> Option<u8> {
    let ps = doc.doc_info.para_shape(p.para_shape_id);
    if ps.heading_kind == HeadingKind::Outline {
        return Some(ps.heading_level.saturating_add(1).clamp(1, 9));
    }
    // Fallback: inspect StyleDef names ("개요 1", "제목 2", "Heading 1", "H1")
    if let Some(style) = doc.doc_info.styles.iter().find(|s| s.id == p.style_id) {
        for candidate in [&style.name, &style.english_name] {
            let trimmed = candidate.trim();
            for prefix in ["개요", "제목", "Heading", "heading", "H"] {
                if let Some(rest) = trimmed.strip_prefix(prefix)
                    && let Ok(lvl) = rest.trim().parse::<u8>()
                    && (1..=9).contains(&lvl)
                {
                    return Some(lvl);
                }
            }
        }
    }
    None
}

fn first_bookmark_in_para(p: &Paragraph) -> Option<String> {
    p.runs.iter().find_map(|r| match &r.control {
        Some(InlineControl::Field(f)) if f.kind == FieldKind::Bookmark => extract_bookmark_name(f),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// List of Tables (LOT), List of Figures (LOF) & Caption Renumbering
// ---------------------------------------------------------------------------

/// Generates the List of Tables (LOT) across `doc`, pairing each table with its adjacent
/// Korean/English caption paragraph (`표 N`, `Table N`, etc.) or header fallback.
pub fn generate_list_of_tables(doc: &Document) -> Vec<CaptionEntry> {
    let mut entries = Vec::new();
    let mut seq = 0usize;
    let mut est_page = 1usize;

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        if s_idx > 0 {
            est_page += 1;
        }
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let ps = doc.doc_info.para_shape(p.para_shape_id);
            if p_idx > 0 && (p.page_break || ps.page_break_before) {
                est_page += 1;
            }
            for tbl in p.tables() {
                seq += 1;
                if let Some((cap_para_idx, parsed)) =
                    find_adjacent_caption(sec, p_idx, CaptionCategory::Table)
                {
                    entries.push(CaptionEntry {
                        category: CaptionCategory::Table,
                        sequence_index: seq,
                        label_number: parsed.number_str,
                        label: parsed.label,
                        title: parsed.title,
                        has_explicit_caption: true,
                        section: s_idx,
                        object_paragraph: p_idx,
                        caption_paragraph: Some(cap_para_idx),
                        estimated_page: est_page,
                    });
                } else {
                    let fallback_title = tbl
                        .rows
                        .first()
                        .map(|r| {
                            r.cells
                                .iter()
                                .map(|c| c.plain_text().trim().to_string())
                                .filter(|t| !t.is_empty())
                                .collect::<Vec<_>>()
                                .join(" / ")
                        })
                        .unwrap_or_default();
                    entries.push(CaptionEntry {
                        category: CaptionCategory::Table,
                        sequence_index: seq,
                        label_number: seq.to_string(),
                        label: format!("Table {seq}"),
                        title: fallback_title,
                        has_explicit_caption: false,
                        section: s_idx,
                        object_paragraph: p_idx,
                        caption_paragraph: None,
                        estimated_page: est_page,
                    });
                }
            }
            if p.runs
                .iter()
                .any(|r| matches!(r.control, Some(InlineControl::PageBreak)))
            {
                est_page += 1;
            }
        }
    }

    entries
}

/// Generates the List of Tables for a [`DocumentLossless`], enriching entries with
/// attached [`RichTable::caption`](crate::model::RichTable::caption) text when present.
pub fn generate_list_of_tables_lossless(lossless: &DocumentLossless) -> Vec<CaptionEntry> {
    let mut entries = generate_list_of_tables(&lossless.document);
    let mut table_ids = Vec::new();
    for sec in &lossless.document.sections {
        for p in &sec.paragraphs {
            for tbl in p.tables() {
                table_ids.push(tbl.id);
            }
        }
    }
    for (entry, tid) in entries.iter_mut().zip(table_ids) {
        if !entry.has_explicit_caption
            && let Some(rich_tbl) = lossless.rich_tables.get(&tid)
            && let Some(cap) = &rich_tbl.caption
        {
            let cap_text = cap
                .paragraphs
                .iter()
                .map(Paragraph::plain_text)
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .to_string();
            if !cap_text.is_empty() {
                if let Some(parsed) = parse_caption(&cap_text) {
                    entry.label_number = parsed.number_str;
                    entry.label = parsed.label;
                    entry.title = parsed.title;
                } else {
                    entry.title = cap_text;
                }
                entry.has_explicit_caption = true;
            }
        }
    }
    entries
}

/// Generates the List of Figures (LOF) covering Pictures, Charts, Shapes, and EMFs across `doc`.
pub fn generate_list_of_figures(doc: &Document) -> Vec<CaptionEntry> {
    let mut entries = Vec::new();
    let mut seq = 0usize;
    let mut est_page = 1usize;

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        if s_idx > 0 {
            est_page += 1;
        }
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let ps = doc.doc_info.para_shape(p.para_shape_id);
            if p_idx > 0 && (p.page_break || ps.page_break_before) {
                est_page += 1;
            }
            for run in &p.runs {
                let fallback_title = match &run.control {
                    Some(InlineControl::Picture(pic)) => Some(pic.alt_text.trim().to_string()),
                    Some(InlineControl::Chart(ch)) => Some(ch.title.trim().to_string()),
                    Some(InlineControl::Emf(_)) => Some(String::new()),
                    Some(InlineControl::Shape(sh)) => {
                        let txt = sh
                            .paragraphs
                            .iter()
                            .map(Paragraph::plain_text)
                            .collect::<Vec<_>>()
                            .join(" ")
                            .trim()
                            .to_string();
                        Some(txt)
                    }
                    _ => None,
                };
                if let Some(fallback) = fallback_title {
                    seq += 1;
                    if let Some((cap_para_idx, parsed)) =
                        find_adjacent_caption(sec, p_idx, CaptionCategory::Figure)
                    {
                        entries.push(CaptionEntry {
                            category: CaptionCategory::Figure,
                            sequence_index: seq,
                            label_number: parsed.number_str,
                            label: parsed.label,
                            title: parsed.title,
                            has_explicit_caption: true,
                            section: s_idx,
                            object_paragraph: p_idx,
                            caption_paragraph: Some(cap_para_idx),
                            estimated_page: est_page,
                        });
                    } else {
                        entries.push(CaptionEntry {
                            category: CaptionCategory::Figure,
                            sequence_index: seq,
                            label_number: seq.to_string(),
                            label: format!("Figure {seq}"),
                            title: fallback,
                            has_explicit_caption: false,
                            section: s_idx,
                            object_paragraph: p_idx,
                            caption_paragraph: None,
                            estimated_page: est_page,
                        });
                    }
                }
            }
            if p.runs
                .iter()
                .any(|r| matches!(r.control, Some(InlineControl::PageBreak)))
            {
                est_page += 1;
            }
        }
    }

    entries
}

/// Renumbers all Table (`표 N` / `Table N`), Figure (`그림 N` / `Figure N` / `Fig. N`),
/// and Equation (`수식 N` / `Equation N` / `Eq. N`) captions sequentially starting at 1,
/// and updates referencing `CrossRef` display labels atomically.
pub fn renumber_captions(doc: &mut Document) -> CaptionRenumberReport {
    renumber_captions_with_options(doc, &CaptionRenumberOptions::default())
}

/// Renumbers all captions in `doc` according to `opts` (sequential or chapter-prefixed `1-1`, `2-1`).
pub fn renumber_captions_with_options(
    doc: &mut Document,
    opts: &CaptionRenumberOptions,
) -> CaptionRenumberReport {
    let start_num = opts.start_at.max(1);
    let mut table_seq = start_num - 1;
    let mut figure_seq = start_num - 1;
    let mut equation_seq = start_num - 1;
    let mut current_chapter = 0usize;

    let mut report = CaptionRenumberReport::default();
    let mut label_remaps: Vec<(String, String)> = Vec::new();

    // First pass: collect heading levels per (section, paragraph) so we don't borrow doc.doc_info while mutating sections.
    let heading_levels: Vec<Vec<Option<u8>>> = doc
        .sections
        .iter()
        .map(|sec| {
            sec.paragraphs
                .iter()
                .map(|p| heading_level_for_para(doc, p))
                .collect()
        })
        .collect();

    for (s_idx, sec) in doc.sections.iter_mut().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter_mut().enumerate() {
            if opts.by_chapter
                && heading_levels
                    .get(s_idx)
                    .and_then(|v| v.get(p_idx))
                    .copied()
                    .flatten()
                    == Some(1)
            {
                current_chapter += 1;
                table_seq = start_num - 1;
                figure_seq = start_num - 1;
                equation_seq = start_num - 1;
            }

            let plain = p.plain_text();
            if let Some(parsed) = parse_caption(&plain) {
                let next_num_val = match parsed.category {
                    CaptionCategory::Table => {
                        table_seq += 1;
                        table_seq
                    }
                    CaptionCategory::Figure => {
                        figure_seq += 1;
                        figure_seq
                    }
                    CaptionCategory::Equation => {
                        equation_seq += 1;
                        equation_seq
                    }
                };
                let new_num_str = if opts.by_chapter && current_chapter > 0 {
                    format!("{current_chapter}-{next_num_val}")
                } else {
                    next_num_val.to_string()
                };

                if parsed.number_str != new_num_str {
                    let old_label = parsed.label.clone();
                    let new_label = format!("{}{}", parsed.prefix_with_space, new_num_str);
                    let mut new_text = String::with_capacity(plain.len() + 4);
                    new_text.push_str(&plain[..parsed.num_byte_start]);
                    new_text.push_str(&new_num_str);
                    new_text.push_str(&plain[parsed.num_byte_end..]);

                    replace_first_text_span_in_para(
                        p,
                        parsed.num_byte_start,
                        parsed.num_byte_end,
                        &new_num_str,
                    );

                    match parsed.category {
                        CaptionCategory::Table => report.tables_renumbered += 1,
                        CaptionCategory::Figure => report.figures_renumbered += 1,
                        CaptionCategory::Equation => report.equations_renumbered += 1,
                    }
                    label_remaps.push((old_label.clone(), new_label.clone()));
                    report.changes.push(CaptionChange {
                        category: parsed.category,
                        section: s_idx,
                        paragraph: p_idx,
                        old_label,
                        new_label,
                        old_text: plain,
                        new_text,
                    });
                }
            }
        }
    }

    // Second pass: update CrossRef display text referencing any renamed caption labels.
    // Use temporary placeholder tokens so chained renumbers (e.g. Table 2->1 and Table 3->2)
    // never collide with each other!
    if !label_remaps.is_empty() {
        for sec in &mut doc.sections {
            for p in &mut sec.paragraphs {
                update_caption_xrefs_in_para(p, &label_remaps, &mut report.cross_refs_updated);
            }
        }
    }

    report
}

fn update_caption_xrefs_in_para(
    p: &mut Paragraph,
    remaps: &[(String, String)],
    updated: &mut usize,
) {
    for run in &mut p.runs {
        match &mut run.control {
            Some(InlineControl::Field(f)) if is_cross_ref_field(f) => {
                if f.text.is_empty() {
                    continue;
                }
                let mut current = f.text.clone();
                let mut changed = false;
                // Stage 1: old -> sentinel
                for (idx, (old_lbl, _)) in remaps.iter().enumerate() {
                    if current.contains(old_lbl.as_str()) {
                        let sentinel = format!("\u{E000}CAP{idx}\u{E001}");
                        current = current.replace(old_lbl.as_str(), &sentinel);
                        changed = true;
                    }
                }
                // Stage 2: sentinel -> new
                if changed {
                    for (idx, (_, new_lbl)) in remaps.iter().enumerate() {
                        let sentinel = format!("\u{E000}CAP{idx}\u{E001}");
                        current = current.replace(&sentinel, new_lbl);
                    }
                    f.text = current;
                    *updated += 1;
                }
            }
            Some(InlineControl::Table(tbl)) => {
                for row in &mut tbl.rows {
                    for cell in &mut row.cells {
                        for cp in &mut cell.paragraphs {
                            update_caption_xrefs_in_para(cp, remaps, updated);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn replace_first_text_span_in_para(
    p: &mut Paragraph,
    byte_start: usize,
    byte_end: usize,
    replacement: &str,
) {
    let mut cursor = 0usize;
    for run in &mut p.runs {
        if run.text.is_empty() {
            continue;
        }
        let run_len = run.text.len();
        let run_end = cursor + run_len;
        if byte_start >= cursor && byte_end <= run_end {
            let local_start = byte_start - cursor;
            let local_end = byte_end - cursor;
            run.text.replace_range(local_start..local_end, replacement);
            p.line_segs.clear();
            return;
        }
        cursor = run_end;
    }
    // Fallback if span crossed run boundaries: rebuild pure text while keeping controls.
    let plain = p.plain_text();
    if byte_end <= plain.len() {
        let mut rebuilt = String::with_capacity(plain.len() + replacement.len());
        rebuilt.push_str(&plain[..byte_start]);
        rebuilt.push_str(replacement);
        rebuilt.push_str(&plain[byte_end..]);
        let cs = p.runs.first().map(|r| r.char_shape_id).unwrap_or(0);
        let controls: Vec<Run> = p
            .runs
            .iter()
            .filter(|r| r.control.is_some())
            .cloned()
            .collect();
        p.runs = vec![Run::text(cs, rebuilt)];
        p.runs.extend(controls);
        p.line_segs.clear();
    }
}

// ---------------------------------------------------------------------------
// Caption & Field Target Parsing Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ParsedCaption {
    category: CaptionCategory,
    /// Prefix plus spacing immediately preceding the number (e.g. `"표 "`, `"Table "`, `"그림 "`).
    prefix_with_space: String,
    /// Number token (e.g. `"1"`, `"2-1"`).
    number_str: String,
    /// Combined label (e.g. `"표 1"`, `"Table 2-1"`).
    label: String,
    /// Trailing descriptive title after delimiters (`.`, `:`, `]`, `>`, `-`, whitespace).
    title: String,
    num_byte_start: usize,
    num_byte_end: usize,
}

fn find_adjacent_caption(
    sec: &crate::model::Section,
    obj_para_idx: usize,
    expected: CaptionCategory,
) -> Option<(usize, ParsedCaption)> {
    // Check immediately preceding paragraph first (standard for Korean tables), then following paragraph (standard for figures).
    let candidates: Vec<usize> = match expected {
        CaptionCategory::Table => {
            let mut v = Vec::new();
            if obj_para_idx > 0 {
                v.push(obj_para_idx - 1);
            }
            if obj_para_idx + 1 < sec.paragraphs.len() {
                v.push(obj_para_idx + 1);
            }
            v
        }
        CaptionCategory::Figure | CaptionCategory::Equation => {
            let mut v = Vec::new();
            if obj_para_idx + 1 < sec.paragraphs.len() {
                v.push(obj_para_idx + 1);
            }
            if obj_para_idx > 0 {
                v.push(obj_para_idx - 1);
            }
            v
        }
    };

    for idx in candidates {
        let text = sec.paragraphs[idx].plain_text();
        if let Some(parsed) = parse_caption(&text)
            && parsed.category == expected
        {
            return Some((idx, parsed));
        }
    }
    None
}

fn parse_caption(raw: &str) -> Option<ParsedCaption> {
    let bytes = raw.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() && raw[pos..].starts_with(|c: char| c.is_whitespace()) {
        let ch = raw[pos..].chars().next()?;
        pos += ch.len_utf8();
    }

    // Optional opening bracket (`[`, `<`, `(`)
    let open_bracket = raw[pos..].chars().next();
    if matches!(open_bracket, Some('[' | '<' | '(')) {
        pos += open_bracket?.len_utf8();
        while pos < bytes.len() && raw[pos..].starts_with(|c: char| c.is_whitespace()) {
            let ch = raw[pos..].chars().next()?;
            pos += ch.len_utf8();
        }
    }

    let rest = &raw[pos..];
    let prefixes: &[(&str, CaptionCategory)] = &[
        ("표", CaptionCategory::Table),
        ("Table", CaptionCategory::Table),
        ("TABLE", CaptionCategory::Table),
        ("table", CaptionCategory::Table),
        ("그림", CaptionCategory::Figure),
        ("Figure", CaptionCategory::Figure),
        ("FIGURE", CaptionCategory::Figure),
        ("figure", CaptionCategory::Figure),
        ("Fig.", CaptionCategory::Figure),
        ("Fig", CaptionCategory::Figure),
        ("수식", CaptionCategory::Equation),
        ("Equation", CaptionCategory::Equation),
        ("Eq.", CaptionCategory::Equation),
        ("Eq", CaptionCategory::Equation),
    ];

    let mut matched: Option<(&str, CaptionCategory)> = None;
    for &(pfx, cat) in prefixes {
        if rest.starts_with(pfx) {
            matched = Some((pfx, cat));
            break;
        }
    }
    let (prefix_str, category) = matched?;
    let after_prefix_start = pos + prefix_str.len();

    // Consume optional spaces between prefix and number
    let mut num_start = after_prefix_start;
    while num_start < raw.len() {
        let ch = raw[num_start..].chars().next()?;
        if ch.is_whitespace() {
            num_start += ch.len_utf8();
        } else {
            break;
        }
    }

    // Require at least one ASCII digit at `num_start`
    let first_num_ch = raw[num_start..].chars().next()?;
    if !first_num_ch.is_ascii_digit() {
        return None;
    }

    // Scan digits and optional chapter separator (`-` or `.` followed immediately by digits, e.g. `1-2` or `1.2`)
    let mut num_end = num_start;
    while num_end < raw.len() {
        let ch = raw[num_end..].chars().next()?;
        if ch.is_ascii_digit()
            || ((ch == '-' || ch == '.')
                && raw[num_end + ch.len_utf8()..]
                    .chars()
                    .next()
                    .is_some_and(|next_c| next_c.is_ascii_digit()))
        {
            num_end += ch.len_utf8();
        } else {
            break;
        }
    }

    let number_str = raw[num_start..num_end].to_string();
    let prefix_with_space = raw[pos..num_start].to_string();
    let label = format!("{prefix_with_space}{number_str}");

    // Extract descriptive title after closing bracket / separator (`.`, `:`, `-`, whitespace)
    let mut title_start = num_end;
    while title_start < raw.len() {
        let ch = raw[title_start..].chars().next()?;
        if matches!(ch, ']' | '>' | ')' | '.' | ':' | '-' | '—' | '–') || ch.is_whitespace() {
            title_start += ch.len_utf8();
        } else {
            break;
        }
    }
    let title = raw[title_start..].trim().to_string();

    Some(ParsedCaption {
        category,
        prefix_with_space,
        number_str,
        label,
        title,
        num_byte_start: num_start,
        num_byte_end: num_end,
    })
}

fn is_cross_ref_field(f: &FieldControl) -> bool {
    matches!(
        &f.kind,
        FieldKind::Unknown(s)
            if s.eq_ignore_ascii_case("CROSS_REF")
                || s.eq_ignore_ascii_case("CROSSREF")
                || s.eq_ignore_ascii_case("XREF")
    )
}

fn extract_bookmark_name(f: &FieldControl) -> Option<String> {
    if !f.name.trim().is_empty() {
        return Some(strip_target_prefix(&f.name).to_string());
    }
    if !f.command.trim().is_empty() {
        return Some(strip_target_prefix(&f.command).to_string());
    }
    None
}

fn extract_cross_ref_target(f: &FieldControl) -> Option<String> {
    for candidate in [&f.instruction, &f.command, &f.name] {
        let stripped = strip_target_prefix(candidate);
        if !stripped.is_empty() {
            return Some(stripped.to_string());
        }
    }
    None
}

fn extract_internal_link_target(f: &FieldControl) -> Option<String> {
    let cmd = f.command.trim();
    if let Some(rest) = cmd.strip_prefix('#') {
        let t = rest.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    if let Some(rest) = cmd.strip_prefix("bookmark:") {
        let t = rest.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    None
}

fn strip_target_prefix(s: &str) -> &str {
    let t = s.trim();
    for pfx in ["xref:", "bookmark:", "#"] {
        if let Some(rest) = t.strip_prefix(pfx) {
            return rest.trim();
        }
    }
    t
}

fn rewrite_prefixed_target(
    raw: &str,
    old_name: &str,
    new_name: &str,
    default_prefix: &str,
) -> String {
    let trimmed = raw.trim();
    for pfx in ["xref:", "bookmark:", "#"] {
        if let Some(rest) = trimmed.strip_prefix(pfx)
            && rest.trim() == old_name
        {
            return format!("{pfx}{new_name}");
        }
    }
    if trimmed == old_name {
        return new_name.to_string();
    }
    if trimmed.is_empty() && !default_prefix.is_empty() {
        return format!("{default_prefix}{new_name}");
    }
    raw.to_string()
}
