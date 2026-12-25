//! Full Track-Changes Review Engine (`review`).
//!
//! Supports listing, accepting, and rejecting Hancom tracked changes across
//! body paragraphs, nested tables (including row-level & cell-level changes),
//! textboxes, shapes, footnotes/endnotes, headers, and footers — by full document,
//! by author, by document range, or by change ID — with full [`DocumentLossless`]
//! synchronization for `TrackChange`, `TrackChangeAuthor`, and `TrackChangeMarker` IR.

use crate::model::{
    Document, DocumentLossless, FieldControl, FieldKind, FileHeader, InlineControl, Paragraph, Run,
    Table, TrackChange, TrackChangeAuthor, TrackChangeConfig, TrackChangeKind, TrackChangeMarker,
    TrackChangeMarkerKind, TrackChangeViewMode,
};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Tag name in `FieldKind::Unknown` for tracked insertions.
pub const TRACK_INSERT_TAG: &str = "TRACK_INSERT";
/// Tag name in `FieldKind::Unknown` for tracked deletions.
pub const TRACK_DELETE_TAG: &str = "TRACK_DELETE";
/// Tag name in `FieldKind::Unknown` for tracked formatting revisions.
pub const TRACK_FORMAT_TAG: &str = "TRACK_FORMAT";

/// Granularity scope of a tracked change emitted by the redline or editor engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChangeScope {
    /// Inline character/word span inside a paragraph.
    #[default]
    Inline,
    /// Whole paragraph added or removed.
    Paragraph,
    /// Whole table row added or removed.
    TableRow,
    /// Whole section added or removed.
    Section,
}

impl ChangeScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::Paragraph => "paragraph",
            Self::TableRow => "table_row",
            Self::Section => "section",
        }
    }

    pub fn from_tag(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "paragraph" | "para" => Self::Paragraph,
            "table_row" | "row" => Self::TableRow,
            "section" | "sec" => Self::Section,
            _ => Self::Inline,
        }
    }
}

/// Optional location of a tracked change inside a table cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableCellLocation {
    pub table_index: usize,
    pub row: usize,
    pub col: usize,
    pub cell_paragraph: usize,
}

/// Review decision applied to matching tracked changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewAction {
    Accept,
    Reject,
}

/// Inclusive structural document range for [`accept_range`] and [`reject_range`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentRange {
    pub start_section: usize,
    pub start_paragraph: usize,
    pub start_char: usize,
    pub end_section: usize,
    pub end_paragraph: usize,
    pub end_char: usize,
}

impl DocumentRange {
    /// Creates a normalized range where `start <= end`.
    pub fn new(
        start_section: usize,
        start_paragraph: usize,
        start_char: usize,
        end_section: usize,
        end_paragraph: usize,
        end_char: usize,
    ) -> Self {
        let a = (start_section, start_paragraph, start_char);
        let b = (end_section, end_paragraph, end_char);
        if a <= b {
            Self {
                start_section,
                start_paragraph,
                start_char,
                end_section,
                end_paragraph,
                end_char,
            }
        } else {
            Self {
                start_section: end_section,
                start_paragraph: end_paragraph,
                start_char: end_char,
                end_section: start_section,
                end_paragraph: start_paragraph,
                end_char: start_char,
            }
        }
    }

    /// Range covering an inclusive character slice within a single paragraph.
    pub fn in_paragraph(
        section: usize,
        paragraph: usize,
        start_char: usize,
        end_char: usize,
    ) -> Self {
        Self::new(section, paragraph, start_char, section, paragraph, end_char)
    }

    /// Range covering whole paragraphs `start_paragraph..=end_paragraph` in `section`.
    pub fn paragraphs(section: usize, start_paragraph: usize, end_paragraph: usize) -> Self {
        Self::new(
            section,
            start_paragraph,
            0,
            section,
            end_paragraph,
            usize::MAX,
        )
    }

    /// Returns `true` if a span `[char_start, char_end)` at `(section, paragraph)` intersects this range.
    pub fn intersects_span(
        &self,
        section: usize,
        paragraph: usize,
        char_start: usize,
        char_end: usize,
    ) -> bool {
        let range_start = (self.start_section, self.start_paragraph, self.start_char);
        let range_end = (self.end_section, self.end_paragraph, self.end_char);
        let (lo, hi) = if range_start <= range_end {
            (range_start, range_end)
        } else {
            (range_end, range_start)
        };

        let span_start = (section, paragraph, char_start);
        let span_end = (section, paragraph, char_end);

        if char_start == char_end {
            span_start >= lo && span_start <= hi
        } else {
            span_start < hi && span_end > lo
        }
    }
}

/// Parsed metadata for a single tracked change inside a [`Document`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackedChangeEntry {
    pub id: u32,
    pub kind: TrackChangeKind,
    pub author: String,
    pub timestamp: String,
    pub section: usize,
    pub paragraph: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_location: Option<TableCellLocation>,
    pub char_offset: usize,
    pub char_len: usize,
    pub text: String,
    pub scope: ChangeScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_char_shape_id: Option<u16>,
}

impl TrackedChangeEntry {
    /// Converts this entry into a canonical Hancom IR [`TrackChange`] record.
    pub fn to_model_track_change(&self, author_id: u32) -> TrackChange {
        TrackChange {
            id: self.id,
            kind: self.kind,
            date: self.timestamp.clone(),
            author_id,
            hide: false,
            char_shape_id: self.original_char_shape_id,
            para_shape_id: None,
            raw_data: None,
        }
    }
}

/// Summary report returned by accept/reject review operations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewReport {
    pub action: Option<ReviewAction>,
    pub resolved_count: usize,
    pub insertions_resolved: usize,
    pub deletions_resolved: usize,
    pub formats_resolved: usize,
    pub paragraphs_removed: usize,
    pub table_rows_removed: usize,
    pub sections_removed: usize,
    pub remaining_changes: usize,
}

/// Encodes structured track-change instruction metadata (`scope=...;ts=...;orig_cs=...`).
pub(crate) fn encode_track_instruction(
    scope: ChangeScope,
    timestamp: &str,
    orig_cs: Option<u16>,
) -> String {
    let mut parts = Vec::with_capacity(3);
    parts.push(format!("scope={}", scope.as_str()));
    if !timestamp.is_empty() {
        parts.push(format!("ts={timestamp}"));
    }
    if let Some(cs) = orig_cs {
        parts.push(format!("orig_cs={cs}"));
    }
    parts.join(";")
}

/// Parsed fields extracted from a track-change `FieldControl`.
#[derive(Debug, Clone)]
pub(crate) struct ParsedTrackField {
    pub id: u32,
    pub kind: TrackChangeKind,
    pub author: String,
    pub timestamp: String,
    pub scope: ChangeScope,
    pub orig_cs: Option<u16>,
}

/// Recognizes a Hancom track-change `FieldControl` and parses its metadata.
pub(crate) fn parse_track_field(f: &FieldControl) -> Option<ParsedTrackField> {
    let kind = match &f.kind {
        FieldKind::Unknown(tag) if tag == TRACK_INSERT_TAG => TrackChangeKind::Insert,
        FieldKind::Unknown(tag) if tag == TRACK_DELETE_TAG => TrackChangeKind::Delete,
        FieldKind::Unknown(tag) if tag == TRACK_FORMAT_TAG => TrackChangeKind::Format,
        _ => return None,
    };

    let id = f
        .name
        .strip_prefix("tc:")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);

    let mut scope = ChangeScope::Inline;
    let mut timestamp = String::new();
    let mut orig_cs = None;

    for part in f.instruction.split(';') {
        if let Some((k, v)) = part.split_once('=') {
            match k.trim() {
                "scope" => scope = ChangeScope::from_tag(v),
                "ts" | "date" => timestamp = v.trim().to_string(),
                "orig_cs" => orig_cs = v.trim().parse::<u16>().ok(),
                _ => {}
            }
        }
    }

    Some(ParsedTrackField {
        id,
        kind,
        author: f.command.clone(),
        timestamp,
        scope,
        orig_cs,
    })
}

/// Builds a canonical inline track-change [`Run`] compatible with `commands.rs` and `validator/gov.rs`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn make_track_change_run(
    char_shape_id: u16,
    id: u32,
    kind: TrackChangeKind,
    author: &str,
    timestamp: &str,
    scope: ChangeScope,
    text: String,
    orig_cs: Option<u16>,
) -> Run {
    let tag = match kind {
        TrackChangeKind::Insert => TRACK_INSERT_TAG,
        TrackChangeKind::Delete => TRACK_DELETE_TAG,
        TrackChangeKind::Format => TRACK_FORMAT_TAG,
    };
    Run::control(
        char_shape_id,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Unknown(tag.to_string()),
            name: format!("tc:{id}"),
            command: author.to_string(),
            instruction: encode_track_instruction(scope, timestamp, orig_cs),
            text,
        }),
    )
}

/// Lists all tracked changes across `doc` in reading order (sections, body paragraphs,
/// tables, textboxes, shapes, footnotes/endnotes, headers, and footers).
pub fn list_changes(doc: &Document) -> Vec<TrackedChangeEntry> {
    let mut out = Vec::new();
    let mut next_fallback_id = 1u32;

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            collect_changes_in_para(p, s_idx, p_idx, None, &mut next_fallback_id, &mut out);
        }
        for h in &sec.headers {
            for (p_idx, p) in h.paragraphs.iter().enumerate() {
                collect_changes_in_para(p, s_idx, p_idx, None, &mut next_fallback_id, &mut out);
            }
        }
        for f in &sec.footers {
            for (p_idx, p) in f.paragraphs.iter().enumerate() {
                collect_changes_in_para(p, s_idx, p_idx, None, &mut next_fallback_id, &mut out);
            }
        }
    }

    out
}

fn collect_changes_in_para(
    p: &Paragraph,
    section: usize,
    paragraph: usize,
    table_location: Option<TableCellLocation>,
    fallback_id: &mut u32,
    out: &mut Vec<TrackedChangeEntry>,
) {
    let mut char_cursor = 0usize;
    let mut table_idx = 0usize;

    for run in &p.runs {
        if !run.text.is_empty() {
            char_cursor += run.text.chars().count();
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Field(f) => {
                    if let Some(parsed) = parse_track_field(f) {
                        let id = if parsed.id != 0 {
                            parsed.id
                        } else {
                            let id = *fallback_id;
                            *fallback_id += 1;
                            id
                        };
                        let char_len = f.text.chars().count();
                        out.push(TrackedChangeEntry {
                            id,
                            kind: parsed.kind,
                            author: parsed.author,
                            timestamp: parsed.timestamp,
                            section,
                            paragraph,
                            table_location,
                            char_offset: char_cursor,
                            char_len,
                            text: f.text.clone(),
                            scope: parsed.scope,
                            original_char_shape_id: parsed.orig_cs,
                        });
                        char_cursor += char_len;
                    } else if !f.text.is_empty() {
                        char_cursor += f.text.chars().count();
                    }
                }
                InlineControl::Table(tbl) => {
                    let cur_tbl_idx = table_idx;
                    table_idx += 1;
                    for (r_idx, row) in tbl.rows.iter().enumerate() {
                        for cell in &row.cells {
                            for (cp_idx, cp) in cell.paragraphs.iter().enumerate() {
                                let loc = TableCellLocation {
                                    table_index: cur_tbl_idx,
                                    row: r_idx,
                                    col: cell.col as usize,
                                    cell_paragraph: cp_idx,
                                };
                                collect_changes_in_para(
                                    cp,
                                    section,
                                    paragraph,
                                    Some(loc),
                                    fallback_id,
                                    out,
                                );
                            }
                        }
                    }
                }
                InlineControl::TextBox(tb) => {
                    for cp in &tb.paragraphs {
                        collect_changes_in_para(
                            cp,
                            section,
                            paragraph,
                            table_location,
                            fallback_id,
                            out,
                        );
                    }
                }
                InlineControl::Shape(sh) => {
                    for cp in &sh.paragraphs {
                        collect_changes_in_para(
                            cp,
                            section,
                            paragraph,
                            table_location,
                            fallback_id,
                            out,
                        );
                    }
                }
                InlineControl::Footnote(fn_obj) => {
                    for cp in &fn_obj.paragraphs {
                        collect_changes_in_para(
                            cp,
                            section,
                            paragraph,
                            table_location,
                            fallback_id,
                            out,
                        );
                    }
                }
                _ => {}
            }
        }
    }
}

/// Accepts all tracked changes in `doc`.
pub fn accept_all(doc: &mut Document) -> ReviewReport {
    resolve_with_filter(doc, ReviewAction::Accept, &|_, _, _, _, _| true)
}

/// Rejects all tracked changes in `doc`.
pub fn reject_all(doc: &mut Document) -> ReviewReport {
    resolve_with_filter(doc, ReviewAction::Reject, &|_, _, _, _, _| true)
}

/// Accepts all tracked changes authored by `author`.
pub fn accept_by_author(doc: &mut Document, author: &str) -> ReviewReport {
    resolve_with_filter(doc, ReviewAction::Accept, &|parsed, _, _, _, _| {
        parsed.author == author
    })
}

/// Rejects all tracked changes authored by `author`.
pub fn reject_by_author(doc: &mut Document, author: &str) -> ReviewReport {
    resolve_with_filter(doc, ReviewAction::Reject, &|parsed, _, _, _, _| {
        parsed.author == author
    })
}

/// Accepts all tracked changes overlapping `range`.
pub fn accept_range(doc: &mut Document, range: DocumentRange) -> ReviewReport {
    resolve_with_filter(
        doc,
        ReviewAction::Accept,
        &|_, section, paragraph, char_start, char_end| {
            range.intersects_span(section, paragraph, char_start, char_end)
        },
    )
}

/// Rejects all tracked changes overlapping `range`.
pub fn reject_range(doc: &mut Document, range: DocumentRange) -> ReviewReport {
    resolve_with_filter(
        doc,
        ReviewAction::Reject,
        &|_, section, paragraph, char_start, char_end| {
            range.intersects_span(section, paragraph, char_start, char_end)
        },
    )
}

/// Accepts a single tracked change by numeric ID.
pub fn accept_by_id(doc: &mut Document, id: u32) -> ReviewReport {
    resolve_with_filter(doc, ReviewAction::Accept, &|parsed, _, _, _, _| {
        parsed.id == id
    })
}

/// Rejects a single tracked change by numeric ID.
pub fn reject_by_id(doc: &mut Document, id: u32) -> ReviewReport {
    resolve_with_filter(doc, ReviewAction::Reject, &|parsed, _, _, _, _| {
        parsed.id == id
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParaOutcome {
    Keep,
    RemoveParagraph,
    RemoveSection,
}

fn resolve_with_filter<F>(doc: &mut Document, action: ReviewAction, predicate: &F) -> ReviewReport
where
    F: Fn(&ParsedTrackField, usize, usize, usize, usize) -> bool,
{
    let accept = matches!(action, ReviewAction::Accept);
    let mut report = ReviewReport {
        action: Some(action),
        ..ReviewReport::default()
    };

    let mut sections_to_remove = Vec::new();
    for (s_idx, sec) in doc.sections.iter_mut().enumerate() {
        let mut section_marked_removed = false;
        let mut kept_paras = Vec::with_capacity(sec.paragraphs.len());

        for (p_idx, mut para) in sec.paragraphs.drain(..).enumerate() {
            match resolve_paragraph(&mut para, s_idx, p_idx, accept, predicate, &mut report) {
                ParaOutcome::Keep => kept_paras.push(para),
                ParaOutcome::RemoveParagraph => {
                    report.paragraphs_removed += 1;
                }
                ParaOutcome::RemoveSection => {
                    report.paragraphs_removed += 1;
                    section_marked_removed = true;
                }
            }
        }
        sec.paragraphs = kept_paras;

        for h in &mut sec.headers {
            resolve_paragraph_list(&mut h.paragraphs, s_idx, accept, predicate, &mut report);
        }
        for f in &mut sec.footers {
            resolve_paragraph_list(&mut f.paragraphs, s_idx, accept, predicate, &mut report);
        }

        if section_marked_removed && sec.paragraphs.is_empty() {
            sections_to_remove.push(s_idx);
        }
    }

    for s_idx in sections_to_remove.into_iter().rev() {
        if doc.sections.len() > 1 {
            doc.sections.remove(s_idx);
            report.sections_removed += 1;
        }
    }

    report.remaining_changes = list_changes(doc).len();
    report
}

fn resolve_paragraph_list<F>(
    paragraphs: &mut Vec<Paragraph>,
    section: usize,
    accept: bool,
    predicate: &F,
    report: &mut ReviewReport,
) where
    F: Fn(&ParsedTrackField, usize, usize, usize, usize) -> bool,
{
    let mut kept = Vec::with_capacity(paragraphs.len());
    for (p_idx, mut para) in paragraphs.drain(..).enumerate() {
        match resolve_paragraph(&mut para, section, p_idx, accept, predicate, report) {
            ParaOutcome::Keep => kept.push(para),
            ParaOutcome::RemoveParagraph | ParaOutcome::RemoveSection => {
                report.paragraphs_removed += 1;
            }
        }
    }
    *paragraphs = kept;
}

fn resolve_paragraph<F>(
    para: &mut Paragraph,
    section: usize,
    paragraph: usize,
    accept: bool,
    predicate: &F,
    report: &mut ReviewReport,
) -> ParaOutcome
where
    F: Fn(&ParsedTrackField, usize, usize, usize, usize) -> bool,
{
    let mut new_runs = Vec::with_capacity(para.runs.len());
    let mut char_cursor = 0usize;
    let mut outcome = ParaOutcome::Keep;

    for mut run in para.runs.drain(..) {
        if !run.text.is_empty() {
            char_cursor += run.text.chars().count();
        }
        match &mut run.control {
            Some(InlineControl::Field(f)) => {
                if let Some(parsed) = parse_track_field(f) {
                    let char_len = f.text.chars().count();
                    let char_start = char_cursor;
                    let char_end = char_cursor + char_len;
                    char_cursor = char_end;

                    if !predicate(&parsed, section, paragraph, char_start, char_end) {
                        new_runs.push(run);
                        continue;
                    }

                    record_resolved_kind(parsed.kind, report);

                    match parsed.kind {
                        TrackChangeKind::Insert => {
                            if accept {
                                if !f.text.is_empty() {
                                    new_runs.push(Run::text(run.char_shape_id, f.text.clone()));
                                }
                            } else {
                                // Rejecting a paragraph/section-scoped insertion removes the paragraph/section.
                                match parsed.scope {
                                    ChangeScope::Paragraph => {
                                        outcome = ParaOutcome::RemoveParagraph;
                                    }
                                    ChangeScope::Section => {
                                        outcome = ParaOutcome::RemoveSection;
                                    }
                                    ChangeScope::Inline | ChangeScope::TableRow => {}
                                }
                            }
                        }
                        TrackChangeKind::Delete => {
                            if accept {
                                // Accepting a paragraph/section-scoped deletion removes the paragraph/section.
                                match parsed.scope {
                                    ChangeScope::Paragraph => {
                                        outcome = ParaOutcome::RemoveParagraph;
                                    }
                                    ChangeScope::Section => {
                                        outcome = ParaOutcome::RemoveSection;
                                    }
                                    ChangeScope::Inline | ChangeScope::TableRow => {}
                                }
                            } else if !f.text.is_empty() {
                                new_runs.push(Run::text(run.char_shape_id, f.text.clone()));
                            }
                        }
                        TrackChangeKind::Format => {
                            let target_cs = if accept {
                                run.char_shape_id
                            } else {
                                parsed.orig_cs.unwrap_or(run.char_shape_id)
                            };
                            if !f.text.is_empty() {
                                new_runs.push(Run::text(target_cs, f.text.clone()));
                            }
                        }
                    }
                    continue;
                }
                if !f.text.is_empty() {
                    char_cursor += f.text.chars().count();
                }
                new_runs.push(run);
            }
            Some(InlineControl::Table(tbl)) => {
                resolve_table(tbl, section, paragraph, accept, predicate, report);
                new_runs.push(run);
            }
            Some(InlineControl::TextBox(tb)) => {
                resolve_paragraph_list(&mut tb.paragraphs, section, accept, predicate, report);
                new_runs.push(run);
            }
            Some(InlineControl::Shape(sh)) => {
                resolve_paragraph_list(&mut sh.paragraphs, section, accept, predicate, report);
                new_runs.push(run);
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                resolve_paragraph_list(&mut fn_obj.paragraphs, section, accept, predicate, report);
                new_runs.push(run);
            }
            _ => new_runs.push(run),
        }
    }

    coalesce_adjacent_text_runs(&mut new_runs);
    para.runs = new_runs;
    para.line_segs.clear();
    outcome
}

fn resolve_table<F>(
    tbl: &mut Table,
    section: usize,
    paragraph: usize,
    accept: bool,
    predicate: &F,
    report: &mut ReviewReport,
) where
    F: Fn(&ParsedTrackField, usize, usize, usize, usize) -> bool,
{
    let mut kept_rows = Vec::with_capacity(tbl.rows.len());

    for mut row in tbl.rows.drain(..) {
        // Check if this entire row is tagged with a matching `TableRow`-scoped track change.
        let row_action = inspect_table_row_scope(&row, section, paragraph, accept, predicate);
        if row_action == RowResolution::RemoveRow {
            // Count any remaining track-change fields inside this dropped row for reporting.
            for cell in &row.cells {
                for cp in &cell.paragraphs {
                    count_track_fields_in_para(cp, report);
                }
            }
            report.table_rows_removed += 1;
            continue;
        }

        for cell in &mut row.cells {
            let mut kept_cell_paras = Vec::with_capacity(cell.paragraphs.len());
            for (cp_idx, mut cp) in cell.paragraphs.drain(..).enumerate() {
                let res = resolve_paragraph(&mut cp, section, paragraph, accept, predicate, report);
                if res == ParaOutcome::Keep {
                    kept_cell_paras.push(cp);
                } else {
                    // Always keep at least one empty paragraph if a cell would otherwise lose all paragraphs,
                    // except when other paragraphs remain.
                    let _ = cp_idx;
                    report.paragraphs_removed += 1;
                }
            }
            if kept_cell_paras.is_empty() {
                kept_cell_paras.push(Paragraph::default());
            }
            cell.paragraphs = kept_cell_paras;
        }
        kept_rows.push(row);
    }

    for (r_idx, row) in kept_rows.iter_mut().enumerate() {
        for cell in &mut row.cells {
            cell.row = r_idx as u16;
        }
    }
    tbl.row_count = kept_rows.len() as u16;
    tbl.rows = kept_rows;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowResolution {
    KeepRow,
    RemoveRow,
}

fn inspect_table_row_scope<F>(
    row: &crate::model::TableRow,
    section: usize,
    paragraph: usize,
    accept: bool,
    predicate: &F,
) -> RowResolution
where
    F: Fn(&ParsedTrackField, usize, usize, usize, usize) -> bool,
{
    for cell in &row.cells {
        for cp in &cell.paragraphs {
            for run in &cp.runs {
                if let Some(InlineControl::Field(f)) = &run.control
                    && let Some(parsed) = parse_track_field(f)
                    && parsed.scope == ChangeScope::TableRow
                    && predicate(&parsed, section, paragraph, 0, f.text.chars().count())
                {
                    let should_drop = (parsed.kind == TrackChangeKind::Delete && accept)
                        || (parsed.kind == TrackChangeKind::Insert && !accept);
                    if should_drop {
                        return RowResolution::RemoveRow;
                    }
                }
            }
        }
    }
    RowResolution::KeepRow
}

fn count_track_fields_in_para(p: &Paragraph, report: &mut ReviewReport) {
    for run in &p.runs {
        if let Some(InlineControl::Field(f)) = &run.control
            && let Some(parsed) = parse_track_field(f)
        {
            record_resolved_kind(parsed.kind, report);
        }
    }
}

fn record_resolved_kind(kind: TrackChangeKind, report: &mut ReviewReport) {
    report.resolved_count += 1;
    match kind {
        TrackChangeKind::Insert => report.insertions_resolved += 1,
        TrackChangeKind::Delete => report.deletions_resolved += 1,
        TrackChangeKind::Format => report.formats_resolved += 1,
    }
}

/// Coalesces adjacent pure-text runs sharing the same `char_shape_id` and drops empty text runs.
pub(crate) fn coalesce_adjacent_text_runs(runs: &mut Vec<Run>) {
    let mut out: Vec<Run> = Vec::with_capacity(runs.len());
    for run in runs.drain(..) {
        if run.control.is_none() && run.text.is_empty() {
            continue;
        }
        if run.control.is_none()
            && let Some(prev) = out.last_mut()
            && prev.control.is_none()
            && prev.char_shape_id == run.char_shape_id
        {
            prev.text.push_str(&run.text);
            continue;
        }
        out.push(run);
    }
    *runs = out;
}

// ---------------------------------------------------------------------------
// DocumentLossless Track-Change Synchronization & Review Helpers
// ---------------------------------------------------------------------------

/// Rebuilds `DocumentLossless` Hancom IR track-change tables (`doc_info_ext.track_changes`,
/// `doc_info_ext.track_change_authors`, `doc_info_ext.track_change_config`,
/// `paragraph_exts[..].track_change_markers`, and `file_header` `FLAG_TRACK_CHANGES`)
/// directly from the canonical inline track-change markup in `lossless.document`.
pub fn sync_lossless_track_changes(lossless: &mut DocumentLossless) {
    let entries = list_changes(&lossless.document);

    // Clear stale markers first
    for p_ext in lossless.paragraph_exts.values_mut() {
        p_ext.track_change_markers.clear();
    }
    lossless.doc_info_ext.track_changes.clear();
    lossless.doc_info_ext.track_change_authors.clear();

    if entries.is_empty() {
        lossless
            .file_header
            .set_flag(FileHeader::FLAG_TRACK_CHANGES, false);
        lossless.doc_info_ext.track_change_config = None;
        return;
    }

    const AUTHOR_PALETTE: [ColorRef; 6] = [
        ColorRef::rgb(200, 35, 51),
        ColorRef::rgb(25, 118, 210),
        ColorRef::rgb(46, 125, 50),
        ColorRef::rgb(142, 36, 170),
        ColorRef::rgb(230, 81, 0),
        ColorRef::rgb(0, 131, 143),
    ];

    let mut author_ids: BTreeMap<String, u32> = BTreeMap::new();
    for entry in &entries {
        let next_aid = author_ids.len() as u32;
        let author_id = *author_ids.entry(entry.author.clone()).or_insert_with(|| {
            let color = AUTHOR_PALETTE[(next_aid as usize) % AUTHOR_PALETTE.len()];
            lossless
                .doc_info_ext
                .track_change_authors
                .push(TrackChangeAuthor {
                    id: next_aid,
                    name: entry.author.clone(),
                    mark: true,
                    color: Some(color),
                    raw_data: None,
                });
            next_aid
        });

        lossless
            .doc_info_ext
            .track_changes
            .push(entry.to_model_track_change(author_id));

        if entry.table_location.is_none() {
            let p_ext = lossless
                .paragraph_exts
                .entry((entry.section, entry.paragraph))
                .or_default();
            let (begin_kind, end_kind) = match entry.kind {
                TrackChangeKind::Insert | TrackChangeKind::Format => (
                    TrackChangeMarkerKind::InsertBegin,
                    TrackChangeMarkerKind::InsertEnd,
                ),
                TrackChangeKind::Delete => (
                    TrackChangeMarkerKind::DeleteBegin,
                    TrackChangeMarkerKind::DeleteEnd,
                ),
            };
            let para_end = matches!(entry.scope, ChangeScope::Paragraph | ChangeScope::Section);
            p_ext.track_change_markers.push(TrackChangeMarker {
                pos: entry.char_offset as u32,
                tc_id: entry.id,
                kind: begin_kind,
                para_end,
            });
            p_ext.track_change_markers.push(TrackChangeMarker {
                pos: (entry.char_offset + entry.char_len) as u32,
                tc_id: entry.id,
                kind: end_kind,
                para_end,
            });
        }
    }

    lossless
        .file_header
        .set_flag(FileHeader::FLAG_TRACK_CHANGES, true);
    lossless.doc_info_ext.track_change_config = Some(TrackChangeConfig {
        flags: 1,
        view_mode: TrackChangeViewMode::Markup,
        raw_data: None,
    });
}

/// Lists tracked changes inside a [`DocumentLossless`].
pub fn list_changes_lossless(lossless: &DocumentLossless) -> Vec<TrackedChangeEntry> {
    list_changes(&lossless.document)
}

/// Accepts all tracked changes on a [`DocumentLossless`] and synchronizes `DocInfoExt`/`ParagraphExt`.
pub fn accept_all_lossless(lossless: &mut DocumentLossless) -> ReviewReport {
    let report = accept_all(&mut lossless.document);
    sync_lossless_track_changes(lossless);
    report
}

/// Rejects all tracked changes on a [`DocumentLossless`] and synchronizes `DocInfoExt`/`ParagraphExt`.
pub fn reject_all_lossless(lossless: &mut DocumentLossless) -> ReviewReport {
    let report = reject_all(&mut lossless.document);
    sync_lossless_track_changes(lossless);
    report
}
