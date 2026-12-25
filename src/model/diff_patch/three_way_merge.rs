//! Field-Level 3-Way Structural Document Merge Engine (`merge_documents`).
//!
//! Performs true AST-aware 3-way merging of `(base, ours, theirs)` [`Document`]s:
//! - Independent edits to different paragraphs, sections, headers/footers, and metadata fields.
//! - Independent edits to different runs within the same paragraph, plus token-level diff3
//!   text merging within a single run.
//! - Independent edits to different cells within the same [`Table`], plus field-level cell
//!   property merges (`formula`, `vertical_align`, `border_fill_id`, `col_span`/`row_span`, `paragraphs`).
//! - Independent formatting field merges on resolved [`CharShape`] and [`ParaShape`] values
//!   (e.g., `ours` sets `bold = true` while `theirs` sets `text_color = RED` → both preserved!).
//! - Structured [`MergeConflict`] reporting carrying `Base`/`Ours`/`Theirs` payloads and
//!   all four [`ConflictPolicy`] resolution strategies (`Ours`, `Theirs`, `MarkInline`, `Fail`).

use crate::model::Document;
use crate::model::diff_patch::patience_myers::{
    RawEditOp, SeqEdit, SequenceDiffConfig, diff_paragraph_sequences, diff_table_row_sequences,
    fingerprint_run_content, patience_myers_raw, text_similarity, tokenize_words,
};
use crate::model::diff_patch::{
    PatchError, controls_equal, header_footers_equal, paragraphs_equal, runs_equal,
    table_cells_equal, tables_equal,
};
use crate::model::docinfo::{BorderFill, CharShape, DocInfo, DocumentSummary, FontFace, ParaShape};
use crate::model::paragraph::{
    EquationObject, FieldControl, FootnoteObject, InlineControl, Paragraph, PictureObject, Run,
    ShapeObject, TextBoxObject,
};
use crate::model::section::{ColumnDef, HeaderFooter, PageDef, Section};
use crate::model::table::{Table, TableCell, TableRow};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

// ── Public Types ────────────────────────────────────────────────────────────

/// Policy controlling how genuine 3-way merge conflicts are handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ConflictPolicy {
    /// Favor `ours` on conflict while still recording every [`MergeConflict`].
    #[default]
    Ours,
    /// Favor `theirs` on conflict while still recording every [`MergeConflict`].
    Theirs,
    /// Insert inline conflict markers (`<<<<<<< OURS` / `=======` / `>>>>>>> THEIRS`) for text
    /// and paragraph conflicts, falling back to `ours` for scalar attributes while recording conflicts.
    MarkInline,
    /// Return `Err(PatchError::MergeConflictFailure(count))` if any conflict occurs.
    Fail,
}

/// Semantic category of a [`MergeConflict`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConflictKind {
    DocumentHeader,
    MetadataField,
    PageSetup,
    HeaderFooter,
    ParagraphContent,
    ParagraphAttribute,
    ParagraphMoveDelete,
    RunText,
    RunFormatting,
    CharShapeField,
    ParaShapeField,
    BorderFillField,
    TableProperty,
    TableRowStructure,
    TableCellContent,
    TableCellSpan,
}

/// Structured AST path identifying the exact location of a [`MergeConflict`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConflictPath {
    pub section_idx: Option<usize>,
    pub para_idx: Option<usize>,
    pub run_idx: Option<usize>,
    pub table_cell: Option<(usize, usize)>,
    pub field: String,
}

impl ConflictPath {
    pub fn doc_field(field: impl Into<String>) -> Self {
        let f = field.into();
        Self {
            section_idx: None,
            para_idx: None,
            run_idx: None,
            table_cell: None,
            field: f,
        }
    }

    pub fn section(section_idx: usize, field: impl Into<String>) -> Self {
        Self {
            section_idx: Some(section_idx),
            para_idx: None,
            run_idx: None,
            table_cell: None,
            field: field.into(),
        }
    }

    pub fn paragraph(section_idx: usize, para_idx: usize, field: impl Into<String>) -> Self {
        Self {
            section_idx: Some(section_idx),
            para_idx: Some(para_idx),
            run_idx: None,
            table_cell: None,
            field: field.into(),
        }
    }

    pub fn run(
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        field: impl Into<String>,
    ) -> Self {
        Self {
            section_idx: Some(section_idx),
            para_idx: Some(para_idx),
            run_idx: Some(run_idx),
            table_cell: None,
            field: field.into(),
        }
    }

    pub fn table_cell(
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        row: usize,
        col: usize,
        field: impl Into<String>,
    ) -> Self {
        Self {
            section_idx: Some(section_idx),
            para_idx: Some(para_idx),
            run_idx: Some(run_idx),
            table_cell: Some((row, col)),
            field: field.into(),
        }
    }
}

/// Typed value carried inside `base` / `ours` / `theirs` fields of a [`MergeConflict`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ConflictPayload {
    Text(String),
    Scalar(String),
    Paragraph(Box<Paragraph>),
    Run(Box<Run>),
    CharShape(Box<CharShape>),
    ParaShape(Box<ParaShape>),
    TableCell(Box<TableCell>),
    Absent,
}

/// Structured 3-way merge conflict record carrying `Base`, `Ours`, and `Theirs` payloads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeConflict {
    pub id: usize,
    pub kind: ConflictKind,
    pub path: ConflictPath,
    pub description: String,
    pub base: ConflictPayload,
    pub ours: ConflictPayload,
    pub theirs: ConflictPayload,
    pub resolved_with: ConflictPolicy,
}

/// Aggregated statistics from a 3-way structural document merge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeStats {
    pub clean_merges: usize,
    pub metadata_merges: usize,
    pub page_setup_merges: usize,
    pub paragraph_level_merges: usize,
    pub run_level_merges: usize,
    pub field_level_style_merges: usize,
    pub table_cell_merges: usize,
    pub conflicts_detected: usize,
    pub conflicts_auto_resolved: usize,
}

/// Complete output of a 3-way structural merge.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeOutcome {
    pub document: Document,
    pub conflicts: Vec<MergeConflict>,
    pub stats: MergeStats,
}

impl MergeOutcome {
    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty()
    }
}

// ── Public Entrypoints ──────────────────────────────────────────────────────

/// Perform a field-level 3-way structural merge of `(base, ours, theirs)` using
/// default [`ConflictPolicy::Ours`] (recording all conflicts in [`MergeOutcome::conflicts`]).
pub fn merge_documents(base: &Document, ours: &Document, theirs: &Document) -> MergeOutcome {
    let mut engine = MergeEngine::new(base, ours, theirs, ConflictPolicy::Ours);
    engine.run()
}

/// Perform a field-level 3-way structural merge under an explicit [`ConflictPolicy`].
///
/// Under [`ConflictPolicy::Fail`], returns `Err(PatchError::MergeConflictFailure(count))`
/// when one or more conflicts are detected.
pub fn merge_documents_with_policy(
    base: &Document,
    ours: &Document,
    theirs: &Document,
    policy: ConflictPolicy,
) -> Result<MergeOutcome, PatchError> {
    let mut engine = MergeEngine::new(base, ours, theirs, policy);
    let outcome = engine.run();
    if policy == ConflictPolicy::Fail && !outcome.conflicts.is_empty() {
        return Err(PatchError::MergeConflictFailure(outcome.conflicts.len()));
    }
    Ok(outcome)
}

// ── Style & Resource Interning Pool ─────────────────────────────────────────

/// Unified `DocInfo` pool that deduplicates and interns fonts, `BorderFill`s,
/// `CharShape`s, `ParaShape`s, and `BinDataItem`s across `(base, ours, theirs)`.
struct MergeStylePool {
    doc_info: DocInfo,
}

impl MergeStylePool {
    fn from_base(base_doc_info: &DocInfo) -> Self {
        Self {
            doc_info: base_doc_info.clone(),
        }
    }

    fn intern_font_by_name(&mut self, src: &DocInfo, src_font_id: u16) -> u16 {
        let Some(src_face) = src
            .fonts
            .iter()
            .find(|f| f.id == src_font_id)
            .or_else(|| src.fonts.get(src_font_id as usize))
        else {
            return src_font_id;
        };
        if let Some(existing) = self
            .doc_info
            .fonts
            .iter()
            .find(|f| f.name == src_face.name && f.script == src_face.script)
        {
            return existing.id;
        }
        let new_id = self.doc_info.fonts.len() as u16;
        let mut cloned = src_face.clone();
        cloned.id = new_id;
        self.doc_info.fonts.push(cloned);
        new_id
    }

    fn intern_border_fill(&mut self, bf: &BorderFill) -> u16 {
        let mut norm = bf.clone();
        norm.id = 0;
        for existing in &self.doc_info.border_fills {
            let mut ex_norm = existing.clone();
            ex_norm.id = 0;
            if ex_norm == norm {
                return existing.id;
            }
        }
        let new_id = self.doc_info.border_fills.len() as u16;
        norm.id = new_id;
        self.doc_info.border_fills.push(norm);
        new_id
    }

    fn intern_char_shape(&mut self, mut cs: CharShape) -> u16 {
        cs.id = 0;
        cs.raw_attr = cs.encode_hwp5_attr();
        cs.raw_data = None;
        for existing in &self.doc_info.char_shapes {
            let mut ex_norm = existing.clone();
            ex_norm.id = 0;
            ex_norm.raw_attr = ex_norm.encode_hwp5_attr();
            ex_norm.raw_data = None;
            if ex_norm == cs {
                return existing.id;
            }
        }
        self.doc_info.push_char_shape(cs)
    }

    fn intern_para_shape(&mut self, mut ps: ParaShape) -> u16 {
        ps.id = 0;
        ps.raw_attrs = ps.encode_hwp5_attrs();
        ps.raw_data = None;
        for existing in &self.doc_info.para_shapes {
            let mut ex_norm = existing.clone();
            ex_norm.id = 0;
            ex_norm.raw_attrs = ex_norm.encode_hwp5_attrs();
            ex_norm.raw_data = None;
            if ex_norm == ps {
                return existing.id;
            }
        }
        self.doc_info.push_para_shape(ps)
    }

    fn intern_bin_item(&mut self, src: &DocInfo, src_bin_id: u16) -> u16 {
        let Some(item) = src.bin_data.iter().find(|b| b.id == src_bin_id) else {
            return src_bin_id;
        };
        if let Some(existing) = self
            .doc_info
            .bin_data
            .iter()
            .find(|b| b.ext.eq_ignore_ascii_case(&item.ext) && b.data == item.data)
        {
            return existing.id;
        }
        let next_id = self
            .doc_info
            .bin_data
            .iter()
            .map(|b| b.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let mut cloned = item.clone();
        cloned.id = next_id;
        self.doc_info.bin_data.push(cloned);
        next_id
    }

    fn import_char_shape(&mut self, src: &DocInfo, src_cs_id: u16) -> u16 {
        let mut cs = src.char_shape(src_cs_id);
        for slot in &mut cs.font_ids {
            *slot = self.intern_font_by_name(src, *slot);
        }
        if let Some(bf_id) = cs.border_fill_id {
            let bf = src.border_fill(bf_id);
            cs.border_fill_id = Some(self.intern_border_fill(&bf));
        }
        self.intern_char_shape(cs)
    }

    fn import_para_shape(&mut self, src: &DocInfo, src_ps_id: u16) -> u16 {
        let mut ps = src.para_shape(src_ps_id);
        let bf = src.border_fill(ps.border_fill_id);
        ps.border_fill_id = self.intern_border_fill(&bf);
        self.intern_para_shape(ps)
    }

    fn import_border_fill(&mut self, src: &DocInfo, src_bf_id: u16) -> u16 {
        let bf = src.border_fill(src_bf_id);
        self.intern_border_fill(&bf)
    }

    fn import_paragraph(&mut self, src: &DocInfo, para: &Paragraph) -> Paragraph {
        let mut out = para.clone();
        out.para_shape_id = self.import_para_shape(src, para.para_shape_id);
        for run in &mut out.runs {
            *run = self.import_run(src, run);
        }
        out
    }

    fn import_run(&mut self, src: &DocInfo, run: &Run) -> Run {
        let mut out = run.clone();
        out.char_shape_id = self.import_char_shape(src, run.char_shape_id);
        if let Some(ctrl) = &mut out.control {
            self.remap_inline_control(src, ctrl);
        }
        out
    }

    fn import_table_cell(&mut self, src: &DocInfo, cell: &TableCell) -> TableCell {
        let mut out = cell.clone();
        out.border_fill_id = self.import_border_fill(src, cell.border_fill_id);
        out.paragraphs = cell
            .paragraphs
            .iter()
            .map(|p| self.import_paragraph(src, p))
            .collect();
        out
    }

    fn import_table_row(&mut self, src: &DocInfo, row: &TableRow) -> TableRow {
        TableRow {
            cells: row
                .cells
                .iter()
                .map(|c| self.import_table_cell(src, c))
                .collect(),
        }
    }

    fn remap_inline_control(&mut self, src: &DocInfo, ctrl: &mut InlineControl) {
        match ctrl {
            InlineControl::Table(t) => {
                t.border_fill_id = self.import_border_fill(src, t.border_fill_id);
                for row in &mut t.rows {
                    for cell in &mut row.cells {
                        cell.border_fill_id = self.import_border_fill(src, cell.border_fill_id);
                        for p in &mut cell.paragraphs {
                            *p = self.import_paragraph(src, p);
                        }
                    }
                }
            }
            InlineControl::Picture(pic) => {
                pic.bin_item_id = self.intern_bin_item(src, pic.bin_item_id);
            }
            InlineControl::Emf(emf) => {
                emf.bin_item_id = self.intern_bin_item(src, emf.bin_item_id);
            }
            InlineControl::TextBox(tb) => {
                tb.border_fill_id = self.import_border_fill(src, tb.border_fill_id);
                for p in &mut tb.paragraphs {
                    *p = self.import_paragraph(src, p);
                }
            }
            InlineControl::Shape(sh) => {
                for p in &mut sh.paragraphs {
                    *p = self.import_paragraph(src, p);
                }
            }
            InlineControl::Footnote(note) => {
                for p in &mut note.paragraphs {
                    *p = self.import_paragraph(src, p);
                }
            }
            InlineControl::Equation(_)
            | InlineControl::Field(_)
            | InlineControl::Chart(_)
            | InlineControl::Tab
            | InlineControl::LineBreak
            | InlineControl::PageBreak
            | InlineControl::ColumnBreak => {}
        }
    }

    fn import_header_footer(&mut self, src: &DocInfo, hf: &HeaderFooter) -> HeaderFooter {
        HeaderFooter {
            is_footer: hf.is_footer,
            target: hf.target,
            paragraphs: hf
                .paragraphs
                .iter()
                .map(|p| self.import_paragraph(src, p))
                .collect(),
        }
    }

    fn import_section(&mut self, src: &DocInfo, sec: &Section) -> Section {
        let mut out = sec.clone();
        out.headers = sec
            .headers
            .iter()
            .map(|hf| self.import_header_footer(src, hf))
            .collect();
        out.footers = sec
            .footers
            .iter()
            .map(|hf| self.import_header_footer(src, hf))
            .collect();
        for mp in &mut out.master_pages {
            mp.paragraphs = mp
                .paragraphs
                .iter()
                .map(|p| self.import_paragraph(src, p))
                .collect();
        }
        out.paragraphs = sec
            .paragraphs
            .iter()
            .map(|p| self.import_paragraph(src, p))
            .collect();
        out
    }

    fn normalize_char_shape(&mut self, src: &DocInfo, cs_id: u16) -> CharShape {
        let mut cs = src.char_shape(cs_id);
        for slot in &mut cs.font_ids {
            *slot = self.intern_font_by_name(src, *slot);
        }
        if let Some(bf_id) = cs.border_fill_id {
            let bf = src.border_fill(bf_id);
            cs.border_fill_id = Some(self.intern_border_fill(&bf));
        }
        cs.id = 0;
        cs.raw_attr = cs.encode_hwp5_attr();
        cs.raw_data = None;
        cs
    }

    fn normalize_para_shape(&mut self, src: &DocInfo, ps_id: u16) -> ParaShape {
        let mut ps = src.para_shape(ps_id);
        let bf = src.border_fill(ps.border_fill_id);
        ps.border_fill_id = self.intern_border_fill(&bf);
        ps.id = 0;
        ps.raw_attrs = ps.encode_hwp5_attrs();
        ps.raw_data = None;
        ps
    }
}

// ── Merge Engine ────────────────────────────────────────────────────────────

struct MergeEngine<'a> {
    base: &'a Document,
    ours: &'a Document,
    theirs: &'a Document,
    policy: ConflictPolicy,
    seq_cfg: SequenceDiffConfig,
    pool: MergeStylePool,
    conflicts: Vec<MergeConflict>,
    stats: MergeStats,
}

impl<'a> MergeEngine<'a> {
    fn new(
        base: &'a Document,
        ours: &'a Document,
        theirs: &'a Document,
        policy: ConflictPolicy,
    ) -> Self {
        Self {
            base,
            ours,
            theirs,
            policy,
            seq_cfg: SequenceDiffConfig::default(),
            pool: MergeStylePool::from_base(&base.doc_info),
            conflicts: Vec::new(),
            stats: MergeStats::default(),
        }
    }

    fn record_conflict(
        &mut self,
        kind: ConflictKind,
        path: ConflictPath,
        description: impl Into<String>,
        base: ConflictPayload,
        ours: ConflictPayload,
        theirs: ConflictPayload,
    ) {
        let id = self.conflicts.len();
        self.conflicts.push(MergeConflict {
            id,
            kind,
            path,
            description: description.into(),
            base,
            ours,
            theirs,
            resolved_with: self.policy,
        });
        self.stats.conflicts_detected += 1;
        if self.policy != ConflictPolicy::Fail {
            self.stats.conflicts_auto_resolved += 1;
        }
    }

    fn pick_conflict_value<T: Clone>(&self, ours: T, theirs: T) -> T {
        match self.policy {
            ConflictPolicy::Theirs => theirs,
            ConflictPolicy::Ours | ConflictPolicy::MarkInline | ConflictPolicy::Fail => ours,
        }
    }

    fn merge_scalar<T: Clone + PartialEq + std::fmt::Debug>(
        &mut self,
        b: &T,
        o: &T,
        t: &T,
        kind: ConflictKind,
        path: ConflictPath,
        label: &str,
    ) -> (T, bool) {
        if o == t {
            let changed = o != b;
            if changed {
                self.stats.clean_merges += 1;
            }
            return (o.clone(), changed);
        }
        if o == b {
            self.stats.clean_merges += 1;
            return (t.clone(), true);
        }
        if t == b {
            self.stats.clean_merges += 1;
            return (o.clone(), true);
        }
        self.record_conflict(
            kind,
            path,
            format!("conflicting edit to {label}"),
            ConflictPayload::Scalar(format!("{b:?}")),
            ConflictPayload::Scalar(format!("{o:?}")),
            ConflictPayload::Scalar(format!("{t:?}")),
        );
        (self.pick_conflict_value(o.clone(), t.clone()), true)
    }

    fn run(&mut self) -> MergeOutcome {
        // 1. Document header (format & version)
        let (format, _) = self.merge_scalar(
            &self.base.format,
            &self.ours.format,
            &self.theirs.format,
            ConflictKind::DocumentHeader,
            ConflictPath::doc_field("/format"),
            "document format",
        );
        let (version, _) = self.merge_scalar(
            &self.base.version,
            &self.ours.version,
            &self.theirs.version,
            ConflictKind::DocumentHeader,
            ConflictPath::doc_field("/version"),
            "document version",
        );

        // 2. Metadata summary (field-by-field)
        let summary =
            self.merge_summary(&self.base.summary, &self.ours.summary, &self.theirs.summary);

        // 3. Import any newly added Styles / Fonts / BinData from ours & theirs so DocInfo stays complete
        self.merge_auxiliary_doc_info();

        // 4. Sections
        let base_n = self.base.sections.len();
        let ours_n = self.ours.sections.len();
        let theirs_n = self.theirs.sections.len();
        let shared = base_n.min(ours_n).min(theirs_n);

        let mut merged_sections = Vec::with_capacity(ours_n.max(theirs_n));
        for sec_idx in 0..shared {
            let sec = self.merge_section(
                sec_idx,
                &self.base.sections[sec_idx],
                &self.ours.sections[sec_idx],
                &self.theirs.sections[sec_idx],
            );
            merged_sections.push(sec);
        }

        // Extra sections appended by ours and/or theirs
        let extra_ours = ours_n.saturating_sub(base_n);
        let extra_theirs = theirs_n.saturating_sub(base_n);
        for offset in 0..extra_ours {
            let mut sec = self
                .pool
                .import_section(&self.ours.doc_info, &self.ours.sections[base_n + offset]);
            sec.index = merged_sections.len();
            merged_sections.push(sec);
            self.stats.clean_merges += 1;
        }
        for offset in 0..extra_theirs {
            let candidate = self.pool.import_section(
                &self.theirs.doc_info,
                &self.theirs.sections[base_n + offset],
            );
            // Avoid duplicating identical appended section
            let dup = offset < extra_ours
                && merged_sections
                    .get(shared + offset)
                    .is_some_and(|existing| {
                        existing.paragraphs.len() == candidate.paragraphs.len()
                            && existing
                                .paragraphs
                                .iter()
                                .zip(candidate.paragraphs.iter())
                                .all(|(a, b)| paragraphs_equal(a, b))
                    });
            if !dup {
                let mut sec = candidate;
                sec.index = merged_sections.len();
                merged_sections.push(sec);
                self.stats.clean_merges += 1;
            }
        }

        // 5. Unsupported elements union
        let mut unsupported_set: BTreeSet<String> = BTreeSet::new();
        for s in self
            .ours
            .unsupported_elements
            .iter()
            .chain(self.theirs.unsupported_elements.iter())
        {
            unsupported_set.insert(s.clone());
        }

        let document = Document {
            format,
            version,
            summary,
            doc_info: self.pool.doc_info.clone(),
            sections: merged_sections,
            unsupported_elements: unsupported_set.into_iter().collect(),
        };

        MergeOutcome {
            document,
            conflicts: std::mem::take(&mut self.conflicts),
            stats: self.stats.clone(),
        }
    }

    fn merge_auxiliary_doc_info(&mut self) {
        // Ensure all named fonts from ours & theirs are available in the merged font table
        for f in &self.ours.doc_info.fonts {
            if !self
                .pool
                .doc_info
                .fonts
                .iter()
                .any(|ex| ex.name == f.name && ex.script == f.script)
            {
                let mut cloned: FontFace = f.clone();
                cloned.id = self.pool.doc_info.fonts.len() as u16;
                self.pool.doc_info.fonts.push(cloned);
            }
        }
        for f in &self.theirs.doc_info.fonts {
            if !self
                .pool
                .doc_info
                .fonts
                .iter()
                .any(|ex| ex.name == f.name && ex.script == f.script)
            {
                let mut cloned: FontFace = f.clone();
                cloned.id = self.pool.doc_info.fonts.len() as u16;
                self.pool.doc_info.fonts.push(cloned);
            }
        }
    }

    fn merge_summary(
        &mut self,
        b: &DocumentSummary,
        o: &DocumentSummary,
        t: &DocumentSummary,
    ) -> DocumentSummary {
        let mut merge_str = |field: &str, bv: &str, ov: &str, tv: &str| -> String {
            if ov == tv {
                if ov != bv {
                    self.stats.clean_merges += 1;
                    self.stats.metadata_merges += 1;
                }
                return ov.to_string();
            }
            if ov == bv {
                self.stats.clean_merges += 1;
                self.stats.metadata_merges += 1;
                return tv.to_string();
            }
            if tv == bv {
                self.stats.clean_merges += 1;
                self.stats.metadata_merges += 1;
                return ov.to_string();
            }
            self.record_conflict(
                ConflictKind::MetadataField,
                ConflictPath::doc_field(format!("/summary/{field}")),
                format!("conflicting edit to summary.{field}"),
                ConflictPayload::Text(bv.to_string()),
                ConflictPayload::Text(ov.to_string()),
                ConflictPayload::Text(tv.to_string()),
            );
            match self.policy {
                ConflictPolicy::Theirs => tv.to_string(),
                ConflictPolicy::MarkInline => {
                    format!("<<<<<<< OURS\n{ov}\n=======\n{tv}\n>>>>>>> THEIRS")
                }
                ConflictPolicy::Ours | ConflictPolicy::Fail => ov.to_string(),
            }
        };

        DocumentSummary {
            title: merge_str("title", &b.title, &o.title, &t.title),
            author: merge_str("author", &b.author, &o.author, &t.author),
            subject: merge_str("subject", &b.subject, &o.subject, &t.subject),
            keywords: merge_str("keywords", &b.keywords, &o.keywords, &t.keywords),
            created: merge_str("created", &b.created, &o.created, &t.created),
            modified: merge_str("modified", &b.modified, &o.modified, &t.modified),
        }
    }

    fn merge_page_def(
        &mut self,
        section_idx: usize,
        b: &PageDef,
        o: &PageDef,
        t: &PageDef,
    ) -> PageDef {
        let mut changed = false;
        let (width, c) = self.merge_scalar(
            &b.width,
            &o.width,
            &t.width,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/page_def/width"),
            "page width",
        );
        changed |= c;
        let (height, c) = self.merge_scalar(
            &b.height,
            &o.height,
            &t.height,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/page_def/height"),
            "page height",
        );
        changed |= c;
        let (landscape, c) = self.merge_scalar(
            &b.landscape,
            &o.landscape,
            &t.landscape,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/page_def/landscape"),
            "page orientation",
        );
        changed |= c;
        let (left, c) = self.merge_scalar(
            &b.margins.left,
            &o.margins.left,
            &t.margins.left,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/page_def/margins/left"),
            "left margin",
        );
        changed |= c;
        let (right, c) = self.merge_scalar(
            &b.margins.right,
            &o.margins.right,
            &t.margins.right,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/page_def/margins/right"),
            "right margin",
        );
        changed |= c;
        let (top, c) = self.merge_scalar(
            &b.margins.top,
            &o.margins.top,
            &t.margins.top,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/page_def/margins/top"),
            "top margin",
        );
        changed |= c;
        let (bottom, c) = self.merge_scalar(
            &b.margins.bottom,
            &o.margins.bottom,
            &t.margins.bottom,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/page_def/margins/bottom"),
            "bottom margin",
        );
        changed |= c;
        let (header_margin, c) = self.merge_scalar(
            &b.header_margin,
            &o.header_margin,
            &t.header_margin,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/page_def/header_margin"),
            "header margin",
        );
        changed |= c;
        let (footer_margin, c) = self.merge_scalar(
            &b.footer_margin,
            &o.footer_margin,
            &t.footer_margin,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/page_def/footer_margin"),
            "footer margin",
        );
        changed |= c;
        let (gutter, c) = self.merge_scalar(
            &b.gutter,
            &o.gutter,
            &t.gutter,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/page_def/gutter"),
            "gutter",
        );
        changed |= c;

        if changed {
            self.stats.page_setup_merges += 1;
        }
        PageDef {
            width,
            height,
            landscape,
            margins: crate::units::Margins {
                left,
                right,
                top,
                bottom,
            },
            header_margin,
            footer_margin,
            gutter,
        }
    }

    fn merge_column_def(
        &mut self,
        section_idx: usize,
        b: &ColumnDef,
        o: &ColumnDef,
        t: &ColumnDef,
    ) -> ColumnDef {
        let (count, _) = self.merge_scalar(
            &b.count,
            &o.count,
            &t.count,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/column_def/count"),
            "column count",
        );
        let (gap, _) = self.merge_scalar(
            &b.gap,
            &o.gap,
            &t.gap,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/column_def/gap"),
            "column gap",
        );
        let (same_width, _) = self.merge_scalar(
            &b.same_width,
            &o.same_width,
            &t.same_width,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/column_def/same_width"),
            "column same_width",
        );
        let (separator_line, _) = self.merge_scalar(
            &b.separator_line,
            &o.separator_line,
            &t.separator_line,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/column_def/separator_line"),
            "column separator_line",
        );
        ColumnDef {
            count,
            gap,
            same_width,
            separator_line,
        }
    }

    fn merge_header_footer_list(
        &mut self,
        section_idx: usize,
        label: &str,
        b: &[HeaderFooter],
        o: &[HeaderFooter],
        t: &[HeaderFooter],
    ) -> Vec<HeaderFooter> {
        let o_eq_b = b.len() == o.len()
            && b.iter()
                .zip(o.iter())
                .all(|(x, y)| header_footers_equal(x, y));
        let t_eq_b = b.len() == t.len()
            && b.iter()
                .zip(t.iter())
                .all(|(x, y)| header_footers_equal(x, y));
        let o_eq_t = o.len() == t.len()
            && o.iter()
                .zip(t.iter())
                .all(|(x, y)| header_footers_equal(x, y));

        if o_eq_t || t_eq_b {
            if !o_eq_b {
                self.stats.clean_merges += 1;
            }
            return o
                .iter()
                .map(|hf| self.pool.import_header_footer(&self.ours.doc_info, hf))
                .collect();
        }
        if o_eq_b {
            self.stats.clean_merges += 1;
            return t
                .iter()
                .map(|hf| self.pool.import_header_footer(&self.theirs.doc_info, hf))
                .collect();
        }
        self.record_conflict(
            ConflictKind::HeaderFooter,
            ConflictPath::section(section_idx, format!("/{label}")),
            format!("conflicting edit to section {section_idx} {label}"),
            ConflictPayload::Scalar(format!("{} {label}", b.len())),
            ConflictPayload::Scalar(format!("{} {label}", o.len())),
            ConflictPayload::Scalar(format!("{} {label}", t.len())),
        );
        match self.policy {
            ConflictPolicy::Theirs => t
                .iter()
                .map(|hf| self.pool.import_header_footer(&self.theirs.doc_info, hf))
                .collect(),
            ConflictPolicy::Ours | ConflictPolicy::MarkInline | ConflictPolicy::Fail => o
                .iter()
                .map(|hf| self.pool.import_header_footer(&self.ours.doc_info, hf))
                .collect(),
        }
    }

    fn merge_section(
        &mut self,
        section_idx: usize,
        b: &Section,
        o: &Section,
        t: &Section,
    ) -> Section {
        let page_def = self.merge_page_def(section_idx, &b.page_def, &o.page_def, &t.page_def);
        let column_def =
            self.merge_column_def(section_idx, &b.column_def, &o.column_def, &t.column_def);
        let (vertical_mode, _) = self.merge_scalar(
            &b.vertical_mode,
            &o.vertical_mode,
            &t.vertical_mode,
            ConflictKind::PageSetup,
            ConflictPath::section(section_idx, "/vertical_mode"),
            "vertical_mode",
        );

        let headers = self.merge_header_footer_list(
            section_idx,
            "headers",
            &b.headers,
            &o.headers,
            &t.headers,
        );
        let footers = self.merge_header_footer_list(
            section_idx,
            "footers",
            &b.footers,
            &o.footers,
            &t.footers,
        );

        let paragraphs =
            self.merge_paragraph_list(section_idx, &b.paragraphs, &o.paragraphs, &t.paragraphs);

        Section {
            index: section_idx,
            page_def,
            column_def,
            vertical_mode,
            headers,
            footers,
            master_pages: o.master_pages.clone(),
            paragraphs,
        }
    }

    // ── Field-Level CharShape & ParaShape 3-Way Merge ───────────────────────

    fn merge_char_shape_values(
        &mut self,
        b: &CharShape,
        o: &CharShape,
        t: &CharShape,
        base_path: ConflictPath,
    ) -> CharShape {
        if o == t {
            return o.clone();
        }
        if o == b {
            self.stats.field_level_style_merges += 1;
            return t.clone();
        }
        if t == b {
            self.stats.field_level_style_merges += 1;
            return o.clone();
        }

        let mut merged = b.clone();
        let mut any_merged = false;

        macro_rules! merge_cs_field {
            ($field:ident) => {{
                let mut p = base_path.clone();
                p.field = format!("{}/{}", base_path.field, stringify!($field));
                let (val, changed) = self.merge_scalar(
                    &b.$field,
                    &o.$field,
                    &t.$field,
                    ConflictKind::CharShapeField,
                    p,
                    concat!("CharShape.", stringify!($field)),
                );
                merged.$field = val;
                any_merged |= changed;
            }};
        }

        // Merge each script's font_id independently
        for slot in 0..7 {
            let mut p = base_path.clone();
            p.field = format!("{}/font_ids/{slot}", base_path.field);
            let (val, changed) = self.merge_scalar(
                &b.font_ids[slot],
                &o.font_ids[slot],
                &t.font_ids[slot],
                ConflictKind::CharShapeField,
                p,
                "CharShape.font_ids",
            );
            merged.font_ids[slot] = val;
            any_merged |= changed;
        }

        merge_cs_field!(base_size);
        merge_cs_field!(bold);
        merge_cs_field!(italic);
        merge_cs_field!(underline);
        merge_cs_field!(strikeout);
        merge_cs_field!(outline);
        merge_cs_field!(shadow);
        merge_cs_field!(emboss);
        merge_cs_field!(engrave);
        merge_cs_field!(superscript);
        merge_cs_field!(subscript);
        merge_cs_field!(text_color);
        merge_cs_field!(shade_color);
        merge_cs_field!(ratio_percent);
        merge_cs_field!(spacing_percent);
        merge_cs_field!(ratios);
        merge_cs_field!(spacings);
        merge_cs_field!(rel_sizes);
        merge_cs_field!(char_offsets);
        merge_cs_field!(underline_shape);
        merge_cs_field!(underline_color);
        merge_cs_field!(outline_type);
        merge_cs_field!(shadow_type);
        merge_cs_field!(shadow_offset_x);
        merge_cs_field!(shadow_offset_y);
        merge_cs_field!(shadow_color);
        merge_cs_field!(strikeout_shape);
        merge_cs_field!(strikeout_color);
        merge_cs_field!(overline_shape);
        merge_cs_field!(overline_color);
        merge_cs_field!(sym_mark);
        merge_cs_field!(use_font_space);
        merge_cs_field!(use_kerning);
        merge_cs_field!(border_fill_id);

        merged.raw_attr = merged.encode_hwp5_attr();
        merged.raw_data = None;
        if any_merged {
            self.stats.field_level_style_merges += 1;
        }
        merged
    }

    fn merge_para_shape_values(
        &mut self,
        b: &ParaShape,
        o: &ParaShape,
        t: &ParaShape,
        base_path: ConflictPath,
    ) -> ParaShape {
        if o == t {
            return o.clone();
        }
        if o == b {
            self.stats.field_level_style_merges += 1;
            return t.clone();
        }
        if t == b {
            self.stats.field_level_style_merges += 1;
            return o.clone();
        }

        let mut merged = b.clone();
        let mut any_merged = false;

        macro_rules! merge_ps_field {
            ($field:ident) => {{
                let mut p = base_path.clone();
                p.field = format!("{}/{}", base_path.field, stringify!($field));
                let (val, changed) = self.merge_scalar(
                    &b.$field,
                    &o.$field,
                    &t.$field,
                    ConflictKind::ParaShapeField,
                    p,
                    concat!("ParaShape.", stringify!($field)),
                );
                merged.$field = val;
                any_merged |= changed;
            }};
        }

        merge_ps_field!(alignment);
        merge_ps_field!(margin_left);
        merge_ps_field!(margin_right);
        merge_ps_field!(indent);
        merge_ps_field!(space_before);
        merge_ps_field!(space_after);
        merge_ps_field!(line_spacing_kind);
        merge_ps_field!(line_spacing_value);
        merge_ps_field!(tab_def_id);
        merge_ps_field!(border_fill_id);
        merge_ps_field!(heading_kind);
        merge_ps_field!(heading_id);
        merge_ps_field!(heading_level);
        merge_ps_field!(keep_with_next);
        merge_ps_field!(keep_lines_together);
        merge_ps_field!(page_break_before);
        merge_ps_field!(break_latin_word);
        merge_ps_field!(break_non_latin_word);
        merge_ps_field!(widow_orphan);
        merge_ps_field!(auto_space_ea_en);
        merge_ps_field!(auto_space_ea_num);
        merge_ps_field!(condense);
        merge_ps_field!(snap_to_grid);
        merge_ps_field!(font_line_height);
        merge_ps_field!(single_line);
        merge_ps_field!(suppress_line_numbers);
        merge_ps_field!(vertical_align);
        merge_ps_field!(border_spacing);
        merge_ps_field!(border_connect);
        merge_ps_field!(border_ignore_margin);

        merged.raw_attrs = merged.encode_hwp5_attrs();
        merged.raw_data = None;
        if any_merged {
            self.stats.field_level_style_merges += 1;
        }
        merged
    }

    // ── Paragraph Sequence 3-Way Merge ──────────────────────────────────────

    fn merge_paragraph_list(
        &mut self,
        section_idx: usize,
        base_ps: &[Paragraph],
        ours_ps: &[Paragraph],
        theirs_ps: &[Paragraph],
    ) -> Vec<Paragraph> {
        let map_ours = align_branch_to_base(base_ps, ours_ps, &self.seq_cfg);
        let map_theirs = align_branch_to_base(base_ps, theirs_ps, &self.seq_cfg);

        // Track base paragraphs moved to a new anchor position by one branch
        let mut moved_away: BTreeSet<usize> = BTreeSet::new();
        type GapMoveEntry = (usize, Option<usize>, Option<usize>);
        let mut moves_at_gap: BTreeMap<usize, Vec<GapMoveEntry>> = BTreeMap::new();

        #[allow(clippy::needless_range_loop)]
        for base_idx in 0..base_ps.len() {
            let o_action = &map_ours.base_actions[base_idx];
            let t_action = &map_theirs.base_actions[base_idx];

            match (o_action, t_action) {
                (
                    BranchAction::Move {
                        new_idx: oi,
                        target_gap: og,
                    },
                    BranchAction::Keep { new_idx: ti } | BranchAction::Modify { new_idx: ti },
                ) => {
                    moved_away.insert(base_idx);
                    moves_at_gap
                        .entry(*og)
                        .or_default()
                        .push((base_idx, Some(*oi), Some(*ti)));
                }
                (
                    BranchAction::Keep { new_idx: oi } | BranchAction::Modify { new_idx: oi },
                    BranchAction::Move {
                        new_idx: ti,
                        target_gap: tg,
                    },
                ) => {
                    moved_away.insert(base_idx);
                    moves_at_gap
                        .entry(*tg)
                        .or_default()
                        .push((base_idx, Some(*oi), Some(*ti)));
                }
                (
                    BranchAction::Move {
                        new_idx: oi,
                        target_gap: og,
                    },
                    BranchAction::Move {
                        new_idx: ti,
                        target_gap: tg,
                    },
                ) => {
                    moved_away.insert(base_idx);
                    let chosen_gap = if og == tg {
                        *og
                    } else {
                        self.record_conflict(
                            ConflictKind::ParagraphMoveDelete,
                            ConflictPath::paragraph(section_idx, base_idx, "/move"),
                            format!(
                                "paragraph {base_idx} moved to different positions (ours gap {og}, theirs gap {tg})"
                            ),
                            ConflictPayload::Paragraph(Box::new(base_ps[base_idx].clone())),
                            ConflictPayload::Paragraph(Box::new(ours_ps[*oi].clone())),
                            ConflictPayload::Paragraph(Box::new(theirs_ps[*ti].clone())),
                        );
                        self.pick_conflict_value(*og, *tg)
                    };
                    moves_at_gap.entry(chosen_gap).or_default().push((
                        base_idx,
                        Some(*oi),
                        Some(*ti),
                    ));
                }
                _ => {}
            }
        }

        let mut out: Vec<Paragraph> = Vec::with_capacity(ours_ps.len().max(theirs_ps.len()));

        for gap in 0..=base_ps.len() {
            // 1. Emit any paragraphs moved into this gap (merging concurrent edits on them!)
            if let Some(moved_list) = moves_at_gap.get(&gap) {
                for &(base_idx, oi_opt, ti_opt) in moved_list {
                    if let (Some(oi), Some(ti)) = (oi_opt, ti_opt) {
                        let merged = self.merge_paragraph(
                            section_idx,
                            out.len(),
                            &base_ps[base_idx],
                            &ours_ps[oi],
                            &theirs_ps[ti],
                        );
                        out.push(merged);
                        self.stats.paragraph_level_merges += 1;
                    }
                }
            }

            // 2. Emit insertions at this gap from ours & theirs
            let o_ins = map_ours.inserts_at_gap.get(&gap);
            let t_ins = map_theirs.inserts_at_gap.get(&gap);
            match (o_ins, t_ins) {
                (Some(ov), None) => {
                    for &oi in ov {
                        out.push(
                            self.pool
                                .import_paragraph(&self.ours.doc_info, &ours_ps[oi]),
                        );
                        self.stats.paragraph_level_merges += 1;
                        self.stats.clean_merges += 1;
                    }
                }
                (None, Some(tv)) => {
                    for &ti in tv {
                        out.push(
                            self.pool
                                .import_paragraph(&self.theirs.doc_info, &theirs_ps[ti]),
                        );
                        self.stats.paragraph_level_merges += 1;
                        self.stats.clean_merges += 1;
                    }
                }
                (Some(ov), Some(tv)) => {
                    // Check if both inserted identical paragraphs -> deduplicate
                    let identical = ov.len() == tv.len()
                        && ov
                            .iter()
                            .zip(tv.iter())
                            .all(|(&oi, &ti)| paragraphs_equal(&ours_ps[oi], &theirs_ps[ti]));
                    if identical {
                        for &oi in ov {
                            out.push(
                                self.pool
                                    .import_paragraph(&self.ours.doc_info, &ours_ps[oi]),
                            );
                        }
                        self.stats.clean_merges += 1;
                    } else {
                        // Emit ours then theirs cleanly so neither author's newly inserted content is lost
                        for &oi in ov {
                            out.push(
                                self.pool
                                    .import_paragraph(&self.ours.doc_info, &ours_ps[oi]),
                            );
                        }
                        for &ti in tv {
                            out.push(
                                self.pool
                                    .import_paragraph(&self.theirs.doc_info, &theirs_ps[ti]),
                            );
                        }
                        self.stats.paragraph_level_merges += 1;
                        self.stats.clean_merges += 1;
                    }
                }
                (None, None) => {}
            }

            // 3. Emit base paragraph `gap` if `gap < base_ps.len()` and not moved away
            if gap >= base_ps.len() || moved_away.contains(&gap) {
                continue;
            }
            let base_idx = gap;
            let o_act = &map_ours.base_actions[base_idx];
            let t_act = &map_theirs.base_actions[base_idx];

            match (o_act, t_act) {
                (BranchAction::Delete, BranchAction::Delete) => {
                    self.stats.clean_merges += 1;
                }
                (BranchAction::Delete, BranchAction::Keep { new_idx: ti }) => {
                    // Check whether theirs semantically changed the paragraph (e.g., style-only edit)
                    let t_unchanged = self.paragraphs_semantically_identical(
                        &self.base.doc_info,
                        &base_ps[base_idx],
                        &self.theirs.doc_info,
                        &theirs_ps[*ti],
                    );
                    if t_unchanged {
                        self.stats.clean_merges += 1;
                        self.stats.paragraph_level_merges += 1;
                    } else {
                        self.record_conflict(
                            ConflictKind::ParagraphMoveDelete,
                            ConflictPath::paragraph(section_idx, base_idx, "/delete_modify"),
                            format!("ours deleted paragraph {base_idx} while theirs modified it"),
                            ConflictPayload::Paragraph(Box::new(base_ps[base_idx].clone())),
                            ConflictPayload::Absent,
                            ConflictPayload::Paragraph(Box::new(theirs_ps[*ti].clone())),
                        );
                        if self.policy == ConflictPolicy::Theirs
                            || self.policy == ConflictPolicy::MarkInline
                        {
                            out.push(
                                self.pool
                                    .import_paragraph(&self.theirs.doc_info, &theirs_ps[*ti]),
                            );
                        }
                    }
                }
                (BranchAction::Keep { new_idx: oi }, BranchAction::Delete) => {
                    let o_unchanged = self.paragraphs_semantically_identical(
                        &self.base.doc_info,
                        &base_ps[base_idx],
                        &self.ours.doc_info,
                        &ours_ps[*oi],
                    );
                    if o_unchanged {
                        self.stats.clean_merges += 1;
                        self.stats.paragraph_level_merges += 1;
                    } else {
                        self.record_conflict(
                            ConflictKind::ParagraphMoveDelete,
                            ConflictPath::paragraph(section_idx, base_idx, "/modify_delete"),
                            format!("theirs deleted paragraph {base_idx} while ours modified it"),
                            ConflictPayload::Paragraph(Box::new(base_ps[base_idx].clone())),
                            ConflictPayload::Paragraph(Box::new(ours_ps[*oi].clone())),
                            ConflictPayload::Absent,
                        );
                        if self.policy != ConflictPolicy::Theirs {
                            out.push(
                                self.pool
                                    .import_paragraph(&self.ours.doc_info, &ours_ps[*oi]),
                            );
                        }
                    }
                }
                (BranchAction::Delete, BranchAction::Modify { new_idx: ti })
                | (BranchAction::Delete, BranchAction::Move { new_idx: ti, .. }) => {
                    self.record_conflict(
                        ConflictKind::ParagraphMoveDelete,
                        ConflictPath::paragraph(section_idx, base_idx, "/delete_modify"),
                        format!("ours deleted paragraph {base_idx} while theirs modified/moved it"),
                        ConflictPayload::Paragraph(Box::new(base_ps[base_idx].clone())),
                        ConflictPayload::Absent,
                        ConflictPayload::Paragraph(Box::new(theirs_ps[*ti].clone())),
                    );
                    if self.policy == ConflictPolicy::Theirs
                        || self.policy == ConflictPolicy::MarkInline
                    {
                        out.push(
                            self.pool
                                .import_paragraph(&self.theirs.doc_info, &theirs_ps[*ti]),
                        );
                    }
                }
                (BranchAction::Modify { new_idx: oi }, BranchAction::Delete)
                | (BranchAction::Move { new_idx: oi, .. }, BranchAction::Delete) => {
                    self.record_conflict(
                        ConflictKind::ParagraphMoveDelete,
                        ConflictPath::paragraph(section_idx, base_idx, "/modify_delete"),
                        format!("theirs deleted paragraph {base_idx} while ours modified/moved it"),
                        ConflictPayload::Paragraph(Box::new(base_ps[base_idx].clone())),
                        ConflictPayload::Paragraph(Box::new(ours_ps[*oi].clone())),
                        ConflictPayload::Absent,
                    );
                    if self.policy != ConflictPolicy::Theirs {
                        out.push(
                            self.pool
                                .import_paragraph(&self.ours.doc_info, &ours_ps[*oi]),
                        );
                    }
                }
                (
                    BranchAction::Keep { new_idx: oi } | BranchAction::Modify { new_idx: oi },
                    BranchAction::Keep { new_idx: ti } | BranchAction::Modify { new_idx: ti },
                ) => {
                    let merged = self.merge_paragraph(
                        section_idx,
                        out.len(),
                        &base_ps[base_idx],
                        &ours_ps[*oi],
                        &theirs_ps[*ti],
                    );
                    out.push(merged);
                }
                _ => {
                    out.push(
                        self.pool
                            .import_paragraph(&self.base.doc_info, &base_ps[base_idx]),
                    );
                }
            }
        }

        out
    }

    fn paragraphs_semantically_identical(
        &mut self,
        di_a: &DocInfo,
        pa: &Paragraph,
        di_b: &DocInfo,
        pb: &Paragraph,
    ) -> bool {
        if pa.page_break != pb.page_break
            || pa.column_break != pb.column_break
            || pa.runs.len() != pb.runs.len()
        {
            return false;
        }
        let psa = self.pool.normalize_para_shape(di_a, pa.para_shape_id);
        let psb = self.pool.normalize_para_shape(di_b, pb.para_shape_id);
        if psa != psb {
            return false;
        }
        for (ra, rb) in pa.runs.iter().zip(pb.runs.iter()) {
            if ra.text != rb.text {
                return false;
            }
            let csa = self.pool.normalize_char_shape(di_a, ra.char_shape_id);
            let csb = self.pool.normalize_char_shape(di_b, rb.char_shape_id);
            if csa != csb {
                return false;
            }
            match (&ra.control, &rb.control) {
                (None, None) => {}
                (Some(ca), Some(cb)) => {
                    if !controls_equal(ca, cb) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        true
    }

    // ── Single Paragraph 3-Way Merge ────────────────────────────────────────

    fn merge_paragraph(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        b: &Paragraph,
        o: &Paragraph,
        t: &Paragraph,
    ) -> Paragraph {
        let o_eq_b =
            self.paragraphs_semantically_identical(&self.base.doc_info, b, &self.ours.doc_info, o);
        let t_eq_b = self.paragraphs_semantically_identical(
            &self.base.doc_info,
            b,
            &self.theirs.doc_info,
            t,
        );
        let o_eq_t = self.paragraphs_semantically_identical(
            &self.ours.doc_info,
            o,
            &self.theirs.doc_info,
            t,
        );

        if o_eq_b && t_eq_b {
            return self.pool.import_paragraph(&self.base.doc_info, b);
        }
        if o_eq_t || t_eq_b {
            self.stats.paragraph_level_merges += 1;
            self.stats.clean_merges += 1;
            return self.pool.import_paragraph(&self.ours.doc_info, o);
        }
        if o_eq_b {
            self.stats.paragraph_level_merges += 1;
            self.stats.clean_merges += 1;
            return self.pool.import_paragraph(&self.theirs.doc_info, t);
        }

        // Both ours and theirs modified this paragraph -> field-level + run-level 3-way merge!
        self.stats.paragraph_level_merges += 1;

        let b_ps = self
            .pool
            .normalize_para_shape(&self.base.doc_info, b.para_shape_id);
        let o_ps = self
            .pool
            .normalize_para_shape(&self.ours.doc_info, o.para_shape_id);
        let t_ps = self
            .pool
            .normalize_para_shape(&self.theirs.doc_info, t.para_shape_id);
        let merged_ps = self.merge_para_shape_values(
            &b_ps,
            &o_ps,
            &t_ps,
            ConflictPath::paragraph(section_idx, para_idx, "/para_shape"),
        );
        let para_shape_id = self.pool.intern_para_shape(merged_ps);

        let (style_id, _) = self.merge_scalar(
            &b.style_id,
            &o.style_id,
            &t.style_id,
            ConflictKind::ParagraphAttribute,
            ConflictPath::paragraph(section_idx, para_idx, "/style_id"),
            "paragraph style_id",
        );
        let (page_break, _) = self.merge_scalar(
            &b.page_break,
            &o.page_break,
            &t.page_break,
            ConflictKind::ParagraphAttribute,
            ConflictPath::paragraph(section_idx, para_idx, "/page_break"),
            "paragraph page_break",
        );
        let (column_break, _) = self.merge_scalar(
            &b.column_break,
            &o.column_break,
            &t.column_break,
            ConflictKind::ParagraphAttribute,
            ConflictPath::paragraph(section_idx, para_idx, "/column_break"),
            "paragraph column_break",
        );

        let runs = self.merge_run_list(section_idx, para_idx, &b.runs, &o.runs, &t.runs);

        Paragraph {
            id: o.id,
            para_shape_id,
            style_id,
            page_break,
            column_break,
            runs,
            line_segs: Vec::new(),
        }
    }

    // ── Run-Level 3-Way Merge ───────────────────────────────────────────────

    fn merge_run_list(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        b_runs: &[Run],
        o_runs: &[Run],
        t_runs: &[Run],
    ) -> Vec<Run> {
        // Fast path: identical run counts (covers 95%+ of in-place edits, style changes,
        // different-run edits in the same paragraph, and table-carrier paragraphs!)
        if b_runs.len() == o_runs.len() && b_runs.len() == t_runs.len() {
            let mut out = Vec::with_capacity(b_runs.len());
            for i in 0..b_runs.len() {
                let merged = self.merge_single_run(
                    section_idx,
                    para_idx,
                    i,
                    &b_runs[i],
                    &o_runs[i],
                    &t_runs[i],
                );
                out.push(merged);
            }
            return out;
        }

        // General run alignment via Patience+Myers over run content fingerprints
        let b_keys: Vec<_> = b_runs.iter().map(fingerprint_run_content).collect();
        let o_keys: Vec<_> = o_runs.iter().map(fingerprint_run_content).collect();
        let t_keys: Vec<_> = t_runs.iter().map(fingerprint_run_content).collect();

        let (o_raw, _) = patience_myers_raw(&b_keys, &o_keys, &self.seq_cfg);
        let (t_raw, _) = patience_myers_raw(&b_keys, &t_keys, &self.seq_cfg);

        let o_map = raw_ops_to_slot_map(b_runs.len(), &o_raw);
        let t_map = raw_ops_to_slot_map(b_runs.len(), &t_raw);

        let mut out = Vec::with_capacity(o_runs.len().max(t_runs.len()));
        for gap in 0..=b_runs.len() {
            if let Some(ov) = o_map.inserts_at_gap.get(&gap) {
                for &oi in ov {
                    out.push(self.pool.import_run(&self.ours.doc_info, &o_runs[oi]));
                    self.stats.run_level_merges += 1;
                }
            }
            if let Some(tv) = t_map.inserts_at_gap.get(&gap) {
                let dup_ours = o_map.inserts_at_gap.get(&gap).is_some_and(|ov| {
                    ov.len() == tv.len()
                        && ov
                            .iter()
                            .zip(tv.iter())
                            .all(|(&oi, &ti)| runs_equal(&o_runs[oi], &t_runs[ti]))
                });
                if !dup_ours {
                    for &ti in tv {
                        out.push(self.pool.import_run(&self.theirs.doc_info, &t_runs[ti]));
                        self.stats.run_level_merges += 1;
                    }
                }
            }
            if gap >= b_runs.len() {
                continue;
            }
            match (o_map.matched[gap], t_map.matched[gap]) {
                (Some(oi), Some(ti)) => {
                    let merged = self.merge_single_run(
                        section_idx,
                        para_idx,
                        out.len(),
                        &b_runs[gap],
                        &o_runs[oi],
                        &t_runs[ti],
                    );
                    out.push(merged);
                }
                (None, None) => {}
                (Some(oi), None) => {
                    let o_changed = !runs_equal(&b_runs[gap], &o_runs[oi]);
                    if o_changed {
                        self.record_conflict(
                            ConflictKind::RunText,
                            ConflictPath::run(section_idx, para_idx, gap, "/run"),
                            "theirs deleted run while ours modified it",
                            ConflictPayload::Run(Box::new(b_runs[gap].clone())),
                            ConflictPayload::Run(Box::new(o_runs[oi].clone())),
                            ConflictPayload::Absent,
                        );
                        if self.policy != ConflictPolicy::Theirs {
                            out.push(self.pool.import_run(&self.ours.doc_info, &o_runs[oi]));
                        }
                    }
                }
                (None, Some(ti)) => {
                    let t_changed = !runs_equal(&b_runs[gap], &t_runs[ti]);
                    if t_changed {
                        self.record_conflict(
                            ConflictKind::RunText,
                            ConflictPath::run(section_idx, para_idx, gap, "/run"),
                            "ours deleted run while theirs modified it",
                            ConflictPayload::Run(Box::new(b_runs[gap].clone())),
                            ConflictPayload::Absent,
                            ConflictPayload::Run(Box::new(t_runs[ti].clone())),
                        );
                        if self.policy == ConflictPolicy::Theirs
                            || self.policy == ConflictPolicy::MarkInline
                        {
                            out.push(self.pool.import_run(&self.theirs.doc_info, &t_runs[ti]));
                        }
                    }
                }
            }
        }
        out
    }

    fn merge_single_run(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        b: &Run,
        o: &Run,
        t: &Run,
    ) -> Run {
        // 1. Resolved field-level 3-way CharShape merge!
        // Works whether formatting was edited in-place OR by assigning a newly pushed CharShape ID!
        let b_cs = self
            .pool
            .normalize_char_shape(&self.base.doc_info, b.char_shape_id);
        let o_cs = self
            .pool
            .normalize_char_shape(&self.ours.doc_info, o.char_shape_id);
        let t_cs = self
            .pool
            .normalize_char_shape(&self.theirs.doc_info, t.char_shape_id);
        let merged_cs = self.merge_char_shape_values(
            &b_cs,
            &o_cs,
            &t_cs,
            ConflictPath::run(section_idx, para_idx, run_idx, "/char_shape"),
        );
        let char_shape_id = self.pool.intern_char_shape(merged_cs);

        // 2. Run text 3-way merge (including word-token diff3 for disjoint edits in same run!)
        let text = self.merge_run_text(section_idx, para_idx, run_idx, &b.text, &o.text, &t.text);

        // 3. Inline control 3-way merge (with deep Table 3-way cell merge!)
        let control = self.merge_opt_inline_control(
            section_idx,
            para_idx,
            run_idx,
            &b.control,
            &o.control,
            &t.control,
        );

        Run {
            char_shape_id,
            text,
            control,
        }
    }

    fn merge_run_text(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        b: &str,
        o: &str,
        t: &str,
    ) -> String {
        if o == t {
            if o != b {
                self.stats.run_level_merges += 1;
                self.stats.clean_merges += 1;
            }
            return o.to_string();
        }
        if o == b {
            self.stats.run_level_merges += 1;
            self.stats.clean_merges += 1;
            return t.to_string();
        }
        if t == b {
            self.stats.run_level_merges += 1;
            self.stats.clean_merges += 1;
            return o.to_string();
        }

        // Both sides modified the same run's text -> attempt token-level diff3 merge!
        if let Some(clean_merged) = try_token_diff3_merge(b, o, t, &self.seq_cfg) {
            self.stats.run_level_merges += 1;
            self.stats.clean_merges += 1;
            return clean_merged;
        }

        // True overlapping text conflict
        self.record_conflict(
            ConflictKind::RunText,
            ConflictPath::run(section_idx, para_idx, run_idx, "/text"),
            format!(
                "conflicting text edit in section {section_idx} paragraph {para_idx} run {run_idx}"
            ),
            ConflictPayload::Text(b.to_string()),
            ConflictPayload::Text(o.to_string()),
            ConflictPayload::Text(t.to_string()),
        );
        match self.policy {
            ConflictPolicy::Theirs => t.to_string(),
            ConflictPolicy::MarkInline => {
                format!("<<<<<<< OURS\n{o}\n=======\n{t}\n>>>>>>> THEIRS")
            }
            ConflictPolicy::Ours | ConflictPolicy::Fail => o.to_string(),
        }
    }

    fn merge_opt_inline_control(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        b: &Option<InlineControl>,
        o: &Option<InlineControl>,
        t: &Option<InlineControl>,
    ) -> Option<InlineControl> {
        match (b, o, t) {
            (None, None, None) => None,
            (
                Some(InlineControl::Table(tb)),
                Some(InlineControl::Table(to)),
                Some(InlineControl::Table(tt)),
            ) => {
                let merged_tbl = self.merge_table(section_idx, para_idx, run_idx, tb, to, tt);
                Some(InlineControl::Table(Box::new(merged_tbl)))
            }
            (
                Some(InlineControl::Equation(eb)),
                Some(InlineControl::Equation(eo)),
                Some(InlineControl::Equation(et)),
            ) => Some(InlineControl::Equation(self.merge_equation(
                section_idx,
                para_idx,
                run_idx,
                eb,
                eo,
                et,
            ))),
            (
                Some(InlineControl::Field(fb)),
                Some(InlineControl::Field(fo)),
                Some(InlineControl::Field(ft)),
            ) => Some(InlineControl::Field(self.merge_field_control(
                section_idx,
                para_idx,
                run_idx,
                fb,
                fo,
                ft,
            ))),
            (
                Some(InlineControl::Picture(pb)),
                Some(InlineControl::Picture(po)),
                Some(InlineControl::Picture(pt)),
            ) => Some(InlineControl::Picture(self.merge_picture(
                section_idx,
                para_idx,
                run_idx,
                pb,
                po,
                pt,
            ))),
            (
                Some(InlineControl::TextBox(tb)),
                Some(InlineControl::TextBox(to)),
                Some(InlineControl::TextBox(tt)),
            ) => {
                let merged_tb = self.merge_text_box(section_idx, para_idx, run_idx, tb, to, tt);
                Some(InlineControl::TextBox(Box::new(merged_tb)))
            }
            (
                Some(InlineControl::Footnote(fb)),
                Some(InlineControl::Footnote(fo)),
                Some(InlineControl::Footnote(ft)),
            ) => {
                let merged_fn = self.merge_footnote(section_idx, para_idx, run_idx, fb, fo, ft);
                Some(InlineControl::Footnote(Box::new(merged_fn)))
            }
            (
                Some(InlineControl::Shape(sb)),
                Some(InlineControl::Shape(so)),
                Some(InlineControl::Shape(st)),
            ) => {
                let merged_sh = self.merge_shape(section_idx, para_idx, run_idx, sb, so, st);
                Some(InlineControl::Shape(Box::new(merged_sh)))
            }
            _ => {
                let o_eq_b = opt_ctrl_eq(b, o);
                let t_eq_b = opt_ctrl_eq(b, t);
                let o_eq_t = opt_ctrl_eq(o, t);
                if o_eq_t || t_eq_b {
                    return o.as_ref().map(|c| {
                        let mut c2 = c.clone();
                        self.pool.remap_inline_control(&self.ours.doc_info, &mut c2);
                        c2
                    });
                }
                if o_eq_b {
                    return t.as_ref().map(|c| {
                        let mut c2 = c.clone();
                        self.pool
                            .remap_inline_control(&self.theirs.doc_info, &mut c2);
                        c2
                    });
                }
                self.record_conflict(
                    ConflictKind::RunText,
                    ConflictPath::run(section_idx, para_idx, run_idx, "/control"),
                    "conflicting inline control replacement",
                    ConflictPayload::Scalar(format!("{b:?}")),
                    ConflictPayload::Scalar(format!("{o:?}")),
                    ConflictPayload::Scalar(format!("{t:?}")),
                );
                let chosen = match self.policy {
                    ConflictPolicy::Theirs => (t, &self.theirs.doc_info),
                    ConflictPolicy::Ours | ConflictPolicy::MarkInline | ConflictPolicy::Fail => {
                        (o, &self.ours.doc_info)
                    }
                };
                chosen.0.as_ref().map(|c| {
                    let mut c2 = c.clone();
                    self.pool.remap_inline_control(chosen.1, &mut c2);
                    c2
                })
            }
        }
    }

    fn merge_equation(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        b: &EquationObject,
        o: &EquationObject,
        t: &EquationObject,
    ) -> EquationObject {
        let script = self.merge_run_text(
            section_idx,
            para_idx,
            run_idx,
            &b.script,
            &o.script,
            &t.script,
        );
        let (base_size, _) = self.merge_scalar(
            &b.base_size,
            &o.base_size,
            &t.base_size,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/equation/base_size"),
            "equation base_size",
        );
        let (color, _) = self.merge_scalar(
            &b.color,
            &o.color,
            &t.color,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/equation/color"),
            "equation color",
        );
        let (width, _) = self.merge_scalar(
            &b.width,
            &o.width,
            &t.width,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/equation/width"),
            "equation width",
        );
        let (height, _) = self.merge_scalar(
            &b.height,
            &o.height,
            &t.height,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/equation/height"),
            "equation height",
        );
        let (treat_as_char, _) = self.merge_scalar(
            &b.treat_as_char,
            &o.treat_as_char,
            &t.treat_as_char,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/equation/treat_as_char"),
            "equation treat_as_char",
        );
        EquationObject {
            script,
            base_size,
            color,
            width,
            height,
            treat_as_char,
        }
    }

    fn merge_field_control(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        b: &FieldControl,
        o: &FieldControl,
        t: &FieldControl,
    ) -> FieldControl {
        let (kind, _) = self.merge_scalar(
            &b.kind,
            &o.kind,
            &t.kind,
            ConflictKind::RunText,
            ConflictPath::run(section_idx, para_idx, run_idx, "/field/kind"),
            "field kind",
        );
        let name = self.merge_run_text(section_idx, para_idx, run_idx, &b.name, &o.name, &t.name);
        let command = self.merge_run_text(
            section_idx,
            para_idx,
            run_idx,
            &b.command,
            &o.command,
            &t.command,
        );
        let instruction = self.merge_run_text(
            section_idx,
            para_idx,
            run_idx,
            &b.instruction,
            &o.instruction,
            &t.instruction,
        );
        let text = self.merge_run_text(section_idx, para_idx, run_idx, &b.text, &o.text, &t.text);
        FieldControl {
            kind,
            name,
            command,
            instruction,
            text,
        }
    }

    fn merge_picture(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        b: &PictureObject,
        o: &PictureObject,
        t: &PictureObject,
    ) -> PictureObject {
        let b_bin = self
            .pool
            .intern_bin_item(&self.base.doc_info, b.bin_item_id);
        let o_bin = self
            .pool
            .intern_bin_item(&self.ours.doc_info, o.bin_item_id);
        let t_bin = self
            .pool
            .intern_bin_item(&self.theirs.doc_info, t.bin_item_id);
        let (bin_item_id, _) = self.merge_scalar(
            &b_bin,
            &o_bin,
            &t_bin,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/picture/bin_item_id"),
            "picture bin_item_id",
        );
        let (width, _) = self.merge_scalar(
            &b.width,
            &o.width,
            &t.width,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/picture/width"),
            "picture width",
        );
        let (height, _) = self.merge_scalar(
            &b.height,
            &o.height,
            &t.height,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/picture/height"),
            "picture height",
        );
        let (treat_as_char, _) = self.merge_scalar(
            &b.treat_as_char,
            &o.treat_as_char,
            &t.treat_as_char,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/picture/treat_as_char"),
            "picture treat_as_char",
        );
        let (wrap_mode, _) = self.merge_scalar(
            &b.wrap_mode,
            &o.wrap_mode,
            &t.wrap_mode,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/picture/wrap_mode"),
            "picture wrap_mode",
        );
        let alt_text = self.merge_run_text(
            section_idx,
            para_idx,
            run_idx,
            &b.alt_text,
            &o.alt_text,
            &t.alt_text,
        );
        PictureObject {
            bin_item_id,
            width,
            height,
            treat_as_char,
            wrap_mode,
            alt_text,
        }
    }

    fn merge_text_box(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        b: &TextBoxObject,
        o: &TextBoxObject,
        t: &TextBoxObject,
    ) -> TextBoxObject {
        let (width, _) = self.merge_scalar(
            &b.width,
            &o.width,
            &t.width,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/textbox/width"),
            "textbox width",
        );
        let (height, _) = self.merge_scalar(
            &b.height,
            &o.height,
            &t.height,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/textbox/height"),
            "textbox height",
        );
        let b_bf = self
            .pool
            .import_border_fill(&self.base.doc_info, b.border_fill_id);
        let o_bf = self
            .pool
            .import_border_fill(&self.ours.doc_info, o.border_fill_id);
        let t_bf = self
            .pool
            .import_border_fill(&self.theirs.doc_info, t.border_fill_id);
        let (border_fill_id, _) = self.merge_scalar(
            &b_bf,
            &o_bf,
            &t_bf,
            ConflictKind::BorderFillField,
            ConflictPath::run(section_idx, para_idx, run_idx, "/textbox/border_fill_id"),
            "textbox border_fill_id",
        );
        let (treat_as_char, _) = self.merge_scalar(
            &b.treat_as_char,
            &o.treat_as_char,
            &t.treat_as_char,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/textbox/treat_as_char"),
            "textbox treat_as_char",
        );
        let (wrap_mode, _) = self.merge_scalar(
            &b.wrap_mode,
            &o.wrap_mode,
            &t.wrap_mode,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/textbox/wrap_mode"),
            "textbox wrap_mode",
        );
        let paragraphs =
            self.merge_paragraph_list(section_idx, &b.paragraphs, &o.paragraphs, &t.paragraphs);
        TextBoxObject {
            width,
            height,
            border_fill_id,
            treat_as_char,
            wrap_mode,
            paragraphs,
        }
    }

    fn merge_footnote(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        b: &FootnoteObject,
        o: &FootnoteObject,
        t: &FootnoteObject,
    ) -> FootnoteObject {
        let (number, _) = self.merge_scalar(
            &b.number,
            &o.number,
            &t.number,
            ConflictKind::RunText,
            ConflictPath::run(section_idx, para_idx, run_idx, "/footnote/number"),
            "footnote number",
        );
        let (is_endnote, _) = self.merge_scalar(
            &b.is_endnote,
            &o.is_endnote,
            &t.is_endnote,
            ConflictKind::RunText,
            ConflictPath::run(section_idx, para_idx, run_idx, "/footnote/is_endnote"),
            "footnote is_endnote",
        );
        let paragraphs =
            self.merge_paragraph_list(section_idx, &b.paragraphs, &o.paragraphs, &t.paragraphs);
        FootnoteObject {
            number,
            is_endnote,
            paragraphs,
        }
    }

    fn merge_shape(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        b: &ShapeObject,
        o: &ShapeObject,
        t: &ShapeObject,
    ) -> ShapeObject {
        let (kind, _) = self.merge_scalar(
            &b.kind,
            &o.kind,
            &t.kind,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/shape/kind"),
            "shape kind",
        );
        let (width, _) = self.merge_scalar(
            &b.width,
            &o.width,
            &t.width,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/shape/width"),
            "shape width",
        );
        let (height, _) = self.merge_scalar(
            &b.height,
            &o.height,
            &t.height,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/shape/height"),
            "shape height",
        );
        let (x_offset, _) = self.merge_scalar(
            &b.x_offset,
            &o.x_offset,
            &t.x_offset,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/shape/x_offset"),
            "shape x_offset",
        );
        let (y_offset, _) = self.merge_scalar(
            &b.y_offset,
            &o.y_offset,
            &t.y_offset,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/shape/y_offset"),
            "shape y_offset",
        );
        let (stroke_color, _) = self.merge_scalar(
            &b.stroke_color,
            &o.stroke_color,
            &t.stroke_color,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/shape/stroke_color"),
            "shape stroke_color",
        );
        let (stroke_width, _) = self.merge_scalar(
            &b.stroke_width,
            &o.stroke_width,
            &t.stroke_width,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/shape/stroke_width"),
            "shape stroke_width",
        );
        let (fill_color, _) = self.merge_scalar(
            &b.fill_color,
            &o.fill_color,
            &t.fill_color,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/shape/fill_color"),
            "shape fill_color",
        );
        let (points, _) = self.merge_scalar(
            &b.points,
            &o.points,
            &t.points,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/shape/points"),
            "shape points",
        );
        let (treat_as_char, _) = self.merge_scalar(
            &b.treat_as_char,
            &o.treat_as_char,
            &t.treat_as_char,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/shape/treat_as_char"),
            "shape treat_as_char",
        );
        let (wrap_mode, _) = self.merge_scalar(
            &b.wrap_mode,
            &o.wrap_mode,
            &t.wrap_mode,
            ConflictKind::RunFormatting,
            ConflictPath::run(section_idx, para_idx, run_idx, "/shape/wrap_mode"),
            "shape wrap_mode",
        );
        let paragraphs =
            self.merge_paragraph_list(section_idx, &b.paragraphs, &o.paragraphs, &t.paragraphs);
        ShapeObject {
            kind,
            width,
            height,
            x_offset,
            y_offset,
            stroke_color,
            stroke_width,
            fill_color,
            points,
            treat_as_char,
            wrap_mode,
            paragraphs,
        }
    }

    // ── Table & Cell-Level 3-Way Merge ──────────────────────────────────────

    fn merge_table(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        b: &Table,
        o: &Table,
        t: &Table,
    ) -> Table {
        if tables_equal(b, o) && tables_equal(b, t) {
            let mut ctrl = InlineControl::Table(Box::new(b.clone()));
            self.pool
                .remap_inline_control(&self.base.doc_info, &mut ctrl);
            return match ctrl {
                InlineControl::Table(remapped) => *remapped,
                _ => b.clone(),
            };
        }

        // 1. Table-level properties
        let (width, _) = self.merge_scalar(
            &b.width,
            &o.width,
            &t.width,
            ConflictKind::TableProperty,
            ConflictPath::run(section_idx, para_idx, run_idx, "/table/width"),
            "table width",
        );
        let (height, _) = self.merge_scalar(
            &b.height,
            &o.height,
            &t.height,
            ConflictKind::TableProperty,
            ConflictPath::run(section_idx, para_idx, run_idx, "/table/height"),
            "table height",
        );
        let (cell_spacing, _) = self.merge_scalar(
            &b.cell_spacing,
            &o.cell_spacing,
            &t.cell_spacing,
            ConflictKind::TableProperty,
            ConflictPath::run(section_idx, para_idx, run_idx, "/table/cell_spacing"),
            "table cell_spacing",
        );
        let (page_break, _) = self.merge_scalar(
            &b.page_break,
            &o.page_break,
            &t.page_break,
            ConflictKind::TableProperty,
            ConflictPath::run(section_idx, para_idx, run_idx, "/table/page_break"),
            "table page_break",
        );
        let (repeat_header, _) = self.merge_scalar(
            &b.repeat_header,
            &o.repeat_header,
            &t.repeat_header,
            ConflictKind::TableProperty,
            ConflictPath::run(section_idx, para_idx, run_idx, "/table/repeat_header"),
            "table repeat_header",
        );
        let (treat_as_char, _) = self.merge_scalar(
            &b.treat_as_char,
            &o.treat_as_char,
            &t.treat_as_char,
            ConflictKind::TableProperty,
            ConflictPath::run(section_idx, para_idx, run_idx, "/table/treat_as_char"),
            "table treat_as_char",
        );
        let (wrap_mode, _) = self.merge_scalar(
            &b.wrap_mode,
            &o.wrap_mode,
            &t.wrap_mode,
            ConflictKind::TableProperty,
            ConflictPath::run(section_idx, para_idx, run_idx, "/table/wrap_mode"),
            "table wrap_mode",
        );
        let (outer_margin, _) = self.merge_scalar(
            &b.outer_margin,
            &o.outer_margin,
            &t.outer_margin,
            ConflictKind::TableProperty,
            ConflictPath::run(section_idx, para_idx, run_idx, "/table/outer_margin"),
            "table outer_margin",
        );
        let b_bf = self
            .pool
            .import_border_fill(&self.base.doc_info, b.border_fill_id);
        let o_bf = self
            .pool
            .import_border_fill(&self.ours.doc_info, o.border_fill_id);
        let t_bf = self
            .pool
            .import_border_fill(&self.theirs.doc_info, t.border_fill_id);
        let (border_fill_id, _) = self.merge_scalar(
            &b_bf,
            &o_bf,
            &t_bf,
            ConflictKind::BorderFillField,
            ConflictPath::run(section_idx, para_idx, run_idx, "/table/border_fill_id"),
            "table border_fill_id",
        );

        // 2. Row alignment & cell-by-cell 3-way merge
        let rows = if b.rows.len() == o.rows.len() && b.rows.len() == t.rows.len() {
            let mut out_rows = Vec::with_capacity(b.rows.len());
            for row_idx in 0..b.rows.len() {
                out_rows.push(self.merge_table_row(
                    section_idx,
                    para_idx,
                    run_idx,
                    row_idx,
                    &b.rows[row_idx],
                    &o.rows[row_idx],
                    &t.rows[row_idx],
                ));
            }
            out_rows
        } else {
            self.merge_table_rows_aligned(section_idx, para_idx, run_idx, &b.rows, &o.rows, &t.rows)
        };

        let row_count = rows.len() as u16;
        let col_count = rows
            .iter()
            .map(|r| r.cells.iter().map(|c| c.col_span.max(1)).sum::<u16>())
            .max()
            .unwrap_or(b.col_count);

        Table {
            id: b.id,
            row_count,
            col_count,
            width,
            height,
            cell_spacing,
            page_break,
            repeat_header,
            treat_as_char,
            wrap_mode,
            outer_margin,
            border_fill_id,
            rows,
        }
    }

    fn merge_table_rows_aligned(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        b_rows: &[TableRow],
        o_rows: &[TableRow],
        t_rows: &[TableRow],
    ) -> Vec<TableRow> {
        let o_seq = diff_table_row_sequences(b_rows, o_rows, &self.seq_cfg);
        let t_seq = diff_table_row_sequences(b_rows, t_rows, &self.seq_cfg);
        let o_map = seq_result_to_slot_map(b_rows.len(), &o_seq.edits);
        let t_map = seq_result_to_slot_map(b_rows.len(), &t_seq.edits);

        let mut out = Vec::with_capacity(o_rows.len().max(t_rows.len()));
        for gap in 0..=b_rows.len() {
            if let Some(ov) = o_map.inserts_at_gap.get(&gap) {
                for &oi in ov {
                    out.push(self.pool.import_table_row(&self.ours.doc_info, &o_rows[oi]));
                    self.stats.table_cell_merges += 1;
                }
            }
            if let Some(tv) = t_map.inserts_at_gap.get(&gap) {
                for &ti in tv {
                    out.push(
                        self.pool
                            .import_table_row(&self.theirs.doc_info, &t_rows[ti]),
                    );
                    self.stats.table_cell_merges += 1;
                }
            }
            if gap >= b_rows.len() {
                continue;
            }
            match (o_map.matched[gap], t_map.matched[gap]) {
                (Some(oi), Some(ti)) => {
                    let row_idx = out.len();
                    out.push(self.merge_table_row(
                        section_idx,
                        para_idx,
                        run_idx,
                        row_idx,
                        &b_rows[gap],
                        &o_rows[oi],
                        &t_rows[ti],
                    ));
                }
                (None, None) => {}
                (Some(oi), None) => {
                    self.record_conflict(
                        ConflictKind::TableRowStructure,
                        ConflictPath::run(
                            section_idx,
                            para_idx,
                            run_idx,
                            format!("/table/rows/{gap}"),
                        ),
                        format!("theirs deleted table row {gap} while ours kept/edited it"),
                        ConflictPayload::Scalar(format!("row {gap}")),
                        ConflictPayload::Scalar(format!("ours row {oi}")),
                        ConflictPayload::Absent,
                    );
                    if self.policy != ConflictPolicy::Theirs {
                        out.push(self.pool.import_table_row(&self.ours.doc_info, &o_rows[oi]));
                    }
                }
                (None, Some(ti)) => {
                    self.record_conflict(
                        ConflictKind::TableRowStructure,
                        ConflictPath::run(
                            section_idx,
                            para_idx,
                            run_idx,
                            format!("/table/rows/{gap}"),
                        ),
                        format!("ours deleted table row {gap} while theirs kept/edited it"),
                        ConflictPayload::Scalar(format!("row {gap}")),
                        ConflictPayload::Absent,
                        ConflictPayload::Scalar(format!("theirs row {ti}")),
                    );
                    if self.policy == ConflictPolicy::Theirs
                        || self.policy == ConflictPolicy::MarkInline
                    {
                        out.push(
                            self.pool
                                .import_table_row(&self.theirs.doc_info, &t_rows[ti]),
                        );
                    }
                }
            }
        }
        // Re-index cell.row to match merged row positions
        for (r_idx, row) in out.iter_mut().enumerate() {
            for cell in &mut row.cells {
                cell.row = r_idx as u16;
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn merge_table_row(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        row_idx: usize,
        b: &TableRow,
        o: &TableRow,
        t: &TableRow,
    ) -> TableRow {
        if b.cells.len() == o.cells.len() && b.cells.len() == t.cells.len() {
            let mut cells = Vec::with_capacity(b.cells.len());
            for col_idx in 0..b.cells.len() {
                cells.push(self.merge_table_cell(
                    section_idx,
                    para_idx,
                    run_idx,
                    row_idx,
                    col_idx,
                    &b.cells[col_idx],
                    &o.cells[col_idx],
                    &t.cells[col_idx],
                ));
            }
            return TableRow { cells };
        }

        // Different cell counts (e.g., one branch merged cells in this row)
        let o_same = b.cells.len() == o.cells.len()
            && b.cells
                .iter()
                .zip(o.cells.iter())
                .all(|(x, y)| table_cells_equal(x, y));
        let t_same = b.cells.len() == t.cells.len()
            && b.cells
                .iter()
                .zip(t.cells.iter())
                .all(|(x, y)| table_cells_equal(x, y));
        if o_same {
            self.stats.table_cell_merges += 1;
            self.stats.clean_merges += 1;
            return self.pool.import_table_row(&self.theirs.doc_info, t);
        }
        if t_same {
            self.stats.table_cell_merges += 1;
            self.stats.clean_merges += 1;
            return self.pool.import_table_row(&self.ours.doc_info, o);
        }

        // Index by `cell.col` and merge common coordinates
        let b_by_col: BTreeMap<u16, &TableCell> = b.cells.iter().map(|c| (c.col, c)).collect();
        let o_by_col: BTreeMap<u16, &TableCell> = o.cells.iter().map(|c| (c.col, c)).collect();
        let t_by_col: BTreeMap<u16, &TableCell> = t.cells.iter().map(|c| (c.col, c)).collect();
        let mut all_cols: BTreeSet<u16> = BTreeSet::new();
        all_cols.extend(o_by_col.keys().copied());
        all_cols.extend(t_by_col.keys().copied());

        let mut cells = Vec::with_capacity(all_cols.len());
        for col in all_cols {
            match (b_by_col.get(&col), o_by_col.get(&col), t_by_col.get(&col)) {
                (Some(bc), Some(oc), Some(tc)) => {
                    cells.push(self.merge_table_cell(
                        section_idx,
                        para_idx,
                        run_idx,
                        row_idx,
                        col as usize,
                        bc,
                        oc,
                        tc,
                    ));
                }
                (_, Some(oc), None) => {
                    cells.push(self.pool.import_table_cell(&self.ours.doc_info, oc));
                }
                (_, None, Some(tc)) => {
                    cells.push(self.pool.import_table_cell(&self.theirs.doc_info, tc));
                }
                _ => {}
            }
        }
        TableRow { cells }
    }

    #[allow(clippy::too_many_arguments)]
    fn merge_table_cell(
        &mut self,
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        row_idx: usize,
        col_idx: usize,
        b: &TableCell,
        o: &TableCell,
        t: &TableCell,
    ) -> TableCell {
        let o_eq_b = table_cells_equal(b, o);
        let t_eq_b = table_cells_equal(b, t);
        let o_eq_t = table_cells_equal(o, t);

        if o_eq_b && t_eq_b {
            return self.pool.import_table_cell(&self.base.doc_info, b);
        }
        if o_eq_t || t_eq_b {
            self.stats.table_cell_merges += 1;
            self.stats.clean_merges += 1;
            return self.pool.import_table_cell(&self.ours.doc_info, o);
        }
        if o_eq_b {
            self.stats.table_cell_merges += 1;
            self.stats.clean_merges += 1;
            return self.pool.import_table_cell(&self.theirs.doc_info, t);
        }

        // Both ours & theirs edited this same cell -> field-by-field cell merge!
        self.stats.table_cell_merges += 1;

        let (col_span, _) = self.merge_scalar(
            &b.col_span,
            &o.col_span,
            &t.col_span,
            ConflictKind::TableCellSpan,
            ConflictPath::table_cell(
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                col_idx,
                "/col_span",
            ),
            "cell col_span",
        );
        let (row_span, _) = self.merge_scalar(
            &b.row_span,
            &o.row_span,
            &t.row_span,
            ConflictKind::TableCellSpan,
            ConflictPath::table_cell(
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                col_idx,
                "/row_span",
            ),
            "cell row_span",
        );
        let (width, _) = self.merge_scalar(
            &b.width,
            &o.width,
            &t.width,
            ConflictKind::TableProperty,
            ConflictPath::table_cell(section_idx, para_idx, run_idx, row_idx, col_idx, "/width"),
            "cell width",
        );
        let (height, _) = self.merge_scalar(
            &b.height,
            &o.height,
            &t.height,
            ConflictKind::TableProperty,
            ConflictPath::table_cell(section_idx, para_idx, run_idx, row_idx, col_idx, "/height"),
            "cell height",
        );
        let b_bf = self
            .pool
            .import_border_fill(&self.base.doc_info, b.border_fill_id);
        let o_bf = self
            .pool
            .import_border_fill(&self.ours.doc_info, o.border_fill_id);
        let t_bf = self
            .pool
            .import_border_fill(&self.theirs.doc_info, t.border_fill_id);
        let (border_fill_id, _) = self.merge_scalar(
            &b_bf,
            &o_bf,
            &t_bf,
            ConflictKind::BorderFillField,
            ConflictPath::table_cell(
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                col_idx,
                "/border_fill_id",
            ),
            "cell border_fill_id",
        );
        let (margin, _) = self.merge_scalar(
            &b.margin,
            &o.margin,
            &t.margin,
            ConflictKind::TableProperty,
            ConflictPath::table_cell(section_idx, para_idx, run_idx, row_idx, col_idx, "/margin"),
            "cell margin",
        );
        let (vertical_align, _) = self.merge_scalar(
            &b.vertical_align,
            &o.vertical_align,
            &t.vertical_align,
            ConflictKind::TableProperty,
            ConflictPath::table_cell(
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                col_idx,
                "/vertical_align",
            ),
            "cell vertical_align",
        );
        let (is_header, _) = self.merge_scalar(
            &b.is_header,
            &o.is_header,
            &t.is_header,
            ConflictKind::TableProperty,
            ConflictPath::table_cell(
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                col_idx,
                "/is_header",
            ),
            "cell is_header",
        );
        let (formula, _) = self.merge_scalar(
            &b.formula,
            &o.formula,
            &t.formula,
            ConflictKind::TableCellContent,
            ConflictPath::table_cell(section_idx, para_idx, run_idx, row_idx, col_idx, "/formula"),
            "cell formula",
        );

        let paragraphs =
            self.merge_paragraph_list(section_idx, &b.paragraphs, &o.paragraphs, &t.paragraphs);

        TableCell {
            col: b.col,
            row: row_idx as u16,
            col_span,
            row_span,
            width,
            height,
            border_fill_id,
            margin,
            vertical_align,
            is_header,
            formula,
            paragraphs,
        }
    }
}

// ── Alignment & Token Diff3 Helpers ─────────────────────────────────────────

#[derive(Debug, Clone)]
enum BranchAction {
    Keep { new_idx: usize },
    Modify { new_idx: usize },
    Move { new_idx: usize, target_gap: usize },
    Delete,
}

struct BranchAlignment {
    base_actions: Vec<BranchAction>,
    inserts_at_gap: BTreeMap<usize, Vec<usize>>,
}

fn align_branch_to_base(
    base: &[Paragraph],
    branch: &[Paragraph],
    cfg: &SequenceDiffConfig,
) -> BranchAlignment {
    let seq = diff_paragraph_sequences(base, branch, cfg);
    let mut base_actions = vec![BranchAction::Delete; base.len()];
    let mut inserts_at_gap: BTreeMap<usize, Vec<usize>> = BTreeMap::new();

    // Map branch_idx -> nearest preceding kept/modified base_idx + 1 (gap index in 0..=base.len())
    let mut branch_to_base_anchor: BTreeMap<usize, usize> = BTreeMap::new();
    for edit in &seq.edits {
        match *edit {
            SeqEdit::Keep { old_idx, new_idx } => {
                base_actions[old_idx] = BranchAction::Keep { new_idx };
                branch_to_base_anchor.insert(new_idx, old_idx + 1);
            }
            SeqEdit::Modify {
                old_idx, new_idx, ..
            } => {
                base_actions[old_idx] = BranchAction::Modify { new_idx };
                branch_to_base_anchor.insert(new_idx, old_idx + 1);
            }
            SeqEdit::Delete { old_idx } => {
                base_actions[old_idx] = BranchAction::Delete;
            }
            SeqEdit::Move { .. } | SeqEdit::Insert { .. } => {}
        }
    }

    let resolve_gap = |new_idx: usize| -> usize {
        branch_to_base_anchor
            .range(..new_idx)
            .next_back()
            .map(|(_, &gap)| gap)
            .unwrap_or(0)
    };

    for edit in &seq.edits {
        match *edit {
            SeqEdit::Move {
                old_idx, new_idx, ..
            } => {
                let target_gap = resolve_gap(new_idx);
                base_actions[old_idx] = BranchAction::Move {
                    new_idx,
                    target_gap,
                };
            }
            SeqEdit::Insert { new_idx } => {
                let gap = resolve_gap(new_idx);
                inserts_at_gap.entry(gap).or_default().push(new_idx);
            }
            _ => {}
        }
    }

    BranchAlignment {
        base_actions,
        inserts_at_gap,
    }
}

struct SlotMap {
    matched: Vec<Option<usize>>,
    inserts_at_gap: BTreeMap<usize, Vec<usize>>,
}

fn raw_ops_to_slot_map(base_len: usize, ops: &[RawEditOp]) -> SlotMap {
    let mut matched = vec![None; base_len];
    let mut inserts_at_gap: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut current_gap = 0usize;
    for &op in ops {
        match op {
            RawEditOp::Keep { old_idx, new_idx } => {
                matched[old_idx] = Some(new_idx);
                current_gap = old_idx + 1;
            }
            RawEditOp::Delete { old_idx } => {
                matched[old_idx] = None;
                current_gap = old_idx + 1;
            }
            RawEditOp::Insert { new_idx } => {
                inserts_at_gap.entry(current_gap).or_default().push(new_idx);
            }
        }
    }
    SlotMap {
        matched,
        inserts_at_gap,
    }
}

fn seq_result_to_slot_map(base_len: usize, edits: &[SeqEdit]) -> SlotMap {
    let mut matched = vec![None; base_len];
    let mut inserts_at_gap: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut current_gap = 0usize;
    for edit in edits {
        match *edit {
            SeqEdit::Keep { old_idx, new_idx }
            | SeqEdit::Modify {
                old_idx, new_idx, ..
            }
            | SeqEdit::Move {
                old_idx, new_idx, ..
            } => {
                matched[old_idx] = Some(new_idx);
                current_gap = old_idx + 1;
            }
            SeqEdit::Delete { old_idx } => {
                matched[old_idx] = None;
                current_gap = old_idx + 1;
            }
            SeqEdit::Insert { new_idx } => {
                inserts_at_gap.entry(current_gap).or_default().push(new_idx);
            }
        }
    }
    SlotMap {
        matched,
        inserts_at_gap,
    }
}

fn opt_ctrl_eq(a: &Option<InlineControl>, b: &Option<InlineControl>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(ca), Some(cb)) => controls_equal(ca, cb),
        _ => false,
    }
}

/// Attempt a clean word-token-level diff3 merge of `(base, ours, theirs)`.
///
/// Returns `Some(merged)` iff all token edits from `ours` and `theirs` are strictly disjoint
/// (or identical); returns `None` when both branches modify overlapping token spans.
fn try_token_diff3_merge(
    base: &str,
    ours: &str,
    theirs: &str,
    cfg: &SequenceDiffConfig,
) -> Option<String> {
    // Only attempt token diff3 when base has multiple tokens and non-trivial overlap
    let b_toks: Vec<String> = tokenize_words(base).into_iter().map(|t| t.text).collect();
    if b_toks.len() < 3 {
        return None;
    }
    if text_similarity(base, ours) < 0.25 && text_similarity(base, theirs) < 0.25 {
        return None;
    }

    let o_toks: Vec<String> = tokenize_words(ours).into_iter().map(|t| t.text).collect();
    let t_toks: Vec<String> = tokenize_words(theirs).into_iter().map(|t| t.text).collect();

    let (o_raw, _) = patience_myers_raw(&b_toks, &o_toks, cfg);
    let (t_raw, _) = patience_myers_raw(&b_toks, &t_toks, cfg);

    // Represent each branch as per-base-slot replacement chunks + gap insertions
    let o_chunks = extract_token_chunks(b_toks.len(), &o_toks, &o_raw);
    let t_chunks = extract_token_chunks(b_toks.len(), &t_toks, &t_raw);

    let mut out = String::with_capacity(ours.len().max(theirs.len()) + 16);

    for gap in 0..=b_toks.len() {
        let o_ins = &o_chunks.gap_inserts[gap];
        let t_ins = &t_chunks.gap_inserts[gap];
        match (o_ins.is_empty(), t_ins.is_empty()) {
            (true, true) => {}
            (false, true) => {
                for s in o_ins {
                    out.push_str(s);
                }
            }
            (true, false) => {
                for s in t_ins {
                    out.push_str(s);
                }
            }
            (false, false) => {
                if o_ins == t_ins {
                    for s in o_ins {
                        out.push_str(s);
                    }
                } else {
                    return None;
                }
            }
        }

        if gap >= b_toks.len() {
            continue;
        }
        let b_tok = &b_toks[gap];
        let o_slot = &o_chunks.slot_replacements[gap];
        let t_slot = &t_chunks.slot_replacements[gap];

        let o_changed = !(o_slot.len() == 1 && &o_slot[0] == b_tok);
        let t_changed = !(t_slot.len() == 1 && &t_slot[0] == b_tok);

        match (o_changed, t_changed) {
            (false, false) => out.push_str(b_tok),
            (true, false) => {
                for s in o_slot {
                    out.push_str(s);
                }
            }
            (false, true) => {
                for s in t_slot {
                    out.push_str(s);
                }
            }
            (true, true) => {
                if o_slot == t_slot {
                    for s in o_slot {
                        out.push_str(s);
                    }
                } else {
                    return None;
                }
            }
        }
    }

    Some(out)
}

struct TokenChunks {
    gap_inserts: Vec<Vec<String>>,
    slot_replacements: Vec<Vec<String>>,
}

fn extract_token_chunks(base_len: usize, branch: &[String], ops: &[RawEditOp]) -> TokenChunks {
    let mut gap_inserts: Vec<Vec<String>> = vec![Vec::new(); base_len + 1];
    let mut slot_replacements: Vec<Vec<String>> = vec![Vec::new(); base_len];

    let mut i = 0usize;
    let mut cur_base = 0usize;
    while i < ops.len() {
        match ops[i] {
            RawEditOp::Keep { old_idx, new_idx } => {
                slot_replacements[old_idx] = vec![branch[new_idx].clone()];
                cur_base = old_idx + 1;
                i += 1;
            }
            RawEditOp::Delete { .. } | RawEditOp::Insert { .. } => {
                let mut dels = Vec::new();
                let mut ins = Vec::new();
                while i < ops.len() {
                    match ops[i] {
                        RawEditOp::Delete { old_idx } => {
                            dels.push(old_idx);
                            cur_base = old_idx + 1;
                            i += 1;
                        }
                        RawEditOp::Insert { new_idx } => {
                            ins.push(branch[new_idx].clone());
                            i += 1;
                        }
                        RawEditOp::Keep { .. } => break,
                    }
                }
                if dels.is_empty() {
                    gap_inserts[cur_base].extend(ins);
                } else {
                    // Attach the replacement tokens to the first deleted slot; remaining deleted slots become empty
                    slot_replacements[dels[0]] = ins;
                    for &d in &dels[1..] {
                        slot_replacements[d] = Vec::new();
                    }
                }
            }
        }
    }

    TokenChunks {
        gap_inserts,
        slot_replacements,
    }
}
