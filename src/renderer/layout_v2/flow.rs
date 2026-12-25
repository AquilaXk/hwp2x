//! Unified Fixed-Point Page Flow Engine (`LayoutEngineV2`) — Spec §2.1–§2.2.
//!
//! Unifies `typeset`, `float_placement`, `table_layout`, `pagination`, `shapes`, `equation`,
//! `ooxml_chart`, and `emf` into a single authoritative incremental fixed-point layout engine
//! emitting validated Paint IR v2 (`PaintDocument`) + `Vec<PageCheckpoint>` + `CrossRefTable`
//! + live `Vec<TocEntry>`.

use crate::emf;
use crate::model::{
    AutoNumKind, CellBreakMode, ColDef, ColumnType, DocInfo, DocInfoExt, Document,
    DocumentLossless, FieldKind, FootnoteObject, FootnotePlacement, HeadingKind, InlineControl,
    MasterPageTarget, MemoEntry, PageDef, PageHidingFlags, PageNumPos, Paragraph, ParagraphExt,
    RichFieldKind, RichInlineControl, RichMasterPage, RichPictureObject, RichTable, Run, Section,
    SectionDef, Table, TablePageBreak, TextFlowSide, TextWrapMode, TrackChangeKind,
    TrackChangeMarkerKind, TrackChangeViewMode, VerticalTextMode,
};
use crate::ooxml_chart::{self, ExtendedChart};
use crate::paint::{
    BorderLineStyle as PaintBorderLineStyle, ClipShape, LayerNode, LinkAnnotation, LinkTarget,
    LogicalPos, PaintBrush, PaintColor, PaintCommand, PaintDocument, PaintPage, PaintPlane,
    ResourceArena, SemanticRole, StrikeoutSpec, StrikeoutStyle, StrokeStyle, TextSourceTable,
    UnderlinePosition, UnderlineSpec, UnderlineStyle, fnv1a_64, is_safe_uri_str,
    paint_ops_to_commands,
};
use crate::renderer::equation;
use crate::renderer::float_placement::{
    AnchorContext, FloatMargins, FloatPlacementEngine, FloatPlacementRequest, FloatWrapMode,
    HorzObjAlign, HorzRelTo, VertObjAlign, VertRelTo,
};
use crate::renderer::font_env::{FontCategory, FontEnvironment};
use crate::renderer::layout::{NumberingState, RenderProfile};
use crate::renderer::layout_v2::checkpoint::{
    ColumnCheckpointState, CounterCheckpointState, FurnitureCheckpointState,
    IncrementalRelayoutStats, PageCheckpoint, ParaCacheKey, ParaLayoutCache, StructuralCursor,
    find_dirty_start_page, fingerprint_col_def, fingerprint_lanes, fingerprint_paragraph,
    quantize_px,
};
use crate::renderer::layout_v2::compat::{
    CompatFlags, GridContainerScope, LineMetricsInput, clamp_table_cell_margins,
    compute_line_metrics, effective_space_before_px,
};
use crate::renderer::layout_v2::cross_ref::{
    BookmarkLocation, ConvergenceReport, CrossRefTable, MAX_CONVERGENCE_PASSES, TocEntry,
    build_bookmark_outline, substitute_paragraph_fields, toc_entries_stabilized,
};
use crate::renderer::layout_v2::lookahead::{
    LookaheadBlockKind, LookaheadCandidate, SplitDecision, decide_block_placement,
};
use crate::renderer::layout_v2::vertical_sec::layout_vertical_section;
use crate::renderer::pagination::{
    AutoNumCounters, BodyLineNoteRef, ColumnBandItem, ColumnGeometry, ContinuationNote,
    EndnoteCollector, LineNumberState, MeasuredNote, MeasuredNoteLine, MemoCalloutInput,
    NoteCounterState, compute_notes_area_height, converge_page_footnotes, effective_page_hiding,
    emit_column_separators, emit_endnotes_paginated, emit_hidden_comment_indicator,
    emit_line_number_command, emit_margin_change_bar, emit_page_border_fill, emit_page_footnotes,
    emit_page_num_pos, emit_watermark, layout_and_emit_memo_balloons, layout_column_band,
    master_page_paint_plane, resolve_author_color, resolve_bin_image_asset,
    resolve_rich_border_fill, select_footer_for_page, select_header_for_page,
    select_master_pages_for_page, should_suppress_clickhere_field,
};
use crate::renderer::shapes::{self, ShapeRenderContext, picture::render_picture};
use crate::renderer::table_layout::{
    CellContentMetrics, CellLineSlice, ColumnSizingMode, ColumnWidthConstraint, PositionedTable,
    RowHeightDistribution, SplitConfig, emit_fill_brush, layout_rich_table, layout_table,
    paint_positioned_table, split_table_across_pages,
};
use crate::renderer::typeset::{
    TypesetContext, TypesetLine, TypesetParagraph, emit_char_overlap_commands,
    emit_typeset_line_commands, solve_char_overlap, solve_ruby_layout, typeset_paragraph,
};
use crate::units::{HwpUnit, RectPx};
use serde::{Deserialize, Serialize};

/// Maximum `MergedColumn` dynamic footnote rollback iterations per multi-column page band (Spec §2.2.9).
const MAX_MERGED_COLUMN_ROLLBACKS: usize = 4;

/// Configuration options for [`LayoutEngineV2`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutV2Options {
    pub profile: RenderProfile,
    /// Optional explicit override for `TrackChangeViewMode` (`None` = use `DocInfoExt.track_change_config`).
    pub track_change_view: Option<TrackChangeViewMode>,
    /// Maximum convergence passes (`1..=3`, default `3`).
    pub max_convergence_passes: usize,
    /// Honor 20-byte `LayoutCompatibility` flags & target program presets (default `true`).
    pub enable_compat_flags: bool,
    /// Optional explicit [`CompatFlags`] override for testing or custom emulation.
    pub compat_override: Option<CompatFlags>,
    /// Enable widow/orphan, `keep_lines_together`, and `keep_with_next` lookahead (default `true`).
    pub enable_lookahead: bool,
    /// Enable per-paragraph [`ParaLayoutCache`] reuse across incremental updates (default `true`).
    pub enable_para_cache: bool,
}

impl Default for LayoutV2Options {
    fn default() -> Self {
        Self {
            profile: RenderProfile::Screen,
            track_change_view: None,
            max_convergence_passes: MAX_CONVERGENCE_PASSES,
            enable_compat_flags: true,
            compat_override: None,
            enable_lookahead: true,
            enable_para_cache: true,
        }
    }
}

/// Geometry summary for a single rendered page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageGeometry {
    pub page_index: usize,
    pub section_index: usize,
    pub page_in_section: usize,
    pub page_number: u32,
    pub width_px: f64,
    pub height_px: f64,
    pub content_rect: RectPx,
    pub is_vertical: bool,
    pub column_count: usize,
    pub used_height_px: f64,
    pub footnote_area_height_px: f64,
    pub has_dynamic_fields: bool,
}

/// Structured layout diagnostic codes emitted by [`LayoutEngineV2`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LayoutDiagnosticCode {
    KeepChainRelaxed,
    HeaderRepeatSuppressed,
    ConvergencePassCapReached,
    FootnoteSplitAcrossPages,
    MergedColumnRollback,
    OversizedAtomicBlock,
}

/// Structured layout diagnostic record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutDiagnostic {
    pub code: LayoutDiagnosticCode,
    pub section_index: usize,
    pub para_index: Option<usize>,
    pub page_index: Option<usize>,
    pub message: String,
}

/// Complete output of [`LayoutEngineV2::layout_document`] / `layout_lossless` / `relayout_incremental`.
#[derive(Debug, Clone)]
pub struct LayoutV2Output {
    pub paint_document: PaintDocument,
    pub page_geometries: Vec<PageGeometry>,
    /// Entry [`PageCheckpoint`] snapshot for every page `0..pages.len()`.
    pub checkpoints: Vec<PageCheckpoint>,
    pub cross_refs: CrossRefTable,
    pub toc_entries: Vec<TocEntry>,
    pub compat_flags: CompatFlags,
    pub convergence: ConvergenceReport,
    pub diagnostics: Vec<LayoutDiagnostic>,
    pub incremental_stats: Option<IncrementalRelayoutStats>,
}

/// A tracked revision span retained for visual styling in `TrackChangeViewMode::Markup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackedMarkupSpan {
    /// Character offset range `[char_start, char_end)` inside the filtered paragraph text.
    pub char_start: usize,
    pub char_end: usize,
    pub is_delete: bool,
    pub color: PaintColor,
}

/// Result of pre-shaping track-change run filtering.
#[derive(Debug, Clone)]
pub struct FilteredParagraph {
    pub paragraph: Paragraph,
    pub markup_spans: Vec<TrackedMarkupSpan>,
    pub has_tracked_changes: bool,
    pub primary_bar_color: Option<PaintColor>,
}

/// Filter a paragraph's runs according to [`TrackChangeViewMode`] **BEFORE** typesetting and
/// line breaking (Spec §2.2.10).
///
/// - `Final`: strips `TrackChangeKind::Delete` character slices from `Run.text` so deleted runs
///   contribute zero width during line breaking!
/// - `Original`: strips `TrackChangeKind::Insert` character slices from `Run.text` so inserted
///   runs contribute zero width!
/// - `Markup`: retains both inserted and deleted runs and returns exact character-offset
///   [`TrackedMarkupSpan`]s for author-colored underlines, strikethroughs, and 2px margin change bars.
pub fn filter_paragraph_runs_for_track_changes(
    para: &Paragraph,
    p_ext: Option<&ParagraphExt>,
    doc_info_ext: &DocInfoExt,
    view_mode: TrackChangeViewMode,
) -> FilteredParagraph {
    let Some(ext) = p_ext else {
        return FilteredParagraph {
            paragraph: para.clone(),
            markup_spans: Vec::new(),
            has_tracked_changes: false,
            primary_bar_color: None,
        };
    };
    if ext.track_change_markers.is_empty() {
        return FilteredParagraph {
            paragraph: para.clone(),
            markup_spans: Vec::new(),
            has_tracked_changes: false,
            primary_bar_color: None,
        };
    }

    // Total character count across text runs.
    let total_chars: usize = para.runs.iter().map(|r| r.text.chars().count()).sum();

    // Pair open/close track-change markers into resolved character ranges `(start, end, tc_id, kind)`.
    let mut sorted = ext.track_change_markers.clone();
    sorted.sort_by_key(|m| m.pos);
    let mut open_ins: Vec<(u32, usize)> = Vec::new();
    let mut open_del: Vec<(u32, usize)> = Vec::new();
    let mut spans: Vec<(usize, usize, u32, TrackChangeKind)> = Vec::new();

    for m in &sorted {
        let pos = (m.pos as usize).min(total_chars);
        match m.kind {
            TrackChangeMarkerKind::InsertBegin => open_ins.push((m.tc_id, pos)),
            TrackChangeMarkerKind::InsertEnd => {
                if let Some(i) = open_ins.iter().rposition(|(id, _)| *id == m.tc_id) {
                    let (tc_id, start) = open_ins.remove(i);
                    if pos > start {
                        spans.push((start, pos, tc_id, TrackChangeKind::Insert));
                    }
                }
            }
            TrackChangeMarkerKind::DeleteBegin => open_del.push((m.tc_id, pos)),
            TrackChangeMarkerKind::DeleteEnd => {
                if let Some(i) = open_del.iter().rposition(|(id, _)| *id == m.tc_id) {
                    let (tc_id, start) = open_del.remove(i);
                    if pos > start {
                        spans.push((start, pos, tc_id, TrackChangeKind::Delete));
                    }
                }
            }
        }
    }
    for (tc_id, start) in open_ins {
        if total_chars > start {
            spans.push((start, total_chars, tc_id, TrackChangeKind::Insert));
        }
    }
    for (tc_id, start) in open_del {
        if total_chars > start {
            spans.push((start, total_chars, tc_id, TrackChangeKind::Delete));
        }
    }

    if spans.is_empty() {
        return FilteredParagraph {
            paragraph: para.clone(),
            markup_spans: Vec::new(),
            has_tracked_changes: false,
            primary_bar_color: None,
        };
    }

    let lookup_color = |tc_id: u32| -> PaintColor {
        let author_id = doc_info_ext
            .track_changes
            .iter()
            .find(|tc| tc.id == tc_id)
            .map(|tc| tc.author_id)
            .unwrap_or(tc_id);
        resolve_author_color(author_id, &doc_info_ext.track_change_authors)
    };

    let mut out_para = para.clone();
    out_para.runs.clear();
    // Invalidate precomputed `line_segs` whenever track-change filtering alters text!
    out_para.line_segs.clear();

    let mut markup_spans: Vec<TrackedMarkupSpan> = Vec::new();
    let mut has_changes = false;
    let mut primary_bar_color: Option<PaintColor> = None;
    let mut raw_char_cursor = 0usize;
    let mut filtered_char_cursor = 0usize;

    for run in &para.runs {
        if run.text.is_empty() {
            if run.control.is_some() {
                out_para.runs.push(run.clone());
            }
            continue;
        }
        let chars: Vec<char> = run.text.chars().collect();
        let run_start = raw_char_cursor;
        let run_end = raw_char_cursor + chars.len();
        raw_char_cursor = run_end;

        let mut kept = String::with_capacity(run.text.len());
        let mut active_markup: Option<(usize, bool, PaintColor)> = None;

        for (offset, &ch) in chars.iter().enumerate() {
            let abs_pos = run_start + offset;
            let active = spans
                .iter()
                .rev()
                .find(|&&(s, e, _, _)| abs_pos >= s && abs_pos < e);

            let (keep_char, mark_info) = match active {
                None => (true, None),
                Some(&(_, _, tc_id, TrackChangeKind::Insert)) => {
                    has_changes = true;
                    let c = lookup_color(tc_id);
                    primary_bar_color.get_or_insert(c);
                    match view_mode {
                        TrackChangeViewMode::Final => (true, None),
                        TrackChangeViewMode::Original => (false, None),
                        TrackChangeViewMode::Markup => (true, Some((false, c))),
                    }
                }
                Some(&(_, _, tc_id, TrackChangeKind::Delete)) => {
                    has_changes = true;
                    let c = lookup_color(tc_id);
                    primary_bar_color.get_or_insert(c);
                    match view_mode {
                        TrackChangeViewMode::Final => (false, None),
                        TrackChangeViewMode::Original => (true, None),
                        TrackChangeViewMode::Markup => (true, Some((true, c))),
                    }
                }
                Some(&(_, _, tc_id, TrackChangeKind::Format)) => {
                    has_changes = true;
                    let c = lookup_color(tc_id);
                    primary_bar_color.get_or_insert(c);
                    (true, None)
                }
            };

            if keep_char {
                kept.push(ch);
                match (active_markup, mark_info) {
                    (Some((st, del, col)), Some((ndel, ncol))) if del == ndel && col == ncol => {
                        active_markup = Some((st, del, col));
                    }
                    (Some((st, del, col)), next) => {
                        if filtered_char_cursor > st {
                            markup_spans.push(TrackedMarkupSpan {
                                char_start: st,
                                char_end: filtered_char_cursor,
                                is_delete: del,
                                color: col,
                            });
                        }
                        active_markup = next.map(|(d, c)| (filtered_char_cursor, d, c));
                    }
                    (None, Some((d, c))) => {
                        active_markup = Some((filtered_char_cursor, d, c));
                    }
                    (None, None) => {}
                }
                filtered_char_cursor += 1;
            }
        }

        if let Some((st, del, col)) = active_markup
            && filtered_char_cursor > st
        {
            markup_spans.push(TrackedMarkupSpan {
                char_start: st,
                char_end: filtered_char_cursor,
                is_delete: del,
                color: col,
            });
        }

        if !kept.is_empty() || run.control.is_some() {
            out_para.runs.push(Run {
                char_shape_id: run.char_shape_id,
                text: kept,
                control: run.control.clone(),
            });
        }
    }

    FilteredParagraph {
        paragraph: out_para,
        markup_spans,
        has_tracked_changes: has_changes,
        primary_bar_color,
    }
}

/// Pending hyperlink collected during layout and finalized against resolved bookmarks.
#[derive(Debug, Clone)]
struct PendingLink {
    page_index: usize,
    rect: RectPx,
    raw_target: String,
    title: Option<String>,
}

/// Per-page metadata retained for Pass-2 furniture emission (headers, footers, borders, watermarks, memos).
#[derive(Debug, Clone)]
struct PageFurnitureRecord {
    section_index: usize,
    page_in_section: usize,
    page_number: u32,
    page_def: PageDef,
    hiding_override: Option<PageHidingFlags>,
    page_num_pos: Option<PageNumPos>,
    memos: Vec<(MemoEntry, RectPx)>,
}

/// Pre-measured body paragraph block ready for lookahead pagination and line-slice emission.
#[derive(Debug, Clone)]
struct PreparedParagraph {
    para_idx: usize,
    effective_para: Paragraph,
    typeset: TypesetParagraph,
    line_heights: Vec<f64>,
    line_baseline_offsets: Vec<f64>,
    space_before_px: f64,
    space_after_px: f64,
    widow_orphan: bool,
    keep_lines_together: bool,
    keep_with_next: bool,
    page_break_before: bool,
    column_break_before: bool,
    suppress_line_numbers: bool,
    has_dynamic_fields: bool,
    resolved_fields: Vec<(usize, String)>,
    markup_spans: Vec<TrackedMarkupSpan>,
    has_tracked_changes: bool,
    primary_bar_color: Option<PaintColor>,
    has_text: bool,
    footnotes: Vec<FootnoteObject>,
    is_outline_heading: bool,
    outline_level: u8,
    heading_title: String,
}

/// Unified Incremental Fixed-Point Layout Engine v2 (Spec §2).
#[derive(Debug, Clone, Default)]
pub struct LayoutEngineV2 {
    para_cache: ParaLayoutCache,
    cached_pages: Vec<PaintPage>,
    cached_geometries: Vec<PageGeometry>,
    cached_entry_checkpoints: Vec<PageCheckpoint>,
    cached_exit_checkpoints: Vec<PageCheckpoint>,
    cached_cross_refs: CrossRefTable,
    cached_toc_entries: Vec<TocEntry>,
    cached_resources: ResourceArena,
    cached_text_source: TextSourceTable,
    cached_compat_flags: CompatFlags,
    last_options: LayoutV2Options,
    has_cache: bool,
}

impl LayoutEngineV2 {
    /// Construct a fresh stateful [`LayoutEngineV2`].
    pub fn new() -> Self {
        Self::default()
    }

    /// One-shot convenience entry point laying out a canonical [`Document`] into [`LayoutV2Output`].
    pub fn layout_document(doc: &Document, opts: &LayoutV2Options) -> LayoutV2Output {
        let lossless = lossless_from_document_with_masters(doc);
        let mut engine = Self::new();
        engine.layout_lossless(&lossless, opts)
    }

    /// Full multi-pass (up to 3 passes) fixed-point layout of a [`DocumentLossless`], populating
    /// checkpoints, cross-reference table, TOC entries, and internal incremental caches.
    pub fn layout_lossless(
        &mut self,
        lossless: &DocumentLossless,
        opts: &LayoutV2Options,
    ) -> LayoutV2Output {
        let compat = resolve_effective_compat(lossless, opts);
        let max_passes = opts.max_convergence_passes.clamp(1, MAX_CONVERGENCE_PASSES);

        let mut prev_xref = CrossRefTable::new(1);
        let mut prev_toc: Vec<TocEntry> = Vec::new();
        let mut total_pages_per_pass: Vec<u32> = Vec::with_capacity(max_passes);
        let mut final_pass: Option<SinglePassResult> = None;
        let mut converged = false;

        for pass_idx in 0..max_passes {
            let pass_res =
                self.run_layout_pass(lossless, opts, compat, &prev_xref, &prev_toc, None);
            let curr_total = pass_res.cross_refs.total_pages;
            total_pages_per_pass.push(curr_total);

            let any_dynamic = pass_res
                .page_geometries
                .iter()
                .any(|g| g.has_dynamic_fields);

            let stable = !any_dynamic
                || (pass_res.cross_refs.is_stabilized_against(&prev_xref)
                    && toc_entries_stabilized(&prev_toc, &pass_res.toc_entries));

            prev_xref = pass_res.cross_refs.clone();
            prev_toc = pass_res.toc_entries.clone();
            final_pass = Some(pass_res);

            if stable {
                converged = true;
                break;
            }
            if pass_idx + 1 == max_passes
                && let Some(ref mut fp) = final_pass
            {
                fp.diagnostics.push(LayoutDiagnostic {
                    code: LayoutDiagnosticCode::ConvergencePassCapReached,
                    section_index: 0,
                    para_index: None,
                    page_index: None,
                    message: format!(
                        "Cross-reference convergence reached pass cap ({max_passes}); stabilized deterministically"
                    ),
                });
            }
        }

        let mut res = final_pass.unwrap_or_else(|| {
            self.run_layout_pass(lossless, opts, compat, &prev_xref, &prev_toc, None)
        });
        let dirty_ref_pages: Vec<usize> = res
            .page_geometries
            .iter()
            .filter(|g| g.has_dynamic_fields)
            .map(|g| g.page_index)
            .collect();

        let convergence = ConvergenceReport {
            passes_executed: total_pages_per_pass.len(),
            converged,
            total_pages_per_pass,
            dirty_ref_pages,
        };

        // Store caches for subsequent `relayout_incremental` calls!
        self.cached_pages = res.paint_document.pages.clone();
        self.cached_geometries = res.page_geometries.clone();
        self.cached_entry_checkpoints = res.entry_checkpoints.clone();
        self.cached_exit_checkpoints = res.exit_checkpoints.clone();
        self.cached_cross_refs = res.cross_refs.clone();
        self.cached_toc_entries = res.toc_entries.clone();
        self.cached_resources = res.paint_document.resources.clone();
        self.cached_text_source = res.paint_document.text_sources.clone();
        self.cached_compat_flags = compat;
        self.last_options = opts.clone();
        self.has_cache = true;

        LayoutV2Output {
            paint_document: res.paint_document,
            page_geometries: res.page_geometries,
            checkpoints: res.entry_checkpoints,
            cross_refs: res.cross_refs,
            toc_entries: res.toc_entries,
            compat_flags: compat,
            convergence,
            diagnostics: std::mem::take(&mut res.diagnostics),
            incremental_stats: None,
        }
    }

    /// Incrementally re-lay out `doc` after a mutation at `(dirty_section, dirty_para)`.
    ///
    /// Starts directly from the latest clean [`PageCheckpoint`] preceding `(dirty_section, dirty_para)`
    /// (reusing all prefix pages in O(1)) and **terminates early** the instant a newly laid-out
    /// page's exit [`PageCheckpoint`] matches the cached entry checkpoint of the following page
    /// (reusing all trailing pages in O(1))!
    pub fn relayout_incremental(
        &mut self,
        lossless: &DocumentLossless,
        dirty_section: usize,
        dirty_para: usize,
    ) -> LayoutV2Output {
        let opts = self.last_options.clone();
        if !self.has_cache
            || self.cached_pages.is_empty()
            || self.cached_entry_checkpoints.len() != self.cached_pages.len()
            || dirty_section >= lossless.document.sections.len()
        {
            return self.layout_lossless(lossless, &opts);
        }

        let compat = resolve_effective_compat(lossless, &opts);
        if compat != self.cached_compat_flags {
            return self.layout_lossless(lossless, &opts);
        }

        // Determine if the edited paragraph or its predecessor participates in keep/widow constraints
        // across a page boundary (if so, step back 1 page inside the same section).
        let sec = &lossless.document.sections[dirty_section];
        let step_back_for_keep = {
            let curr_keep = sec.paragraphs.get(dirty_para).is_some_and(|p| {
                let ps = lossless.document.doc_info.para_shape(p.para_shape_id);
                ps.keep_with_next || ps.keep_lines_together || ps.widow_orphan
            });
            let prev_keep = dirty_para > 0
                && sec.paragraphs.get(dirty_para - 1).is_some_and(|p| {
                    let ps = lossless.document.doc_info.para_shape(p.para_shape_id);
                    ps.keep_with_next
                });
            curr_keep || prev_keep
        };

        let start_page = find_dirty_start_page(
            &self.cached_entry_checkpoints,
            dirty_section,
            dirty_para,
            step_back_for_keep,
        );

        let resume = IncrementalResumePlan {
            start_page_idx: start_page,
            dirty_section,
            dirty_para,
        };

        let prev_xref = self.cached_cross_refs.clone();
        let prev_toc = self.cached_toc_entries.clone();

        let res =
            self.run_layout_pass(lossless, &opts, compat, &prev_xref, &prev_toc, Some(resume));

        // If total page count or bookmarks/TOC changed AND the document has dynamic fields,
        // run a follow-up full convergence pass so TotalPage / CrossRef / TOC stay exact.
        let any_dynamic = res.page_geometries.iter().any(|g| g.has_dynamic_fields);
        if any_dynamic
            && (!res.cross_refs.is_stabilized_against(&prev_xref)
                || !toc_entries_stabilized(&prev_toc, &res.toc_entries))
        {
            let inc_stats = res.incremental_stats;
            let mut full_out = self.layout_lossless(lossless, &opts);
            full_out.incremental_stats = inc_stats;
            return full_out;
        }

        // Commit updated incremental caches!
        self.cached_pages = res.paint_document.pages.clone();
        self.cached_geometries = res.page_geometries.clone();
        self.cached_entry_checkpoints = res.entry_checkpoints.clone();
        self.cached_exit_checkpoints = res.exit_checkpoints.clone();
        self.cached_cross_refs = res.cross_refs.clone();
        self.cached_toc_entries = res.toc_entries.clone();
        self.cached_resources = res.paint_document.resources.clone();
        self.cached_text_source = res.paint_document.text_sources.clone();
        self.has_cache = true;

        let total_pages = res.cross_refs.total_pages;
        LayoutV2Output {
            paint_document: res.paint_document,
            page_geometries: res.page_geometries,
            checkpoints: res.entry_checkpoints,
            cross_refs: res.cross_refs,
            toc_entries: res.toc_entries,
            compat_flags: compat,
            convergence: ConvergenceReport {
                passes_executed: 1,
                converged: true,
                total_pages_per_pass: vec![total_pages],
                dirty_ref_pages: Vec::new(),
            },
            diagnostics: res.diagnostics,
            incremental_stats: res.incremental_stats,
        }
    }

    /// Convenience wrapper running [`Self::relayout_incremental`] directly on a canonical [`Document`].
    pub fn relayout_document_incremental(
        &mut self,
        doc: &Document,
        dirty_section: usize,
        dirty_para: usize,
    ) -> LayoutV2Output {
        let lossless = lossless_from_document_with_masters(doc);
        self.relayout_incremental(&lossless, dirty_section, dirty_para)
    }

    pub fn para_cache_hits(&self) -> usize {
        self.para_cache.hits()
    }

    pub fn para_cache_misses(&self) -> usize {
        self.para_cache.misses()
    }

    pub fn cached_page_count(&self) -> usize {
        self.cached_pages.len()
    }
}

#[derive(Debug, Clone, Copy)]
struct IncrementalResumePlan {
    start_page_idx: usize,
    dirty_section: usize,
    dirty_para: usize,
}

struct SinglePassResult {
    paint_document: PaintDocument,
    page_geometries: Vec<PageGeometry>,
    entry_checkpoints: Vec<PageCheckpoint>,
    exit_checkpoints: Vec<PageCheckpoint>,
    cross_refs: CrossRefTable,
    toc_entries: Vec<TocEntry>,
    diagnostics: Vec<LayoutDiagnostic>,
    incremental_stats: Option<IncrementalRelayoutStats>,
}

impl LayoutEngineV2 {
    #[allow(clippy::too_many_arguments)]
    fn run_layout_pass(
        &mut self,
        lossless: &DocumentLossless,
        opts: &LayoutV2Options,
        compat: CompatFlags,
        prev_xref: &CrossRefTable,
        prev_toc: &[TocEntry],
        resume: Option<IncrementalResumePlan>,
    ) -> SinglePassResult {
        let doc = &lossless.document;
        let doc_info = &doc.doc_info;
        let doc_info_ext = &lossless.doc_info_ext;
        let paint_profile: crate::paint::RenderProfile = opts.profile;

        let mut paint_doc = PaintDocument::new(0, paint_profile);
        let font_env = FontEnvironment::default_system();
        let ts_ctx = TypesetContext::new(doc_info, font_env).with_doc_info_ext(doc_info_ext);
        let style_epoch = compute_style_epoch(doc_info, compat);

        let tc_view_mode = opts.track_change_view.unwrap_or_else(|| {
            doc_info_ext
                .track_change_config
                .as_ref()
                .map(|c| c.view_mode)
                .unwrap_or(TrackChangeViewMode::Final)
        });

        let mut page_geometries: Vec<PageGeometry> = Vec::new();
        let mut entry_checkpoints: Vec<PageCheckpoint> = Vec::new();
        let mut exit_checkpoints: Vec<PageCheckpoint> = Vec::new();
        let mut page_furniture: Vec<PageFurnitureRecord> = Vec::new();
        let mut diagnostics: Vec<LayoutDiagnostic> = Vec::new();
        let mut pending_links: Vec<PendingLink> = Vec::new();

        let mut curr_xref = CrossRefTable::new(prev_xref.total_pages);
        let mut curr_toc: Vec<TocEntry> = Vec::new();
        let mut endnote_collector = EndnoteCollector::new();

        let mut note_counters = NoteCounterState::new(
            lossless.doc_properties.footnote_start_num,
            lossless.doc_properties.endnote_start_num,
        );
        let mut line_num_state = LineNumberState::new();
        let mut auto_nums = AutoNumCounters {
            page: u32::from(lossless.doc_properties.page_start_num.max(1)),
            total_pages: prev_xref.total_pages.max(1),
            footnote: u32::from(lossless.doc_properties.footnote_start_num.saturating_sub(1)),
            endnote: u32::from(lossless.doc_properties.endnote_start_num.saturating_sub(1)),
            picture: u32::from(lossless.doc_properties.picture_start_num.saturating_sub(1)),
            table: u32::from(lossless.doc_properties.table_start_num.saturating_sub(1)),
            equation: u32::from(lossless.doc_properties.equation_start_num.saturating_sub(1)),
        };

        let mut section_defs: Vec<SectionDef> = doc
            .sections
            .iter()
            .enumerate()
            .map(|(idx, s)| resolve_effective_section_def(lossless, s, idx))
            .collect();

        // ── Optional Incremental Prefix Reuse ─────────────────────────────────
        let mut start_section_idx = 0usize;
        let mut start_para_idx = 0usize;
        let mut start_line_idx = 0usize;
        let mut pages_reused_prefix = 0usize;
        let mut pages_reused_suffix = 0usize;
        let mut early_terminated = false;
        let mut converged_at_page_idx: Option<usize> = None;

        if let Some(plan) = resume
            && plan.start_page_idx > 0
            && plan.start_page_idx < self.cached_pages.len()
        {
            let p_start = plan.start_page_idx;
            paint_doc
                .pages
                .extend_from_slice(&self.cached_pages[..p_start]);
            paint_doc.resources = self.cached_resources.clone();
            page_geometries.extend_from_slice(&self.cached_geometries[..p_start]);
            entry_checkpoints.extend_from_slice(&self.cached_entry_checkpoints[..p_start]);
            exit_checkpoints.extend_from_slice(&self.cached_exit_checkpoints[..p_start]);

            // Carry forward bookmarks & TOC entries belonging strictly to reused prefix pages.
            for (name, loc) in &self.cached_cross_refs.bookmarks {
                if loc.page_index < p_start {
                    curr_xref.bookmarks.insert(name.clone(), loc.clone());
                }
            }
            for entry in &self.cached_toc_entries {
                if entry.page_index < p_start {
                    curr_toc.push(entry.clone());
                }
            }

            // Reconstruct dummy furniture records for prefix pages (already finalized in cached PaintPage!).
            for g in &page_geometries {
                let pd = section_defs
                    .get(g.section_index)
                    .map(|sd| sd.page_def.page)
                    .unwrap_or_default();
                page_furniture.push(PageFurnitureRecord {
                    section_index: g.section_index,
                    page_in_section: g.page_in_section,
                    page_number: g.page_number,
                    page_def: pd,
                    hiding_override: None,
                    page_num_pos: None,
                    memos: Vec::new(),
                });
            }

            let entry_cp = &self.cached_entry_checkpoints[p_start];
            start_section_idx = entry_cp.cursor.section_idx;
            start_para_idx = entry_cp.cursor.para_idx;
            start_line_idx = entry_cp.cursor.line_idx;
            auto_nums = entry_cp.counters.auto_nums.clone();
            note_counters = entry_cp.counters.note_counters.clone();
            line_num_state = entry_cp.counters.line_number_state.clone();
            pages_reused_prefix = p_start;
        }

        let furniture_start_idx = pages_reused_prefix;

        // ── Section Loop ──────────────────────────────────────────────────────
        'sections: for s_idx in start_section_idx..doc.sections.len() {
            let sec = &doc.sections[s_idx];
            let sec_def = section_defs[s_idx].clone();
            let pd = sec_def.page_def.page;
            let page_w = pd.effective_width().to_px().max(1.0);
            let page_h = pd.effective_height().to_px().max(1.0);
            let content_x0 = pd.margins.left.to_px() + pd.gutter.to_px();
            let content_y0 = pd.content_top().to_px();
            let content_y1 = pd.content_bottom().to_px();
            let content_w = pd.content_width().to_px().max(40.0);
            let content_h = (content_y1 - content_y0).max(40.0);
            let line_grid_px = sec_def.line_grid.to_px().max(0.0);

            let resumed_mid_section = resume.is_some()
                && s_idx == start_section_idx
                && (start_para_idx > 0 || start_line_idx > 0 || pages_reused_prefix > 0);

            if !resumed_mid_section {
                if sec_def.start_numbers.page > 0 {
                    auto_nums.page = u32::from(sec_def.start_numbers.page);
                }
                note_counters.on_new_section(&sec_def.footnote_shape, &sec_def.endnote_shape);
                line_num_state.on_new_section(sec_def.line_number_shape);
            }

            // ── Vertical (`tategaki`) Section Flow Branch ─────────────────────
            if sec_def.text_direction != VerticalTextMode::Horizontal {
                let v_out = layout_vertical_section(
                    sec,
                    s_idx,
                    &sec_def,
                    doc_info,
                    doc_info_ext,
                    &lossless.paragraph_exts,
                    paint_doc.pages.len(),
                    auto_nums.page,
                    tc_view_mode,
                    compat,
                    prev_xref,
                    prev_toc,
                    &mut note_counters,
                    &mut line_num_state,
                );
                for bm in v_out.bookmarks {
                    curr_xref.record_bookmark(bm);
                }
                curr_toc.extend(v_out.toc_entries);
                for (k, v) in v_out.resolved_fields {
                    curr_xref.resolved_fields.insert(k, v);
                }
                let col_hash = fingerprint_col_def(&sec_def.col_def);
                for vp in v_out.pages {
                    let mut entry_cp = make_checkpoint(
                        vp.page_index,
                        StructuralCursor::new(s_idx, vp.first_para_idx, 0),
                        0,
                        content_y0,
                        content_y0,
                        col_hash,
                        vp.page_number,
                        vp.page_in_section,
                        &sec_def,
                        None,
                        None,
                        &auto_nums,
                        &note_counters,
                        &line_num_state,
                        endnote_collector.len(),
                        0,
                        0,
                        0,
                        compat,
                    );
                    entry_cp.recompute_fingerprint();

                    let mut page = PaintPage::new(vp.page_index, page_w, page_h);
                    for n in vp.body_nodes {
                        page.tree.push_node(PaintPlane::FlowContent, n);
                    }
                    for n in vp.footnote_nodes {
                        page.tree.push_node(PaintPlane::FlowContent, n);
                    }
                    for n in vp.line_number_nodes {
                        page.tree.push_node(PaintPlane::PageForeground, n);
                    }
                    for gb in vp.glyph_boxes {
                        paint_doc.text_sources.insert_run(
                            gb.logical_start,
                            gb.page_idx,
                            gb.x,
                            gb.y,
                            gb.width,
                            gb.height,
                            gb.baseline_y,
                            gb.text,
                        );
                    }
                    paint_doc.pages.push(page);
                    page_geometries.push(PageGeometry {
                        page_index: vp.page_index,
                        section_index: s_idx,
                        page_in_section: vp.page_in_section,
                        page_number: vp.page_number,
                        width_px: page_w,
                        height_px: page_h,
                        content_rect: RectPx {
                            x: content_x0,
                            y: content_y0,
                            width: content_w,
                            height: content_h,
                        },
                        is_vertical: true,
                        column_count: usize::from(sec_def.col_def.count.max(1)),
                        used_height_px: content_h,
                        footnote_area_height_px: vp.footnote_area_height_px,
                        has_dynamic_fields: vp.has_dynamic_fields,
                    });
                    page_furniture.push(PageFurnitureRecord {
                        section_index: s_idx,
                        page_in_section: vp.page_in_section,
                        page_number: vp.page_number,
                        page_def: pd,
                        hiding_override: None,
                        page_num_pos: None,
                        memos: Vec::new(),
                    });

                    auto_nums.page = vp.page_number + 1;
                    let mut exit_cp = make_checkpoint(
                        vp.page_index + 1,
                        StructuralCursor::new(s_idx, vp.next_para_idx, 0),
                        0,
                        content_y0,
                        content_y0,
                        col_hash,
                        auto_nums.page,
                        vp.page_in_section + 1,
                        &sec_def,
                        None,
                        None,
                        &auto_nums,
                        &note_counters,
                        &line_num_state,
                        endnote_collector.len(),
                        0,
                        0,
                        0,
                        compat,
                    );
                    exit_cp.recompute_fingerprint();
                    entry_checkpoints.push(entry_cp);
                    exit_checkpoints.push(exit_cp);
                }
                continue;
            }

            // ── Horizontal Section Flow ───────────────────────────────────────
            let mut active_col_def = sec_def.col_def.clone();
            let mut active_page_num_pos: Option<PageNumPos> = None;
            let mut numbering = NumberingState::default();
            let mut page_in_section = if resumed_mid_section {
                self.cached_entry_checkpoints[pages_reused_prefix]
                    .furniture
                    .page_in_section
            } else {
                0usize
            };

            let mut cur_p_idx = if s_idx == start_section_idx {
                start_para_idx
            } else {
                0usize
            };
            let mut cur_line_offset = if s_idx == start_section_idx {
                start_line_idx
            } else {
                0usize
            };

            let mut carryover_fn: Option<ContinuationNote> = None;

            // Pre-prepare paragraph lookahead descriptors for this section (using `ParaLayoutCache`!).
            let base_col_geom = ColumnGeometry::from_col_def(
                &active_col_def,
                content_x0,
                content_w,
                paint_doc.pages.len(),
            );
            let base_col_w = base_col_geom.col(0).width_px;

            let mut prepared: Vec<PreparedParagraph> = Vec::with_capacity(sec.paragraphs.len());
            for (pi, para) in sec.paragraphs.iter().enumerate() {
                let p_ext = lossless.paragraph_exts.get(&(s_idx, pi));
                let prep = self.prepare_paragraph(
                    para,
                    p_ext,
                    pi,
                    auto_nums.page,
                    base_col_geom.col(0).x_px,
                    base_col_w,
                    line_grid_px,
                    doc_info,
                    doc_info_ext,
                    &ts_ctx,
                    opts,
                    tc_view_mode,
                    compat,
                    style_epoch,
                    prev_xref,
                    prev_toc,
                );
                prepared.push(prep);
            }

            // Build lookahead candidates corresponding to `prepared`.
            let candidates: Vec<LookaheadCandidate> = prepared
                .iter()
                .map(|p| LookaheadCandidate {
                    para_idx: p.para_idx,
                    kind: LookaheadBlockKind::Paragraph {
                        line_heights: p.line_heights.clone(),
                        space_before_px: p.space_before_px,
                        space_after_px: p.space_after_px,
                    },
                    widow_orphan: p.widow_orphan,
                    keep_lines_together: p.keep_lines_together,
                    keep_with_next: p.keep_with_next,
                    page_break_before: p.page_break_before,
                    column_break_before: p.column_break_before,
                })
                .collect();

            // ── Special BalancedNewspaper / Parallel multi-column flow ────────
            if active_col_def.count > 1
                && matches!(
                    active_col_def.column_type,
                    ColumnType::BalancedNewspaper | ColumnType::Parallel
                )
                && sec.paragraphs.iter().all(|p| p.tables().next().is_none())
                && cur_p_idx == 0
                && cur_line_offset == 0
            {
                let mut band_items: Vec<ColumnBandItem> = Vec::with_capacity(prepared.len());
                for prep in &prepared {
                    let h = prep.space_before_px
                        + prep.line_heights.iter().sum::<f64>().max(14.0)
                        + prep.space_after_px;
                    band_items.push(
                        ColumnBandItem::new(prep.para_idx, h)
                            .with_column_break(prep.column_break_before),
                    );
                }

                let mut start_i = 0usize;
                let col_hash = fingerprint_col_def(&active_col_def);
                while start_i < band_items.len() || page_in_section == 0 {
                    let cur_page_idx = paint_doc.pages.len();
                    let mut entry_cp = make_checkpoint(
                        cur_page_idx,
                        StructuralCursor::new(s_idx, start_i, 0),
                        0,
                        content_y0,
                        content_y0,
                        col_hash,
                        auto_nums.page,
                        page_in_section,
                        &sec_def,
                        None,
                        active_page_num_pos.as_ref(),
                        &auto_nums,
                        &note_counters,
                        &line_num_state,
                        endnote_collector.len(),
                        0,
                        0,
                        0,
                        compat,
                    );
                    entry_cp.recompute_fingerprint();

                    let col_geom = ColumnGeometry::from_col_def(
                        &active_col_def,
                        content_x0,
                        content_w,
                        cur_page_idx,
                    );
                    let mut page = PaintPage::new(cur_page_idx, page_w, page_h);
                    let mut page_fns: Vec<MeasuredNote> = Vec::new();
                    let mut page_has_dyn = false;

                    // Couple footnotes with BalancedNewspaper height via 2-step convergence.
                    let slice = &band_items[start_i..];
                    let mut eff_bottom = content_y1;
                    let mut res = layout_column_band(&col_geom, slice, content_y0, eff_bottom);

                    // Collect footnotes referenced in placed items and re-balance if needed.
                    let mut tentative_fns: Vec<MeasuredNote> = Vec::new();
                    let mut temp_nc = note_counters.clone();
                    for pl in &res.placements {
                        let prep = &prepared[pl.item_index];
                        for fn_obj in &prep.footnotes {
                            if !fn_obj.is_endnote {
                                tentative_fns.push(measure_footnote_v2(
                                    fn_obj,
                                    pl.col_index,
                                    col_geom.col(pl.col_index).width_px,
                                    &sec_def,
                                    &mut temp_nc,
                                    doc_info,
                                    &ts_ctx,
                                ));
                            }
                        }
                    }
                    if !tentative_fns.is_empty() {
                        let fn_h =
                            compute_notes_area_height(&tentative_fns, &sec_def.footnote_shape);
                        eff_bottom = (content_y1 - fn_h).max(content_y0 + 40.0);
                        res = layout_column_band(&col_geom, slice, content_y0, eff_bottom);
                    }

                    for pl in &res.placements {
                        let prep = &prepared[pl.item_index];
                        if prep.has_dynamic_fields {
                            page_has_dyn = true;
                        }
                        for &(fseq, ref fval) in &prep.resolved_fields {
                            curr_xref
                                .resolved_fields
                                .insert((s_idx, prep.para_idx, fseq), fval.clone());
                        }
                        let span = col_geom.col(pl.col_index);
                        let ts = if (span.x_px - base_col_geom.col(0).x_px).abs() > 0.5
                            || (span.width_px - base_col_w).abs() > 0.5
                        {
                            typeset_paragraph(
                                &prep.effective_para,
                                &ts_ctx,
                                &[(span.x_px, span.width_px)],
                            )
                        } else {
                            prep.typeset.clone()
                        };
                        emit_prepared_lines(
                            &ts,
                            &prep.line_heights,
                            &prep.line_baseline_offsets,
                            0..ts.lines.len(),
                            s_idx,
                            prep.para_idx,
                            cur_page_idx,
                            pl.y_px + prep.space_before_px,
                            span.x_px,
                            doc_info,
                            sec_def.line_number_shape,
                            prep.suppress_line_numbers,
                            &prep.markup_spans,
                            prep.has_tracked_changes && tc_view_mode == TrackChangeViewMode::Markup,
                            prep.primary_bar_color,
                            &mut line_num_state,
                            &mut page,
                            &mut paint_doc.text_sources,
                        );
                        for fn_obj in &prep.footnotes {
                            let m = measure_footnote_v2(
                                fn_obj,
                                pl.col_index,
                                span.width_px,
                                &sec_def,
                                &mut note_counters,
                                doc_info,
                                &ts_ctx,
                            );
                            if fn_obj.is_endnote {
                                endnote_collector.push(m);
                            } else {
                                page_fns.push(m);
                            }
                        }
                        if prep.is_outline_heading {
                            curr_toc.push(TocEntry {
                                level: prep.outline_level,
                                title: prep.heading_title.clone(),
                                section_index: s_idx,
                                para_index: prep.para_idx,
                                page_index: cur_page_idx,
                                page_number: auto_nums.page,
                                y_px: pl.y_px,
                                bookmark_name: None,
                            });
                        }
                    }

                    // Emit column separators & footnotes.
                    let sep_cmds = emit_column_separators(
                        &col_geom,
                        &active_col_def.separator_line,
                        res.band_top_y,
                        res.band_bottom_y,
                    );
                    if !sep_cmds.is_empty() {
                        page.tree
                            .push_node(PaintPlane::MasterBackground, LayerNode::leaf(sep_cmds));
                    }
                    let fn_area_h = if !page_fns.is_empty() {
                        let fh = compute_notes_area_height(&page_fns, &sec_def.footnote_shape);
                        let fn_nodes = emit_page_footnotes(
                            &page_fns,
                            &sec_def.footnote_shape,
                            &col_geom,
                            content_y1,
                            false,
                        );
                        for node in fn_nodes {
                            page.tree.push_node(PaintPlane::FlowContent, node);
                        }
                        fh
                    } else {
                        0.0
                    };

                    paint_doc.pages.push(page);
                    page_geometries.push(PageGeometry {
                        page_index: cur_page_idx,
                        section_index: s_idx,
                        page_in_section,
                        page_number: auto_nums.page,
                        width_px: page_w,
                        height_px: page_h,
                        content_rect: RectPx {
                            x: content_x0,
                            y: content_y0,
                            width: content_w,
                            height: content_h,
                        },
                        is_vertical: false,
                        column_count: col_geom.count(),
                        used_height_px: (res.band_bottom_y - content_y0).max(0.0),
                        footnote_area_height_px: fn_area_h,
                        has_dynamic_fields: page_has_dyn,
                    });
                    page_furniture.push(PageFurnitureRecord {
                        section_index: s_idx,
                        page_in_section,
                        page_number: auto_nums.page,
                        page_def: pd,
                        hiding_override: None,
                        page_num_pos: active_page_num_pos.clone(),
                        memos: Vec::new(),
                    });

                    let next_start = res
                        .overflow_start_index
                        .map(|ov| start_i + ov.max(1))
                        .unwrap_or(band_items.len());
                    auto_nums.page += 1;
                    page_in_section += 1;
                    note_counters.on_new_page(&sec_def.footnote_shape);
                    line_num_state.on_new_page(sec_def.line_number_shape);

                    let mut exit_cp = make_checkpoint(
                        cur_page_idx + 1,
                        StructuralCursor::new(s_idx, next_start, 0),
                        0,
                        content_y0,
                        content_y0,
                        col_hash,
                        auto_nums.page,
                        page_in_section,
                        &sec_def,
                        None,
                        active_page_num_pos.as_ref(),
                        &auto_nums,
                        &note_counters,
                        &line_num_state,
                        endnote_collector.len(),
                        0,
                        0,
                        0,
                        compat,
                    );
                    exit_cp.recompute_fingerprint();
                    entry_checkpoints.push(entry_cp);
                    exit_checkpoints.push(exit_cp);

                    start_i = next_start;
                    if start_i >= band_items.len() {
                        break;
                    }
                }
                continue;
            }

            // ── Unified Page-by-Page Flow Loop (Single-Column + Multi-Column Newspaper + MergedColumn Rollback) ──
            let mut after_explicit_page_break = false;
            loop {
                let cur_page_idx = paint_doc.pages.len();
                let col_hash = fingerprint_col_def(&active_col_def);
                let mut col_geom = ColumnGeometry::from_col_def(
                    &active_col_def,
                    content_x0,
                    content_w,
                    cur_page_idx,
                );

                // Record immutable entry checkpoint BEFORE placing any content on `cur_page_idx`.
                let mut entry_cp = make_checkpoint(
                    cur_page_idx,
                    StructuralCursor::new(s_idx, cur_p_idx, cur_line_offset),
                    0,
                    content_y0,
                    content_y0,
                    col_hash,
                    auto_nums.page,
                    page_in_section,
                    &sec_def,
                    None,
                    active_page_num_pos.as_ref(),
                    &auto_nums,
                    &note_counters,
                    &line_num_state,
                    endnote_collector.len(),
                    0,
                    0,
                    hash_carryover(&carryover_fn),
                    compat,
                );
                entry_cp.recompute_fingerprint();

                // Snapshot state at start of page for `MergedColumn` multi-column footnote rollback (Spec §2.2.9).
                let is_merged_multi_col = col_geom.count() > 1
                    && sec_def.footnote_shape.placement == FootnotePlacement::MergedColumn;
                let mut merged_reserved_bottom = content_y1;
                let mut rollback_iter = 0usize;

                let page_start_p_idx = cur_p_idx;
                let page_start_line_offset = cur_line_offset;
                let page_start_note_counters = note_counters.clone();
                let page_start_line_num_state = line_num_state.clone();
                let page_start_auto_nums = auto_nums.clone();
                let page_start_carryover = carryover_fn.clone();
                let page_start_active_col_def = active_col_def.clone();
                let page_start_page_num_pos = active_page_num_pos.clone();
                let page_start_numbering = numbering.clone();
                let page_start_endnote_len = endnote_collector.len();
                let page_start_toc_len = curr_toc.len();
                let page_start_links_len = pending_links.len();

                let page_result: (PaintPage, PageFurnitureRecord, f64, f64, bool, usize);

                'merged_retry: loop {
                    // Restore band start state on retry.
                    cur_p_idx = page_start_p_idx;
                    cur_line_offset = page_start_line_offset;
                    note_counters = page_start_note_counters.clone();
                    line_num_state = page_start_line_num_state.clone();
                    auto_nums = page_start_auto_nums.clone();
                    carryover_fn = page_start_carryover.clone();
                    active_col_def = page_start_active_col_def.clone();
                    active_page_num_pos = page_start_page_num_pos.clone();
                    numbering = page_start_numbering.clone();
                    curr_toc.truncate(page_start_toc_len);
                    pending_links.truncate(page_start_links_len);
                    if endnote_collector.len() > page_start_endnote_len {
                        let kept: Vec<MeasuredNote> = endnote_collector
                            .drain_all()
                            .into_iter()
                            .take(page_start_endnote_len)
                            .collect();
                        for en in kept {
                            endnote_collector.push(en);
                        }
                    }

                    col_geom = ColumnGeometry::from_col_def(
                        &active_col_def,
                        content_x0,
                        content_w,
                        cur_page_idx,
                    );

                    let mut page = PaintPage::new(cur_page_idx, page_w, page_h);
                    let mut furn = PageFurnitureRecord {
                        section_index: s_idx,
                        page_in_section,
                        page_number: auto_nums.page,
                        page_def: pd,
                        hiding_override: None,
                        page_num_pos: active_page_num_pos.clone(),
                        memos: Vec::new(),
                    };

                    let mut cur_col = 0usize;
                    let mut cur_y = content_y0;
                    let mut col_band_top_y = content_y0;
                    let mut col_band_bottom_y = content_y0;
                    let mut col_bottoms = vec![content_y0; col_geom.count()];
                    let mut float_engine = FloatPlacementEngine::new();
                    let mut page_footnotes: Vec<MeasuredNote> = Vec::new();
                    let mut page_starts_with_cont = false;
                    let mut page_has_dynamic = false;
                    let mut placed_any_on_page = false;

                    // Admit any carryover continuation footnote from the previous page.
                    if let Some(co) = carryover_fn.take() {
                        let conv = converge_page_footnotes(
                            &[],
                            content_h,
                            &sec_def.footnote_shape,
                            Some(co),
                        );
                        page_footnotes.extend(conv.placed_notes);
                        carryover_fn = conv.carryover_to_next_page;
                        page_starts_with_cont = conv.starts_with_continuation;
                        if carryover_fn.is_some() {
                            // Carryover filled the whole page — emit immediately!
                            let fn_h =
                                compute_notes_area_height(&page_footnotes, &sec_def.footnote_shape);
                            let fn_nodes = emit_page_footnotes(
                                &page_footnotes,
                                &sec_def.footnote_shape,
                                &col_geom,
                                content_y1,
                                true,
                            );
                            for node in fn_nodes {
                                page.tree.push_node(PaintPlane::FlowContent, node);
                            }
                            page_result =
                                (page, furn, 0.0, fn_h, page_has_dynamic, col_geom.count());
                            break 'merged_retry;
                        }
                    }

                    // Walk paragraphs starting at `(cur_p_idx, cur_line_offset)` until page fills or section ends.
                    while cur_p_idx < sec.paragraphs.len() {
                        let para = &sec.paragraphs[cur_p_idx];
                        let p_ext = lossless.paragraph_exts.get(&(s_idx, cur_p_idx));
                        let prep = &prepared[cur_p_idx];

                        // Re-substitute dynamic fields if page_number changed relative to pre-pass estimate.
                        let active_sub_para: Paragraph = if prep.has_dynamic_fields
                            || para.runs.iter().any(|r| {
                                matches!(
                                    r.control,
                                    Some(InlineControl::Field(ref f)) if f.kind == FieldKind::PageNum
                                )
                            }) {
                            let sub = substitute_paragraph_fields(
                                para,
                                p_ext,
                                auto_nums.page,
                                prev_xref,
                                prev_toc,
                            );
                            if sub.references_dynamic_field {
                                page_has_dynamic = true;
                            }
                            for (fseq, fval) in sub.resolved_fields {
                                curr_xref
                                    .resolved_fields
                                    .insert((s_idx, cur_p_idx, fseq), fval);
                            }
                            filter_paragraph_runs_for_track_changes(
                                &sub.paragraph,
                                p_ext,
                                doc_info_ext,
                                tc_view_mode,
                            )
                            .paragraph
                        } else {
                            prep.effective_para.clone()
                        };

                        if prep.has_dynamic_fields {
                            page_has_dynamic = true;
                        }

                        // Compute effective bottom accounting for footnotes on this page/column.
                        let existing_fn_h = if is_merged_multi_col {
                            compute_notes_area_height(&page_footnotes, &sec_def.footnote_shape)
                        } else if sec_def.footnote_shape.placement == FootnotePlacement::EachColumn
                        {
                            let col_fns: Vec<MeasuredNote> = page_footnotes
                                .iter()
                                .filter(|n| n.source_col == cur_col)
                                .cloned()
                                .collect();
                            compute_notes_area_height(&col_fns, &sec_def.footnote_shape)
                        } else {
                            compute_notes_area_height(&page_footnotes, &sec_def.footnote_shape)
                        };
                        let col_eff_bottom = (content_y1 - existing_fn_h)
                            .min(merged_reserved_bottom)
                            .max(content_y0 + 24.0);
                        let is_at_col_top = (cur_y - col_band_top_y).abs() <= 0.5;
                        let avail_h = (col_eff_bottom - cur_y).max(0.0);
                        let full_col_h = (col_eff_bottom - col_band_top_y).max(24.0);

                        // Snapshot note counters so we can restore cleanly if this paragraph is pushed to next column/page.
                        let pre_para_note_counters = note_counters.clone();
                        // Measure paragraph's footnotes (if any) before deciding placement.
                        let mut para_measured_fns: Vec<MeasuredNote> = Vec::new();
                        let mut para_measured_ens: Vec<MeasuredNote> = Vec::new();
                        if cur_line_offset == 0 && !prep.footnotes.is_empty() {
                            let span = col_geom.col(cur_col);
                            for fn_obj in &prep.footnotes {
                                let m = measure_footnote_v2(
                                    fn_obj,
                                    cur_col,
                                    span.width_px,
                                    &sec_def,
                                    &mut note_counters,
                                    doc_info,
                                    &ts_ctx,
                                );
                                if fn_obj.is_endnote {
                                    para_measured_ens.push(m);
                                } else {
                                    para_measured_fns.push(m);
                                }
                            }
                        }

                        // Check lookahead decision (widow_orphan, keep_lines_together, keep_with_next, page_break_before).
                        let remaining_line_heights = if cur_line_offset < prep.line_heights.len() {
                            &prep.line_heights[cur_line_offset..]
                        } else {
                            &[]
                        };
                        let eff_sb = if cur_line_offset == 0 {
                            effective_space_before_px(
                                prep.space_before_px,
                                is_at_col_top,
                                after_explicit_page_break,
                                compat,
                            )
                        } else {
                            0.0
                        };

                        let (decision, chain_eval) = if opts.enable_lookahead {
                            if cur_line_offset == 0 {
                                decide_block_placement(
                                    &candidates,
                                    cur_p_idx,
                                    avail_h,
                                    full_col_h,
                                    is_at_col_top,
                                    compat.adjust_para_spacing_at_top_of_page()
                                        && !after_explicit_page_break,
                                )
                            } else {
                                // Continuation slice of an already-started paragraph
                                let d =
                                    crate::renderer::layout_v2::lookahead::solve_paragraph_split(
                                        remaining_line_heights,
                                        0.0,
                                        prep.space_after_px,
                                        avail_h,
                                        full_col_h,
                                        is_at_col_top,
                                        prep.widow_orphan,
                                        false,
                                    );
                                (d, None)
                            }
                        } else {
                            // Simple non-lookahead check
                            let mut h = eff_sb
                                + remaining_line_heights.iter().sum::<f64>()
                                + prep.space_after_px;
                            if h <= 0.0 && prep.has_text {
                                h = 14.0;
                            }
                            if (prep.page_break_before && !is_at_col_top && cur_line_offset == 0)
                                || (h > avail_h + 0.5 && !is_at_col_top)
                            {
                                (
                                    SplitDecision::BreakBefore {
                                        reason:
                                            crate::renderer::layout_v2::lookahead::BreakReason::InsufficientHeight,
                                        force_page_break: prep.page_break_before,
                                    },
                                    None,
                                )
                            } else {
                                (SplitDecision::FitAll, None)
                            }
                        };

                        if let Some(ev) = chain_eval
                            && ev.relaxed_oversized
                        {
                            diagnostics.push(LayoutDiagnostic {
                                code: LayoutDiagnosticCode::KeepChainRelaxed,
                                section_index: s_idx,
                                para_index: Some(cur_p_idx),
                                page_index: Some(cur_page_idx),
                                message: format!(
                                    "Relaxed oversized keep_with_next chain (len={}, h={:.1}px)",
                                    ev.chain_len, ev.chain_min_height_px
                                ),
                            });
                        }

                        // Handle BreakBefore decision (advance column or finish page).
                        if let SplitDecision::BreakBefore {
                            force_page_break,
                            reason,
                        } = decision
                        {
                            note_counters = pre_para_note_counters;
                            let is_explicit_pb = matches!(
                                reason,
                                crate::renderer::layout_v2::lookahead::BreakReason::ExplicitPageBreak
                            );
                            if !force_page_break && cur_col + 1 < col_geom.count() {
                                col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                                cur_col += 1;
                                cur_y = col_band_top_y;
                                after_explicit_page_break = false;
                                continue;
                            } else {
                                after_explicit_page_break = is_explicit_pb;
                                break;
                            }
                        }

                        // Check footnote budget coupled with this paragraph's lines!
                        let lines_to_place = match decision {
                            SplitDecision::FitAll => remaining_line_heights.len(),
                            SplitDecision::SplitAfterLines(k) => {
                                k.min(remaining_line_heights.len()).max(1)
                            }
                            SplitDecision::BreakBefore { .. } => unreachable!(),
                        };

                        let slice_h: f64 = eff_sb
                            + remaining_line_heights[..lines_to_place].iter().sum::<f64>()
                            + if cur_line_offset + lines_to_place >= prep.line_heights.len() {
                                prep.space_after_px
                            } else {
                                0.0
                            };

                        if !para_measured_fns.is_empty() {
                            let mut cand_notes = page_footnotes.clone();
                            cand_notes.extend(para_measured_fns.clone());
                            let new_fn_h =
                                compute_notes_area_height(&cand_notes, &sec_def.footnote_shape);
                            let new_eff_bottom = (content_y1 - new_fn_h).max(content_y0 + 24.0);

                            // Spec §2.2.9: MergedColumn cross-column rollback check!
                            if is_merged_multi_col
                                && cur_col > 0
                                && col_bottoms[..cur_col]
                                    .iter()
                                    .any(|&cb| cb > new_eff_bottom + 0.5)
                                && rollback_iter < MAX_MERGED_COLUMN_ROLLBACKS
                            {
                                rollback_iter += 1;
                                merged_reserved_bottom = new_eff_bottom;
                                diagnostics.push(LayoutDiagnostic {
                                    code: LayoutDiagnosticCode::MergedColumnRollback,
                                    section_index: s_idx,
                                    para_index: Some(cur_p_idx),
                                    page_index: Some(cur_page_idx),
                                    message: format!(
                                        "MergedColumn rollback #{rollback_iter}: shrinking band bottom to {new_eff_bottom:.1}px"
                                    ),
                                });
                                continue 'merged_retry;
                            }

                            // If adding this paragraph + its footnotes overflows the page and we already placed content:
                            if cur_y + slice_h > new_eff_bottom + 0.5 && placed_any_on_page {
                                note_counters = pre_para_note_counters;
                                if cur_col + 1 < col_geom.count() && !is_merged_multi_col {
                                    col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                                    cur_col += 1;
                                    cur_y = col_band_top_y;
                                    continue;
                                }
                                break;
                            }

                            // On empty page (or compat `do_not_split_footnote` relaxed at top):
                            // run `converge_page_footnotes` so huge footnotes split cleanly across pages!
                            let conv = converge_page_footnotes(
                                &[BodyLineNoteRef {
                                    line_index: cur_p_idx,
                                    height_px: (cur_y - content_y0) + slice_h,
                                    footnotes: para_measured_fns.clone(),
                                }],
                                (content_y1 - content_y0).max(24.0),
                                &sec_def.footnote_shape,
                                None,
                            );
                            if conv.carryover_to_next_page.is_some()
                                && !compat.do_not_split_footnote()
                            {
                                diagnostics.push(LayoutDiagnostic {
                                    code: LayoutDiagnosticCode::FootnoteSplitAcrossPages,
                                    section_index: s_idx,
                                    para_index: Some(cur_p_idx),
                                    page_index: Some(cur_page_idx),
                                    message: "Long footnote split cleanly across page boundary"
                                        .to_string(),
                                });
                                page_footnotes.extend(conv.placed_notes);
                                carryover_fn = conv.carryover_to_next_page;
                            } else {
                                page_footnotes.extend(para_measured_fns);
                            }
                        }

                        for en in para_measured_ens {
                            endnote_collector.push(en);
                        }

                        // ── Process lossless `ParagraphExt.rich_controls` on first slice ──
                        if cur_line_offset == 0
                            && let Some(ext) = p_ext
                        {
                            for rctrl in &ext.rich_controls {
                                match rctrl {
                                    RichInlineControl::PageHiding(flags) => {
                                        let mut merged = furn.hiding_override.unwrap_or_default();
                                        merged.hide_header |= flags.hide_header;
                                        merged.hide_footer |= flags.hide_footer;
                                        merged.hide_master_page |= flags.hide_master_page;
                                        merged.hide_border |= flags.hide_border;
                                        merged.hide_fill |= flags.hide_fill;
                                        merged.hide_page_num |= flags.hide_page_num;
                                        furn.hiding_override = Some(merged);
                                    }
                                    RichInlineControl::PageNumPos(pnp) => {
                                        active_page_num_pos = Some(pnp.clone());
                                        furn.page_num_pos = Some(pnp.clone());
                                    }
                                    RichInlineControl::NewNum(nn) => {
                                        auto_nums.apply_new_num(nn);
                                        match nn.kind {
                                            AutoNumKind::Page => {
                                                furn.page_number = auto_nums.page;
                                            }
                                            AutoNumKind::Footnote => {
                                                note_counters.reset_footnote(nn.number);
                                            }
                                            AutoNumKind::Endnote => {
                                                note_counters.reset_endnote(nn.number);
                                            }
                                            _ => {}
                                        }
                                    }
                                    RichInlineControl::ColumnDef(new_col) => {
                                        let sep_cmds = emit_column_separators(
                                            &col_geom,
                                            &active_col_def.separator_line,
                                            col_band_top_y,
                                            col_band_bottom_y,
                                        );
                                        if !sep_cmds.is_empty() {
                                            page.tree.push_node(
                                                PaintPlane::MasterBackground,
                                                LayerNode::leaf(sep_cmds),
                                            );
                                        }
                                        active_col_def = (**new_col).clone();
                                        col_geom = ColumnGeometry::from_col_def(
                                            &active_col_def,
                                            content_x0,
                                            content_w,
                                            cur_page_idx,
                                        );
                                        col_bottoms = vec![cur_y; col_geom.count()];
                                        cur_col = 0;
                                        cur_y = col_band_bottom_y.max(cur_y);
                                        col_band_top_y = cur_y;
                                        col_band_bottom_y = cur_y;
                                    }
                                    RichInlineControl::Bookmark(bm) if !bm.name.is_empty() => {
                                        let span = col_geom.col(cur_col);
                                        curr_xref.record_bookmark(BookmarkLocation {
                                            name: bm.name.clone(),
                                            page_index: cur_page_idx,
                                            page_number: auto_nums.page,
                                            section_index: s_idx,
                                            para_index: cur_p_idx,
                                            x_px: span.x_px,
                                            y_px: cur_y,
                                        });
                                    }
                                    RichInlineControl::Hyperlink(hl) => {
                                        let span = col_geom.col(cur_col);
                                        let w = (hl.text.chars().count().max(4) as f64 * 8.0)
                                            .min(span.width_px);
                                        pending_links.push(PendingLink {
                                            page_index: cur_page_idx,
                                            rect: RectPx {
                                                x: span.x_px,
                                                y: cur_y,
                                                width: w,
                                                height: 16.0,
                                            },
                                            raw_target: hl.url.clone(),
                                            title: (!hl.text.is_empty()).then(|| hl.text.clone()),
                                        });
                                    }
                                    RichInlineControl::HiddenComment(hc) => {
                                        let span = col_geom.col(cur_col);
                                        if let Some(node) = emit_hidden_comment_indicator(
                                            hc,
                                            span.x_px,
                                            cur_y,
                                            opts.profile,
                                        ) {
                                            page.tree.push_node(PaintPlane::PageForeground, node);
                                        }
                                    }
                                    RichInlineControl::Memo(memo) => {
                                        let span = col_geom.col(cur_col);
                                        furn.memos.push((
                                            (**memo).clone(),
                                            RectPx {
                                                x: span.x_px,
                                                y: cur_y,
                                                width: span.width_px.min(80.0),
                                                height: 16.0,
                                            },
                                        ));
                                    }
                                    RichInlineControl::Ruby(ruby) => {
                                        let span = col_geom.col(cur_col);
                                        let main_fs = 13.33;
                                        let rl = solve_ruby_layout(
                                            ruby,
                                            main_fs,
                                            FontCategory::CjkSerif,
                                            false,
                                        );
                                        let baseline_y = cur_y + rl.visual_ascent_px;
                                        let mut cmds = vec![PaintCommand::DrawText {
                                            x: span.x_px + rl.main_offset_x,
                                            y: baseline_y,
                                            text: ruby.main_text.clone(),
                                            font_family: "'Noto Serif KR', serif".to_string(),
                                            font_resource_id: None,
                                            font_size_px: main_fs,
                                            bold: false,
                                            italic: false,
                                            color: PaintColor::BLACK,
                                            width_px: rl.main_natural_width_px.max(1.0),
                                            ratio_percent: 100,
                                            spacing_percent: 0,
                                            decorations: Box::default(),
                                            source_id: None,
                                            editor_only: false,
                                        }];
                                        for frag in &rl.ruby_fragments {
                                            cmds.push(PaintCommand::DrawText {
                                                x: span.x_px + frag.rel_x,
                                                y: baseline_y + rl.ruby_baseline_offset_y,
                                                text: frag.text.clone(),
                                                font_family: "'Noto Serif KR', serif".to_string(),
                                                font_resource_id: None,
                                                font_size_px: rl.ruby_font_size_px,
                                                bold: false,
                                                italic: false,
                                                color: PaintColor::BLACK,
                                                width_px: frag.width_px.max(1.0),
                                                ratio_percent: 100,
                                                spacing_percent: 0,
                                                decorations: Box::default(),
                                                source_id: None,
                                                editor_only: false,
                                            });
                                        }
                                        page.tree.push_node(
                                            PaintPlane::FlowContent,
                                            LayerNode::leaf(cmds),
                                        );
                                        cur_y += (rl.visual_ascent_px + rl.visual_descent_px)
                                            .max(main_fs * 1.4);
                                        col_band_bottom_y = col_band_bottom_y.max(cur_y);
                                    }
                                    RichInlineControl::CharOverlap(co) => {
                                        let span = col_geom.col(cur_col);
                                        let fs = 14.0;
                                        let layout_co = solve_char_overlap(
                                            co,
                                            span.x_px,
                                            cur_y + fs,
                                            fs,
                                            FontCategory::CjkSerif,
                                            false,
                                        );
                                        let cmds = emit_char_overlap_commands(
                                            &layout_co,
                                            span.x_px,
                                            cur_y + fs,
                                            fs,
                                            "'Noto Serif KR', serif",
                                            false,
                                            false,
                                            PaintColor::BLACK,
                                        );
                                        page.tree.push_node(
                                            PaintPlane::FlowContent,
                                            LayerNode::leaf(cmds),
                                        );
                                        cur_y += layout_co.box_size_px.max(fs * 1.2) + 4.0;
                                        col_band_bottom_y = col_band_bottom_y.max(cur_y);
                                    }
                                    RichInlineControl::Shape(rich_shape) => {
                                        let span = col_geom.col(cur_col);
                                        let anchor_ctx = build_anchor_ctx(
                                            cur_page_idx,
                                            page_w,
                                            page_h,
                                            content_x0,
                                            content_y0,
                                            content_w,
                                            content_h,
                                            span.x_px,
                                            span.width_px,
                                            cur_y,
                                        );
                                        let mut req = FloatPlacementRequest::from_common_attr(
                                            rich_shape.common.instance_id,
                                            &rich_shape.common,
                                            &anchor_ctx,
                                        );
                                        if compat.overlap_both_allow_overlap() {
                                            req.allow_overlap &= rich_shape.common.allow_overlap;
                                        }
                                        let resolved =
                                            float_engine.place_float(req, &anchor_ctx, false);
                                        let mut sctx =
                                            build_shape_ctx(doc_info, &mut paint_doc.resources);
                                        let out = shapes::render_shape(
                                            rich_shape,
                                            resolved.float_box.rect.x,
                                            resolved.float_box.rect.y,
                                            &mut sctx,
                                        );
                                        page.tree
                                            .push_node(resolved.float_box.paint_plane(), out.node);
                                        if rich_shape.common.treat_as_char {
                                            cur_y +=
                                                rich_shape.common.height.to_px().max(16.0) + 4.0;
                                            col_band_bottom_y = col_band_bottom_y.max(cur_y);
                                        }
                                    }
                                    RichInlineControl::Field(rf)
                                        if rf.kind == RichFieldKind::Bookmark =>
                                    {
                                        let span = col_geom.col(cur_col);
                                        let name = if !rf.name.is_empty() {
                                            rf.name.clone()
                                        } else {
                                            rf.text.clone()
                                        };
                                        if !name.is_empty() {
                                            curr_xref.record_bookmark(BookmarkLocation {
                                                name,
                                                page_index: cur_page_idx,
                                                page_number: auto_nums.page,
                                                section_index: s_idx,
                                                para_index: cur_p_idx,
                                                x_px: span.x_px,
                                                y_px: cur_y,
                                            });
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }

                        // Record legacy bookmarks, links, outline TOC entries on first slice.
                        if cur_line_offset == 0 {
                            let ps = doc_info.para_shape(para.para_shape_id);
                            let _ = numbering.prefix_for(&ps, doc_info);
                            if prep.is_outline_heading {
                                curr_toc.push(TocEntry {
                                    level: prep.outline_level,
                                    title: prep.heading_title.clone(),
                                    section_index: s_idx,
                                    para_index: cur_p_idx,
                                    page_index: cur_page_idx,
                                    page_number: auto_nums.page,
                                    y_px: cur_y,
                                    bookmark_name: None,
                                });
                            }
                            let span = col_geom.col(cur_col);
                            for run in &para.runs {
                                if let Some(InlineControl::Field(f)) = &run.control {
                                    if f.kind == FieldKind::Bookmark {
                                        let name = if !f.name.is_empty() {
                                            f.name.clone()
                                        } else {
                                            f.text.clone()
                                        };
                                        if !name.is_empty() {
                                            curr_xref.record_bookmark(BookmarkLocation {
                                                name,
                                                page_index: cur_page_idx,
                                                page_number: auto_nums.page,
                                                section_index: s_idx,
                                                para_index: cur_p_idx,
                                                x_px: span.x_px,
                                                y_px: cur_y,
                                            });
                                        }
                                    } else if f.kind == FieldKind::Hyperlink {
                                        let url = extract_hyperlink_url(&f.command);
                                        if !url.is_empty() {
                                            let w = (f.text.chars().count().max(4) as f64 * 8.0)
                                                .min(span.width_px);
                                            pending_links.push(PendingLink {
                                                page_index: cur_page_idx,
                                                rect: RectPx {
                                                    x: span.x_px,
                                                    y: cur_y,
                                                    width: w,
                                                    height: 16.0,
                                                },
                                                raw_target: url,
                                                title: (!f.text.is_empty()).then(|| f.text.clone()),
                                            });
                                        }
                                    }
                                }
                            }
                        }

                        // ── Emit text lines for slice `cur_line_offset .. cur_line_offset + lines_to_place` ──
                        let draw_span = col_geom.col(cur_col);
                        let has_floats = !float_engine.field().is_empty();
                        let active_ts = if has_floats
                            || (draw_span.x_px - base_col_geom.col(0).x_px).abs() > 0.5
                            || (draw_span.width_px - base_col_w).abs() > 0.5
                            || prep.has_dynamic_fields
                        {
                            let mut lanes = Vec::with_capacity(8);
                            let est_lh = prep.line_heights.first().copied().unwrap_or(18.0);
                            for li in 0..8 {
                                let ly = cur_y + eff_sb + (li as f64) * est_lh;
                                let segs = float_engine.field().available_segments(
                                    ly,
                                    est_lh,
                                    draw_span.x_px,
                                    draw_span.right_px(),
                                );
                                if let Some(&(sx, sr)) = segs
                                    .iter()
                                    .max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0)))
                                {
                                    lanes.push((sx, (sr - sx).max(24.0)));
                                } else {
                                    lanes.push((draw_span.x_px, draw_span.width_px));
                                }
                            }
                            typeset_paragraph(&active_sub_para, &ts_ctx, &lanes)
                        } else {
                            prep.typeset.clone()
                        };

                        let line_end =
                            (cur_line_offset + lines_to_place).min(active_ts.lines.len());
                        if cur_line_offset < line_end {
                            let line_y_start = cur_y + eff_sb;
                            emit_prepared_lines(
                                &active_ts,
                                &prep.line_heights,
                                &prep.line_baseline_offsets,
                                cur_line_offset..line_end,
                                s_idx,
                                cur_p_idx,
                                cur_page_idx,
                                line_y_start,
                                draw_span.x_px,
                                doc_info,
                                sec_def.line_number_shape,
                                prep.suppress_line_numbers,
                                &prep.markup_spans,
                                prep.has_tracked_changes
                                    && tc_view_mode == TrackChangeViewMode::Markup,
                                prep.primary_bar_color,
                                &mut line_num_state,
                                &mut page,
                                &mut paint_doc.text_sources,
                            );
                            cur_y += slice_h;
                            placed_any_on_page = true;
                            after_explicit_page_break = false;
                            col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                            col_band_bottom_y = col_band_bottom_y.max(cur_y);
                        } else if prep.line_heights.is_empty()
                            && para.tables().next().is_none()
                            && !(compat.do_not_adjust_empty_anchor_line()
                                && para.runs.iter().any(|r| {
                                    matches!(
                                        r.control,
                                        Some(InlineControl::Picture(_) | InlineControl::Shape(_))
                                    )
                                }))
                        {
                            // Empty paragraph blank line advance.
                            let blank_h = 14.0;
                            cur_y += eff_sb + blank_h + prep.space_after_px;
                            placed_any_on_page = true;
                            after_explicit_page_break = false;
                            col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                            col_band_bottom_y = col_band_bottom_y.max(cur_y);
                        }

                        // If only a partial slice of lines was placed, advance column or finish page!
                        if line_end < prep.line_heights.len() {
                            cur_line_offset = line_end;
                            if cur_col + 1 < col_geom.count() {
                                col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                                cur_col += 1;
                                cur_y = col_band_top_y;
                                continue;
                            } else {
                                break;
                            }
                        }

                        // ── Emit embedded inline objects on paragraph completion ──
                        for run in &para.runs {
                            let Some(ref ctrl) = run.control else {
                                continue;
                            };
                            match ctrl {
                                InlineControl::Equation(eq) => {
                                    let fs = eq.base_size.to_px().clamp(8.0, 96.0);
                                    let (eq_box, eq_node) = equation::layout_equation_to_layer(
                                        &eq.script,
                                        draw_span.x_px,
                                        cur_y,
                                        fs,
                                        eq.color,
                                    );
                                    page.tree.push_node(PaintPlane::FlowContent, eq_node);
                                    cur_y += eq_box.height.max(12.0) + 4.0;
                                    placed_any_on_page = true;
                                    col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                                    col_band_bottom_y = col_band_bottom_y.max(cur_y);
                                }
                                InlineControl::Chart(chart) => {
                                    let w = chart.width.to_px().min(draw_span.width_px).max(120.0);
                                    let h = chart.height.to_px().max(80.0);
                                    let model =
                                        ExtendedChart::from_chart_object(chart).to_chart_model();
                                    let ops = ooxml_chart::render_chart_to_paint_commands(
                                        &model,
                                        draw_span.x_px,
                                        cur_y,
                                        w,
                                        h,
                                    );
                                    let cmds = paint_ops_to_commands(&ops);
                                    page.tree.push_node(
                                        PaintPlane::FlowContent,
                                        LayerNode::semantic_group(
                                            SemanticRole::Chart,
                                            vec![LayerNode::leaf(cmds)],
                                        ),
                                    );
                                    cur_y += h + 6.0;
                                    placed_any_on_page = true;
                                    col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                                    col_band_bottom_y = col_band_bottom_y.max(cur_y);
                                }
                                InlineControl::Picture(pic) => {
                                    let raw_w = pic.width.to_px().max(24.0);
                                    let raw_h = pic.height.to_px().max(24.0);
                                    let (w, h) = if raw_w > draw_span.width_px {
                                        let sc = draw_span.width_px / raw_w;
                                        (draw_span.width_px, (raw_h * sc).max(16.0))
                                    } else {
                                        (raw_w, raw_h)
                                    };
                                    let payload = doc_info
                                        .bin_data
                                        .iter()
                                        .find(|b| b.id == pic.bin_item_id)
                                        .map(|b| b.data.as_slice());

                                    let (px, py, plane) = if pic.treat_as_char {
                                        (draw_span.x_px, cur_y, PaintPlane::FlowContent)
                                    } else {
                                        let anchor_ctx = build_anchor_ctx(
                                            cur_page_idx,
                                            page_w,
                                            page_h,
                                            content_x0,
                                            content_y0,
                                            content_w,
                                            content_h,
                                            draw_span.x_px,
                                            draw_span.width_px,
                                            cur_y,
                                        );
                                        let req = FloatPlacementRequest {
                                            id: u32::from(pic.bin_item_id),
                                            width: w,
                                            height: h,
                                            horz_rel_to: HorzRelTo::Column,
                                            vert_rel_to: VertRelTo::Para,
                                            horz_align: HorzObjAlign::Left,
                                            vert_align: VertObjAlign::Top,
                                            horz_offset: 0.0,
                                            vert_offset: 0.0,
                                            wrap_mode: FloatWrapMode::from(pic.wrap_mode),
                                            text_flow: TextFlowSide::BothSides,
                                            out_margin: FloatMargins::uniform(4.0),
                                            allow_overlap: false,
                                            flow_with_text: true,
                                            clamp_to_bounds: true,
                                            z_order: 0,
                                            local_contour: None,
                                            caption: None,
                                        };
                                        let res = float_engine.place_float(req, &anchor_ctx, false);
                                        (
                                            res.float_box.rect.x,
                                            res.float_box.rect.y,
                                            res.float_box.paint_plane(),
                                        )
                                    };
                                    let rich_pic = RichPictureObject {
                                        bin_data_id: pic.bin_item_id,
                                        ..RichPictureObject::default()
                                    };
                                    let (node, _) = render_picture(
                                        &rich_pic,
                                        RectPx {
                                            x: px,
                                            y: py,
                                            width: w,
                                            height: h,
                                        },
                                        false,
                                        false,
                                        0.0,
                                        payload,
                                        Some(&mut paint_doc.resources),
                                    );
                                    page.tree.push_node(plane, node);
                                    if pic.treat_as_char
                                        || pic.wrap_mode == TextWrapMode::TopAndBottom
                                    {
                                        cur_y = (py + h + 4.0).max(cur_y);
                                        col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                                        col_band_bottom_y = col_band_bottom_y.max(cur_y);
                                    }
                                    placed_any_on_page = true;
                                }
                                InlineControl::Emf(emf_obj) => {
                                    let w = emf_obj.width.to_px().min(draw_span.width_px).max(40.0);
                                    let h = emf_obj.height.to_px().max(30.0);
                                    if let Some(item) = doc_info
                                        .bin_data
                                        .iter()
                                        .find(|b| b.id == emf_obj.bin_item_id)
                                        && let Ok(scene) = emf::parse_metafile_to_scene(
                                            &item.data,
                                            draw_span.x_px,
                                            cur_y,
                                            w,
                                            h,
                                        )
                                    {
                                        let cmds = paint_ops_to_commands(&scene.into_paint_ops());
                                        page.tree.push_node(
                                            PaintPlane::FlowContent,
                                            LayerNode::Clip {
                                                shape: ClipShape::Rect(RectPx {
                                                    x: draw_span.x_px,
                                                    y: cur_y,
                                                    width: w,
                                                    height: h,
                                                }),
                                                child: Box::new(LayerNode::semantic_group(
                                                    SemanticRole::Shape,
                                                    vec![LayerNode::leaf(cmds)],
                                                )),
                                            },
                                        );
                                    }
                                    cur_y += h + 6.0;
                                    placed_any_on_page = true;
                                    col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                                    col_band_bottom_y = col_band_bottom_y.max(cur_y);
                                }
                                InlineControl::Shape(sh) => {
                                    let w = sh.width.to_px().min(draw_span.width_px).max(20.0);
                                    let h = sh.height.to_px().max(16.0);
                                    let anchor_ctx = build_anchor_ctx(
                                        cur_page_idx,
                                        page_w,
                                        page_h,
                                        content_x0,
                                        content_y0,
                                        content_w,
                                        content_h,
                                        draw_span.x_px,
                                        draw_span.width_px,
                                        cur_y,
                                    );
                                    let req = FloatPlacementRequest {
                                        id: cur_p_idx as u32,
                                        width: w,
                                        height: h,
                                        horz_rel_to: HorzRelTo::Column,
                                        vert_rel_to: VertRelTo::Para,
                                        horz_align: HorzObjAlign::Left,
                                        vert_align: VertObjAlign::Top,
                                        horz_offset: sh.x_offset.to_px(),
                                        vert_offset: sh.y_offset.to_px(),
                                        wrap_mode: FloatWrapMode::from(sh.wrap_mode),
                                        text_flow: TextFlowSide::BothSides,
                                        out_margin: FloatMargins::uniform(4.0),
                                        allow_overlap: false,
                                        flow_with_text: true,
                                        clamp_to_bounds: true,
                                        z_order: 0,
                                        local_contour: None,
                                        caption: None,
                                    };
                                    let res = float_engine.place_float(req, &anchor_ctx, false);
                                    let r = res.float_box.rect;
                                    let mut cmds = Vec::new();
                                    let sw = sh.stroke_width.to_px().clamp(0.75, 4.0);
                                    match sh.kind {
                                        crate::model::ShapeKind::Ellipse
                                        | crate::model::ShapeKind::Arc => {
                                            cmds.push(PaintCommand::DrawEllipse {
                                                cx: r.x + r.width * 0.5,
                                                cy: r.y + r.height * 0.5,
                                                rx: r.width * 0.5,
                                                ry: r.height * 0.5,
                                                fill: sh.fill_color.map(|c| {
                                                    PaintBrush::Solid(PaintColor::from(c))
                                                }),
                                                stroke: Some((
                                                    StrokeStyle::solid(sw),
                                                    PaintColor::from(sh.stroke_color),
                                                )),
                                            });
                                        }
                                        crate::model::ShapeKind::Line => {
                                            cmds.push(PaintCommand::StrokeLine {
                                                x1: r.x,
                                                y1: r.y + r.height * 0.5,
                                                x2: r.x + r.width,
                                                y2: r.y + r.height * 0.5,
                                                stroke: StrokeStyle::solid(sw),
                                                color: PaintColor::from(sh.stroke_color),
                                                border_style: PaintBorderLineStyle::Solid,
                                            });
                                        }
                                        _ => {
                                            if let Some(fc) = sh.fill_color {
                                                cmds.push(PaintCommand::FillRect {
                                                    rect: r,
                                                    brush: PaintBrush::Solid(PaintColor::from(fc)),
                                                });
                                            }
                                            cmds.push(PaintCommand::StrokeRect {
                                                rect: r,
                                                stroke: StrokeStyle::solid(sw),
                                                color: PaintColor::from(sh.stroke_color),
                                            });
                                        }
                                    }
                                    page.tree.push_node(
                                        res.float_box.paint_plane(),
                                        LayerNode::semantic_group(
                                            SemanticRole::Shape,
                                            vec![LayerNode::leaf(cmds)],
                                        ),
                                    );
                                    if sh.treat_as_char
                                        || sh.wrap_mode == TextWrapMode::TopAndBottom
                                    {
                                        cur_y = (r.y + r.height + 4.0).max(cur_y);
                                        col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                                        col_band_bottom_y = col_band_bottom_y.max(cur_y);
                                    }
                                    placed_any_on_page = true;
                                }
                                InlineControl::TextBox(tb) => {
                                    let w = tb.width.to_px().min(draw_span.width_px).max(40.0);
                                    let h = tb.height.to_px().max(28.0);
                                    let rect = RectPx {
                                        x: draw_span.x_px,
                                        y: cur_y,
                                        width: w,
                                        height: h,
                                    };
                                    let rbf = resolve_rich_border_fill(
                                        tb.border_fill_id,
                                        doc_info,
                                        Some(doc_info_ext),
                                    );
                                    let mut box_cmds = Vec::new();
                                    {
                                        let arena_cell =
                                            std::cell::RefCell::new(&mut paint_doc.resources);
                                        emit_fill_brush(
                                            rect,
                                            &rbf.fill,
                                            &|bin_id| {
                                                let mut a = arena_cell.borrow_mut();
                                                resolve_bin_image_asset(bin_id, doc_info, &mut a)
                                            },
                                            &mut box_cmds,
                                        );
                                    }
                                    box_cmds.push(PaintCommand::StrokeRect {
                                        rect,
                                        stroke: StrokeStyle::solid(1.0),
                                        color: PaintColor::BLACK,
                                    });
                                    let mut inner_y = cur_y + 6.0;
                                    let inner_w = (w - 12.0).max(16.0);
                                    let mut inner_cmds = Vec::new();
                                    for cp in &tb.paragraphs {
                                        let cts = typeset_paragraph(
                                            cp,
                                            &ts_ctx,
                                            &[(draw_span.x_px + 6.0, inner_w)],
                                        );
                                        for line in &cts.lines {
                                            inner_cmds.extend(emit_typeset_line_commands(
                                                line, inner_y, doc_info,
                                            ));
                                        }
                                        inner_y += cts.total_height_px.max(14.0);
                                    }
                                    let mut children = vec![LayerNode::leaf(box_cmds)];
                                    if !inner_cmds.is_empty() {
                                        children.push(LayerNode::Clip {
                                            shape: ClipShape::Rect(rect),
                                            child: Box::new(LayerNode::leaf(inner_cmds)),
                                        });
                                    }
                                    page.tree.push_node(
                                        FloatWrapMode::from(tb.wrap_mode).paint_plane(),
                                        LayerNode::semantic_group(SemanticRole::Shape, children),
                                    );
                                    if tb.treat_as_char
                                        || tb.wrap_mode == TextWrapMode::TopAndBottom
                                    {
                                        cur_y = (cur_y + h + 6.0).max(cur_y);
                                        col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                                        col_band_bottom_y = col_band_bottom_y.max(cur_y);
                                    }
                                    placed_any_on_page = true;
                                }
                                InlineControl::Table(tbl) => {
                                    let tbl_h = emit_table_into_page_v2(
                                        tbl,
                                        lossless.rich_tables.get(&tbl.id),
                                        doc_info,
                                        Some(doc_info_ext),
                                        &ts_ctx,
                                        draw_span.x_px,
                                        cur_y,
                                        draw_span.width_px,
                                        (col_eff_bottom - cur_y).max(40.0),
                                        compat,
                                        &mut page,
                                        &mut paint_doc.resources,
                                    );
                                    cur_y += tbl_h + 6.0;
                                    placed_any_on_page = true;
                                    col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_y);
                                    col_band_bottom_y = col_band_bottom_y.max(cur_y);
                                }
                                _ => {}
                            }
                        }

                        // Paragraph fully placed — advance to next paragraph!
                        cur_p_idx += 1;
                        cur_line_offset = 0;
                    }

                    // Finalize column separators & converged footnotes for this page.
                    let sep_cmds = emit_column_separators(
                        &col_geom,
                        &active_col_def.separator_line,
                        col_band_top_y,
                        col_band_bottom_y,
                    );
                    if !sep_cmds.is_empty() {
                        page.tree
                            .push_node(PaintPlane::MasterBackground, LayerNode::leaf(sep_cmds));
                    }
                    let fn_area_h = if !page_footnotes.is_empty() {
                        let fh =
                            compute_notes_area_height(&page_footnotes, &sec_def.footnote_shape);
                        let fn_nodes = emit_page_footnotes(
                            &page_footnotes,
                            &sec_def.footnote_shape,
                            &col_geom,
                            content_y1,
                            page_starts_with_cont,
                        );
                        for node in fn_nodes {
                            page.tree.push_node(PaintPlane::FlowContent, node);
                        }
                        fh
                    } else {
                        0.0
                    };

                    let used_h = (col_band_bottom_y - content_y0).max(0.0);
                    page_result = (
                        page,
                        furn,
                        used_h,
                        fn_area_h,
                        page_has_dynamic,
                        col_geom.count(),
                    );
                    break 'merged_retry;
                }

                let (page, furn, used_h, fn_area_h, page_has_dyn, col_cnt) = page_result;
                paint_doc.pages.push(page);
                page_geometries.push(PageGeometry {
                    page_index: cur_page_idx,
                    section_index: s_idx,
                    page_in_section,
                    page_number: furn.page_number,
                    width_px: page_w,
                    height_px: page_h,
                    content_rect: RectPx {
                        x: content_x0,
                        y: content_y0,
                        width: content_w,
                        height: content_h,
                    },
                    is_vertical: false,
                    column_count: col_cnt,
                    used_height_px: used_h,
                    footnote_area_height_px: fn_area_h,
                    has_dynamic_fields: page_has_dyn,
                });
                page_furniture.push(furn);

                // Prepare exit checkpoint (= next page's entry checkpoint).
                auto_nums.page += 1;
                page_in_section += 1;
                note_counters.on_new_page(&sec_def.footnote_shape);
                line_num_state.on_new_page(sec_def.line_number_shape);

                let next_cursor = if cur_p_idx < sec.paragraphs.len() {
                    StructuralCursor::new(s_idx, cur_p_idx, cur_line_offset)
                } else if s_idx + 1 < doc.sections.len() {
                    StructuralCursor::new(s_idx + 1, 0, 0)
                } else {
                    StructuralCursor::new(s_idx, sec.paragraphs.len(), 0)
                };

                let mut exit_cp = make_checkpoint(
                    cur_page_idx + 1,
                    next_cursor,
                    0,
                    content_y0,
                    content_y0,
                    fingerprint_col_def(&active_col_def),
                    auto_nums.page,
                    if next_cursor.section_idx == s_idx {
                        page_in_section
                    } else {
                        0
                    },
                    &sec_def,
                    None,
                    active_page_num_pos.as_ref(),
                    &auto_nums,
                    &note_counters,
                    &line_num_state,
                    endnote_collector.len(),
                    0,
                    0,
                    hash_carryover(&carryover_fn),
                    compat,
                );
                exit_cp.recompute_fingerprint();

                entry_checkpoints.push(entry_cp);
                exit_checkpoints.push(exit_cp.clone());

                // ── INCREMENTAL EARLY-TERMINATION CHECK ──────────────────────
                if let Some(plan) = resume {
                    let past_dirty = (next_cursor.section_idx, next_cursor.para_idx)
                        > (plan.dirty_section, plan.dirty_para);
                    let next_idx = cur_page_idx + 1;
                    if past_dirty
                        && next_idx < self.cached_pages.len()
                        && let Some(cached_next_entry) = self.cached_entry_checkpoints.get(next_idx)
                        && exit_cp.matches_for_early_termination(cached_next_entry)
                    {
                        // Exact boundary convergence! Reuse ALL remaining cached pages in O(1)!
                        let suffix_len = self.cached_pages.len() - next_idx;
                        paint_doc
                            .pages
                            .extend_from_slice(&self.cached_pages[next_idx..]);
                        page_geometries.extend_from_slice(&self.cached_geometries[next_idx..]);
                        entry_checkpoints
                            .extend_from_slice(&self.cached_entry_checkpoints[next_idx..]);
                        exit_checkpoints
                            .extend_from_slice(&self.cached_exit_checkpoints[next_idx..]);
                        for g in &self.cached_geometries[next_idx..] {
                            let spd = section_defs
                                .get(g.section_index)
                                .map(|sd| sd.page_def.page)
                                .unwrap_or_default();
                            page_furniture.push(PageFurnitureRecord {
                                section_index: g.section_index,
                                page_in_section: g.page_in_section,
                                page_number: g.page_number,
                                page_def: spd,
                                hiding_override: None,
                                page_num_pos: None,
                                memos: Vec::new(),
                            });
                        }
                        // Carry forward bookmarks & TOC entries on reused suffix pages.
                        for (name, loc) in &self.cached_cross_refs.bookmarks {
                            if loc.page_index >= next_idx {
                                curr_xref.bookmarks.insert(name.clone(), loc.clone());
                            }
                        }
                        for entry in &self.cached_toc_entries {
                            if entry.page_index >= next_idx {
                                curr_toc.push(entry.clone());
                            }
                        }
                        pages_reused_suffix = suffix_len;
                        early_terminated = true;
                        converged_at_page_idx = Some(next_idx);
                        break 'sections;
                    }
                }

                if cur_p_idx >= sec.paragraphs.len() && carryover_fn.is_none() {
                    break;
                }
            }

            // Flush EndOfSection endnotes (only if we didn't early-terminate).
            if endnote_collector.should_flush_at_section_end(&sec_def.endnote_shape) {
                let drained = endnote_collector.drain_all();
                let blocks = emit_endnotes_paginated(
                    &drained,
                    &sec_def.endnote_shape,
                    content_x0,
                    content_w,
                    content_y0,
                    content_y0,
                    content_y1,
                );
                for blk in blocks {
                    let pidx = paint_doc.pages.len();
                    let mut p = PaintPage::new(pidx, page_w, page_h);
                    p.tree.push_node(PaintPlane::FlowContent, blk.node);
                    paint_doc.pages.push(p);
                    let mut cp = PageCheckpoint {
                        page_index: pidx,
                        cursor: StructuralCursor::new(s_idx, sec.paragraphs.len(), 0),
                        ..PageCheckpoint::default()
                    };
                    cp.recompute_fingerprint();
                    entry_checkpoints.push(cp.clone());
                    exit_checkpoints.push(cp);
                    page_geometries.push(PageGeometry {
                        page_index: pidx,
                        section_index: s_idx,
                        page_in_section,
                        page_number: auto_nums.page,
                        width_px: page_w,
                        height_px: page_h,
                        content_rect: RectPx {
                            x: content_x0,
                            y: content_y0,
                            width: content_w,
                            height: content_h,
                        },
                        is_vertical: false,
                        column_count: 1,
                        used_height_px: content_h * 0.5,
                        footnote_area_height_px: 0.0,
                        has_dynamic_fields: false,
                    });
                    page_furniture.push(PageFurnitureRecord {
                        section_index: s_idx,
                        page_in_section,
                        page_number: auto_nums.page,
                        page_def: pd,
                        hiding_override: None,
                        page_num_pos: active_page_num_pos.clone(),
                        memos: Vec::new(),
                    });
                    auto_nums.page += 1;
                    page_in_section += 1;
                }
            }

            // Reset intra-section resume offsets for any subsequent sections.
            start_para_idx = 0;
            start_line_idx = 0;
        }

        // Guarantee at least one page exists for empty documents.
        if paint_doc.pages.is_empty() {
            let pd = PageDef::default();
            let pw = pd.effective_width().to_px().max(1.0);
            let ph = pd.effective_height().to_px().max(1.0);
            paint_doc.pages.push(PaintPage::new(0, pw, ph));
            let mut cp = PageCheckpoint::default();
            cp.recompute_fingerprint();
            entry_checkpoints.push(cp.clone());
            exit_checkpoints.push(cp);
            page_geometries.push(PageGeometry {
                page_index: 0,
                section_index: 0,
                page_in_section: 0,
                page_number: 1,
                width_px: pw,
                height_px: ph,
                content_rect: RectPx {
                    x: pd.margins.left.to_px(),
                    y: pd.content_top().to_px(),
                    width: pd.content_width().to_px().max(40.0),
                    height: (pd.content_bottom().to_px() - pd.content_top().to_px()).max(40.0),
                },
                is_vertical: false,
                column_count: 1,
                used_height_px: 0.0,
                footnote_area_height_px: 0.0,
                has_dynamic_fields: false,
            });
            page_furniture.push(PageFurnitureRecord {
                section_index: 0,
                page_in_section: 0,
                page_number: 1,
                page_def: pd,
                hiding_override: None,
                page_num_pos: None,
                memos: Vec::new(),
            });
            if section_defs.is_empty() {
                section_defs.push(SectionDef::default());
            }
        }

        // Flush EndOfDocument endnotes (when not early-terminated).
        if !early_terminated && !endnote_collector.is_empty() {
            let last_s = section_defs.len().saturating_sub(1);
            let last_def = &section_defs[last_s];
            let pd = last_def.page_def.page;
            let pw = pd.effective_width().to_px().max(1.0);
            let ph = pd.effective_height().to_px().max(1.0);
            let cx0 = pd.margins.left.to_px() + pd.gutter.to_px();
            let cy0 = pd.content_top().to_px();
            let cy1 = pd.content_bottom().to_px();
            let cw = pd.content_width().to_px().max(40.0);
            let drained = endnote_collector.drain_all();
            let blocks =
                emit_endnotes_paginated(&drained, &last_def.endnote_shape, cx0, cw, cy0, cy0, cy1);
            for blk in blocks {
                let pidx = paint_doc.pages.len();
                let mut p = PaintPage::new(pidx, pw, ph);
                p.tree.push_node(PaintPlane::FlowContent, blk.node);
                paint_doc.pages.push(p);
                let mut cp = PageCheckpoint {
                    page_index: pidx,
                    cursor: StructuralCursor::new(last_s, usize::MAX, 0),
                    ..PageCheckpoint::default()
                };
                cp.recompute_fingerprint();
                entry_checkpoints.push(cp.clone());
                exit_checkpoints.push(cp);
                page_geometries.push(PageGeometry {
                    page_index: pidx,
                    section_index: last_s,
                    page_in_section: pidx,
                    page_number: auto_nums.page,
                    width_px: pw,
                    height_px: ph,
                    content_rect: RectPx {
                        x: cx0,
                        y: cy0,
                        width: cw,
                        height: (cy1 - cy0).max(40.0),
                    },
                    is_vertical: false,
                    column_count: 1,
                    used_height_px: (cy1 - cy0) * 0.5,
                    footnote_area_height_px: 0.0,
                    has_dynamic_fields: false,
                });
                page_furniture.push(PageFurnitureRecord {
                    section_index: last_s,
                    page_in_section: pidx,
                    page_number: auto_nums.page,
                    page_def: pd,
                    hiding_override: None,
                    page_num_pos: None,
                    memos: Vec::new(),
                });
                auto_nums.page += 1;
            }
        }

        // ── Finalize TotalPage, Bookmarks, Links, and Page Furniture on newly laid-out pages ──
        let total_pages = paint_doc.pages.len();
        curr_xref.total_pages = total_pages.max(1) as u32;

        // Re-index pages cleanly.
        for (idx, p) in paint_doc.pages.iter_mut().enumerate() {
            p.page_index = idx;
            p.tree.page_index = idx;
        }

        // Build validated hierarchical bookmark outline.
        paint_doc.bookmarks = build_bookmark_outline(&curr_toc, &curr_xref.bookmarks, total_pages);

        // Finalize safe links.
        for pl in pending_links {
            if pl.page_index >= total_pages {
                continue;
            }
            let target = if let Some(bm_name) = pl.raw_target.strip_prefix('#') {
                curr_xref
                    .bookmarks
                    .get(bm_name)
                    .map(|loc| LinkTarget::InternalDest {
                        page: loc.page_index.min(total_pages - 1),
                        x: loc.x_px.max(0.0),
                        y: loc.y_px.max(0.0),
                    })
            } else if is_safe_uri_str(&pl.raw_target) {
                Some(LinkTarget::Uri(pl.raw_target))
            } else {
                None
            };
            if let Some(target) = target {
                paint_doc.pages[pl.page_index].links.push(LinkAnnotation {
                    rect: pl.rect,
                    target,
                    title: pl.title,
                });
            }
        }

        // Emit page furniture ONLY on newly laid-out pages (`furniture_start_idx .. furniture_end_idx`).
        let furniture_end_idx = if early_terminated {
            converged_at_page_idx.unwrap_or(total_pages)
        } else {
            total_pages
        };
        for p_idx in furniture_start_idx..furniture_end_idx.min(total_pages) {
            let meta = &page_furniture[p_idx];
            let sec_def = &section_defs[meta.section_index.min(section_defs.len() - 1)];
            let hiding = effective_page_hiding(sec_def, meta.page_in_section, meta.hiding_override);
            let pd = meta.page_def;
            let content_x0 = pd.margins.left.to_px() + pd.gutter.to_px();
            let content_w = pd.content_width().to_px().max(40.0);
            let content_y0 = pd.content_top().to_px();
            let content_y1 = pd.content_bottom().to_px();

            if let Some(border_node) = emit_page_border_fill(
                sec_def,
                p_idx,
                hiding,
                doc_info,
                Some(doc_info_ext),
                &mut paint_doc.resources,
            ) {
                paint_doc.pages[p_idx]
                    .tree
                    .push_node(PaintPlane::MasterBackground, border_node);
            }

            if !hiding.hide_fill
                && let Some(ref wm) = sec_def.watermark
                && let Some((wm_plane, wm_node)) =
                    emit_watermark(wm, &pd, doc_info, &mut paint_doc.resources)
            {
                paint_doc.pages[p_idx].tree.push_node(wm_plane, wm_node);
            }

            let active_masters =
                select_master_pages_for_page(&sec_def.master_pages, p_idx, total_pages, hiding);
            for mp in active_masters {
                let plane = master_page_paint_plane(mp);
                let mut my = content_y0;
                let mut m_cmds = Vec::new();
                for p in &mp.paragraphs {
                    let sub = substitute_paragraph_fields(
                        p,
                        None,
                        meta.page_number,
                        &curr_xref,
                        &curr_toc,
                    );
                    let ts = typeset_paragraph(&sub.paragraph, &ts_ctx, &[(content_x0, content_w)]);
                    for line in &ts.lines {
                        m_cmds.extend(emit_typeset_line_commands(line, my, doc_info));
                    }
                    my += ts.total_height_px.max(14.0);
                }
                if !m_cmds.is_empty() {
                    paint_doc.pages[p_idx].tree.push_node(
                        plane,
                        LayerNode::semantic_group(
                            SemanticRole::Watermark,
                            vec![LayerNode::leaf(m_cmds)],
                        ),
                    );
                }
            }

            if let Some(hdr) = select_header_for_page(&sec_def.headers, p_idx, hiding) {
                let mut hy = pd.margins.top.to_px().max(4.0);
                let mut h_cmds = Vec::new();
                for p in &hdr.paragraphs {
                    let sub = substitute_paragraph_fields(
                        p,
                        None,
                        meta.page_number,
                        &curr_xref,
                        &curr_toc,
                    );
                    if sub.references_dynamic_field {
                        page_geometries[p_idx].has_dynamic_fields = true;
                    }
                    let ts = typeset_paragraph(&sub.paragraph, &ts_ctx, &[(content_x0, content_w)]);
                    for line in &ts.lines {
                        h_cmds.extend(emit_typeset_line_commands(line, hy, doc_info));
                    }
                    hy += ts.total_height_px.max(12.0);
                }
                if !h_cmds.is_empty() {
                    paint_doc.pages[p_idx].tree.push_node(
                        PaintPlane::FlowContent,
                        LayerNode::semantic_group(
                            SemanticRole::Header,
                            vec![LayerNode::leaf(h_cmds)],
                        ),
                    );
                }
            }

            if let Some(ftr) = select_footer_for_page(&sec_def.footers, p_idx, hiding) {
                let mut fy = content_y1 + 6.0;
                let mut f_cmds = Vec::new();
                for p in &ftr.paragraphs {
                    let sub = substitute_paragraph_fields(
                        p,
                        None,
                        meta.page_number,
                        &curr_xref,
                        &curr_toc,
                    );
                    if sub.references_dynamic_field {
                        page_geometries[p_idx].has_dynamic_fields = true;
                    }
                    let ts = typeset_paragraph(&sub.paragraph, &ts_ctx, &[(content_x0, content_w)]);
                    for line in &ts.lines {
                        f_cmds.extend(emit_typeset_line_commands(line, fy, doc_info));
                    }
                    fy += ts.total_height_px.max(12.0);
                }
                if !f_cmds.is_empty() {
                    paint_doc.pages[p_idx].tree.push_node(
                        PaintPlane::FlowContent,
                        LayerNode::semantic_group(
                            SemanticRole::Footer,
                            vec![LayerNode::leaf(f_cmds)],
                        ),
                    );
                }
            }

            if let Some(ref pnp) = meta.page_num_pos
                && let Some(cmd) = emit_page_num_pos(pnp, meta.page_number, p_idx, &pd, hiding)
            {
                paint_doc.pages[p_idx]
                    .tree
                    .push_node(PaintPlane::PageForeground, LayerNode::leaf(vec![cmd]));
            }

            if !meta.memos.is_empty() {
                let inputs: Vec<MemoCalloutInput<'_>> = meta
                    .memos
                    .iter()
                    .map(|(m, rect)| MemoCalloutInput {
                        memo: m,
                        anchor_rect: *rect,
                    })
                    .collect();
                let (_, maybe_node) = layout_and_emit_memo_balloons(
                    &inputs,
                    pd.effective_width().to_px(),
                    content_x0 + content_w,
                    content_y0,
                    Some(doc_info_ext),
                    opts.profile,
                    false,
                );
                if let Some(node) = maybe_node {
                    paint_doc.pages[p_idx]
                        .tree
                        .push_node(PaintPlane::PageForeground, node);
                }
            }
        }

        let incremental_stats = resume.map(|plan| {
            let pages_relayout = total_pages
                .saturating_sub(pages_reused_prefix)
                .saturating_sub(pages_reused_suffix);
            IncrementalRelayoutStats {
                total_pages,
                pages_reused_prefix,
                pages_relayout,
                pages_reused_suffix,
                early_terminated,
                start_page_idx: plan.start_page_idx,
                converged_at_page_idx,
            }
        });

        SinglePassResult {
            paint_document: paint_doc,
            page_geometries,
            entry_checkpoints,
            exit_checkpoints,
            cross_refs: curr_xref,
            toc_entries: curr_toc,
            diagnostics,
            incremental_stats,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_paragraph(
        &mut self,
        para: &Paragraph,
        p_ext: Option<&ParagraphExt>,
        para_idx: usize,
        est_page_number: u32,
        slot_x: f64,
        slot_w: f64,
        line_grid_px: f64,
        doc_info: &DocInfo,
        doc_info_ext: &DocInfoExt,
        ts_ctx: &TypesetContext<'_>,
        opts: &LayoutV2Options,
        tc_view_mode: TrackChangeViewMode,
        compat: CompatFlags,
        style_epoch: u64,
        prev_xref: &CrossRefTable,
        prev_toc: &[TocEntry],
    ) -> PreparedParagraph {
        let ps = doc_info.para_shape(para.para_shape_id);

        // 1. Substitute dynamic fields (`PageNum`, `TotalPage`, `CrossRef`, `TOC`) before shaping.
        let sub = substitute_paragraph_fields(para, p_ext, est_page_number, prev_xref, prev_toc);

        // 2. Filter Print-suppressed unmodified ClickHere fields.
        let profile_filtered = filter_clickhere_for_profile(&sub.paragraph, opts.profile);

        // 3. Pre-shaping TrackChangeViewMode run filtering (`Final` / `Original` / `Markup`).
        let tc_filtered = filter_paragraph_runs_for_track_changes(
            &profile_filtered,
            p_ext,
            doc_info_ext,
            tc_view_mode,
        );

        let effective_para = tc_filtered.paragraph;
        let plain = effective_para.plain_text();
        let has_text = !plain.is_empty()
            || effective_para
                .runs
                .iter()
                .any(|r| matches!(r.control, Some(InlineControl::Tab)));

        // 4. Typeset paragraph via `ParaLayoutCache` (zero redundant shaping on unchanged paragraphs!).
        let lanes = [(slot_x, slot_w)];
        let cache_key = ParaCacheKey {
            content_fingerprint: fingerprint_paragraph(&effective_para, p_ext),
            style_epoch,
            lanes_fingerprint: fingerprint_lanes(&lanes),
        };
        let typeset = if opts.enable_para_cache {
            if let Some(cached) = self.para_cache.get(cache_key) {
                cached.clone()
            } else {
                let ts = typeset_paragraph(&effective_para, ts_ctx, &lanes);
                self.para_cache.insert(cache_key, ts.clone());
                ts
            }
        } else {
            typeset_paragraph(&effective_para, ts_ctx, &lanes)
        };

        // 5. Compute exact 4-mode Hancom line-heights, baselines & `line_grid` snaps per line!
        let mut line_heights = Vec::with_capacity(typeset.lines.len());
        let mut line_baseline_offsets = Vec::with_capacity(typeset.lines.len());
        let cs0 = doc_info.char_shape(
            effective_para
                .runs
                .first()
                .map(|r| r.char_shape_id)
                .unwrap_or(0),
        );
        let default_fs = cs0.base_size.to_px().clamp(6.0, 144.0);

        for line in &typeset.lines {
            let max_fs = line
                .broken
                .clusters
                .iter()
                .map(|c| c.style.effective_size_px)
                .fold(default_fs, f64::max);
            let mut lm = LineMetricsInput::from_font_size(
                max_fs,
                ps.line_spacing_kind,
                ps.line_spacing_value,
            );
            lm.snap_to_grid = ps.snap_to_grid;
            lm.line_grid_pitch_px = line_grid_px;
            lm.container_scope = GridContainerScope::Body;
            let computed = compute_line_metrics(&lm, compat);
            line_heights.push(computed.line_height_px.max(1.0));
            line_baseline_offsets.push(computed.baseline_offset_px);
        }

        // Collect footnotes/endnotes owned by this paragraph.
        let mut footnotes = Vec::new();
        for run in &para.runs {
            if let Some(InlineControl::Footnote(fn_obj)) = &run.control {
                footnotes.push((**fn_obj).clone());
            }
        }

        let is_outline_heading =
            ps.heading_kind == HeadingKind::Outline && !plain.trim().is_empty();
        let page_break_before = para.page_break
            || ps.page_break_before
            || p_ext.is_some_and(|e| (e.column_break_mask & ParagraphExt::BREAK_PAGE) != 0);
        let column_break_before = para.column_break
            || p_ext.is_some_and(|e| (e.column_break_mask & ParagraphExt::BREAK_COLUMN) != 0);

        PreparedParagraph {
            para_idx,
            effective_para,
            typeset,
            line_heights,
            line_baseline_offsets,
            space_before_px: ps.space_before.to_px().max(0.0),
            space_after_px: ps.space_after.to_px().max(0.0),
            widow_orphan: ps.widow_orphan,
            keep_lines_together: ps.keep_lines_together,
            keep_with_next: ps.keep_with_next,
            page_break_before,
            column_break_before,
            suppress_line_numbers: ps.suppress_line_numbers,
            has_dynamic_fields: sub.references_dynamic_field,
            resolved_fields: sub.resolved_fields,
            markup_spans: tc_filtered.markup_spans,
            has_tracked_changes: tc_filtered.has_tracked_changes,
            primary_bar_color: tc_filtered.primary_bar_color,
            has_text,
            footnotes,
            is_outline_heading,
            outline_level: ps.heading_level,
            heading_title: plain.trim().to_string(),
        }
    }
}

// ── Internal Helpers ─────────────────────────────────────────────────────────

fn resolve_effective_compat(lossless: &DocumentLossless, opts: &LayoutV2Options) -> CompatFlags {
    if !opts.enable_compat_flags {
        return CompatFlags::default();
    }
    if let Some(ov) = opts.compat_override {
        return ov;
    }
    CompatFlags::resolve(
        lossless.doc_info_ext.compatible_document.as_ref(),
        lossless.provenance.layout_compatibility,
    )
}

fn compute_style_epoch(doc_info: &DocInfo, compat: CompatFlags) -> u64 {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(&compat.fingerprint().to_le_bytes());
    buf.extend_from_slice(&(doc_info.char_shapes.len() as u32).to_le_bytes());
    buf.extend_from_slice(&(doc_info.para_shapes.len() as u32).to_le_bytes());
    buf.extend_from_slice(&(doc_info.fonts.len() as u32).to_le_bytes());
    if let Ok(pb) = serde_json::to_vec(&doc_info.para_shapes) {
        buf.extend_from_slice(&fnv1a_64(&pb).to_le_bytes());
    }
    if let Ok(cb) = serde_json::to_vec(&doc_info.char_shapes) {
        buf.extend_from_slice(&fnv1a_64(&cb).to_le_bytes());
    }
    fnv1a_64(&buf)
}

fn lossless_from_document_with_masters(doc: &Document) -> DocumentLossless {
    let mut lossless = DocumentLossless::from_document(doc.clone());
    for (idx, sec) in doc.sections.iter().enumerate() {
        if let Some(def) = lossless.section_defs.get_mut(&idx)
            && def.master_pages.is_empty()
            && !sec.master_pages.is_empty()
        {
            def.master_pages = sec
                .master_pages
                .iter()
                .map(|mp| RichMasterPage {
                    apply_to: match mp.target {
                        crate::model::ApplyPageTarget::Both => MasterPageTarget::Both,
                        crate::model::ApplyPageTarget::Even => MasterPageTarget::Even,
                        crate::model::ApplyPageTarget::Odd => MasterPageTarget::Odd,
                    },
                    is_extension: mp.is_extension,
                    overlap: mp.overlap,
                    replace_base: false,
                    master_front: false,
                    text_width: HwpUnit::ZERO,
                    text_height: HwpUnit::ZERO,
                    paragraphs: mp.paragraphs.clone(),
                    raw_list_header: None,
                })
                .collect();
        }
    }
    lossless
}

fn resolve_effective_section_def(
    lossless: &DocumentLossless,
    sec: &Section,
    s_idx: usize,
) -> SectionDef {
    if let Some(def) = lossless.section_defs.get(&s_idx) {
        let mut cloned = def.clone();
        if cloned.text_direction == VerticalTextMode::Horizontal
            && sec.vertical_mode != VerticalTextMode::Horizontal
        {
            cloned.text_direction = sec.vertical_mode;
        }
        return cloned;
    }
    SectionDef {
        page_def: crate::model::RichPageDef {
            page: sec.page_def,
            ..crate::model::RichPageDef::default()
        },
        col_def: ColDef::from(sec.column_def),
        text_direction: sec.vertical_mode,
        headers: sec
            .headers
            .iter()
            .map(crate::model::RichHeaderFooter::from)
            .collect(),
        footers: sec
            .footers
            .iter()
            .map(crate::model::RichHeaderFooter::from)
            .collect(),
        ..SectionDef::default()
    }
}

fn filter_clickhere_for_profile(para: &Paragraph, profile: RenderProfile) -> Paragraph {
    if profile != RenderProfile::Print {
        return para.clone();
    }
    let mut out = para.clone();
    out.runs.retain(|r| {
        !matches!(
            r.control,
            Some(InlineControl::Field(ref f)) if should_suppress_clickhere_field(f, profile)
        )
    });
    out
}

fn hash_carryover(co: &Option<ContinuationNote>) -> u64 {
    match co {
        None => 0,
        Some(c) => serde_json::to_vec(c)
            .map(|b| fnv1a_64(&b))
            .unwrap_or(u64::from(c.number)),
    }
}

#[allow(clippy::too_many_arguments)]
fn make_checkpoint(
    page_index: usize,
    cursor: StructuralCursor,
    col_index: usize,
    cursor_y: f64,
    band_top_y: f64,
    active_col_def_hash: u64,
    page_number: u32,
    page_in_section: usize,
    sec_def: &SectionDef,
    hiding_override: Option<PageHidingFlags>,
    page_num_pos: Option<&PageNumPos>,
    auto_nums: &AutoNumCounters,
    note_counters: &NoteCounterState,
    line_num_state: &LineNumberState,
    endnote_count: usize,
    numbering_state_hash: u64,
    deferred_floats_hash: u64,
    carryover_footnote_hash: u64,
    compat: CompatFlags,
) -> PageCheckpoint {
    let hiding = effective_page_hiding(sec_def, page_in_section, hiding_override);
    let active_header_hash = select_header_for_page(&sec_def.headers, page_index, hiding)
        .and_then(|h| serde_json::to_vec(h).ok())
        .map(|b| fnv1a_64(&b))
        .unwrap_or(0);
    let active_footer_hash = select_footer_for_page(&sec_def.footers, page_index, hiding)
        .and_then(|f| serde_json::to_vec(f).ok())
        .map(|b| fnv1a_64(&b))
        .unwrap_or(0);
    let active_master_page_hash =
        select_master_pages_for_page(&sec_def.master_pages, page_index, page_index + 1, hiding)
            .iter()
            .fold(0u64, |acc, mp| {
                let h = serde_json::to_vec(mp).map(|b| fnv1a_64(&b)).unwrap_or(0);
                acc.rotate_left(7) ^ h
            });
    let page_num_pos_hash = page_num_pos
        .and_then(|p| serde_json::to_vec(p).ok())
        .map(|b| fnv1a_64(&b))
        .unwrap_or(0);

    PageCheckpoint {
        page_index,
        cursor,
        column_state: ColumnCheckpointState {
            col_index,
            cursor_y_q64: quantize_px(cursor_y),
            band_top_y_q64: quantize_px(band_top_y),
            active_col_def_hash,
        },
        furniture: FurnitureCheckpointState {
            page_number,
            page_in_section,
            active_header_hash,
            active_footer_hash,
            active_master_page_hash,
            hiding_bits: FurnitureCheckpointState::pack_hiding_flags(hiding),
            page_num_pos_hash,
        },
        counters: CounterCheckpointState {
            auto_nums: auto_nums.clone(),
            note_counters: note_counters.clone(),
            line_number_state: line_num_state.clone(),
            endnote_count,
            numbering_state_hash,
        },
        deferred_floats_hash,
        carryover_footnote_hash,
        compat_hash: compat.fingerprint(),
        boundary_fingerprint: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_prepared_lines(
    ts: &TypesetParagraph,
    line_heights: &[f64],
    baseline_offsets: &[f64],
    line_range: std::ops::Range<usize>,
    section_index: usize,
    para_index: usize,
    page_index: usize,
    start_y: f64,
    col_x0: f64,
    doc_info: &DocInfo,
    line_number_shape: Option<crate::model::LineNumberShape>,
    suppress_line_numbers: bool,
    markup_spans: &[TrackedMarkupSpan],
    show_markup: bool,
    primary_bar_color: Option<PaintColor>,
    line_num_state: &mut LineNumberState,
    page: &mut PaintPage,
    text_source: &mut TextSourceTable,
) {
    let mut y = start_y;
    let mut para_cmds: Vec<PaintCommand> = Vec::new();
    let mut margin_nodes: Vec<LayerNode> = Vec::new();

    for li in line_range {
        let Some(line) = ts.lines.get(li) else {
            break;
        };
        let lh = line_heights
            .get(li)
            .copied()
            .unwrap_or(line.anchor.line_height_px.max(12.0));
        let bl = baseline_offsets
            .get(li)
            .copied()
            .unwrap_or(line.anchor.baseline_distance_px.max(10.0));
        let line_baseline_y = y + bl;

        // Emit line commands anchored precisely at `(y, bl)`.
        let mut adjusted_line: TypesetLine = line.clone();
        adjusted_line.anchor.vpos_px = 0.0;
        adjusted_line.anchor.line_height_px = lh;
        adjusted_line.anchor.baseline_distance_px = bl;

        let mut line_cmds = emit_typeset_line_commands(&adjusted_line, y, doc_info);

        // Apply Markup styling (author-colored underline/strikethrough + 2px margin change bar).
        if show_markup && !markup_spans.is_empty() {
            let line_start_ch = line.broken.logical_start;
            let line_end_ch = line.broken.logical_end;
            let overlapping = markup_spans
                .iter()
                .find(|sp| sp.char_start < line_end_ch && sp.char_end > line_start_ch);
            if let Some(sp) = overlapping {
                for cmd in &mut line_cmds {
                    if let PaintCommand::DrawText {
                        color, decorations, ..
                    } = cmd
                    {
                        *color = sp.color;
                        if sp.is_delete {
                            decorations.strikeout = Some(StrikeoutSpec {
                                style: StrikeoutStyle::Single,
                                color: Some(sp.color),
                            });
                        } else {
                            decorations.underline = Some(UnderlineSpec {
                                style: UnderlineStyle::Single,
                                position: UnderlinePosition::Bottom,
                                color: Some(sp.color),
                            });
                        }
                    }
                }
                let bar_c = primary_bar_color.unwrap_or(sp.color);
                margin_nodes.push(emit_margin_change_bar(
                    (col_x0 - 8.0).max(2.0),
                    y,
                    y + lh,
                    bar_c,
                ));
            }
        }

        para_cmds.extend(line_cmds);

        // Record `TextSourceTable` glyph boxes for selection / hit-testing.
        for pc in &line.aligned.positions {
            if let Some(cl) = line.broken.clusters.get(pc.cluster_index) {
                text_source.insert_run(
                    LogicalPos::new(section_index, para_index, cl.logical_start),
                    page_index,
                    pc.x.max(0.0),
                    y.max(0.0),
                    pc.advance_px.max(1.0),
                    lh.max(1.0),
                    line_baseline_y.max(0.0),
                    cl.text.clone(),
                );
            }
        }

        // Emit margin line number if enabled on section and not suppressed on paragraph.
        if !suppress_line_numbers
            && let Some(ln) = line_num_state.next_line(line_number_shape)
            && let Some(lshape) = line_number_shape
        {
            let cmd = emit_line_number_command(ln, col_x0, line_baseline_y, lshape);
            margin_nodes.push(LayerNode::leaf(vec![cmd]));
        }

        y += lh;
    }

    if !para_cmds.is_empty() {
        page.tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::semantic_group(SemanticRole::Paragraph, vec![LayerNode::leaf(para_cmds)]),
        );
    }
    for mn in margin_nodes {
        page.tree.push_node(PaintPlane::PageForeground, mn);
    }
}

fn measure_footnote_v2(
    fn_obj: &FootnoteObject,
    source_col: usize,
    width_px: f64,
    sec_def: &SectionDef,
    note_counters: &mut NoteCounterState,
    doc_info: &DocInfo,
    ts_ctx: &TypesetContext<'_>,
) -> MeasuredNote {
    let (num, marker) = if fn_obj.is_endnote {
        note_counters.next_endnote(&sec_def.endnote_shape)
    } else {
        note_counters.next_footnote(&sec_def.footnote_shape)
    };
    let mut lines: Vec<MeasuredNoteLine> = Vec::new();
    let usable_w = width_px.max(60.0);

    for (i, p) in fn_obj.paragraphs.iter().enumerate() {
        let mut p_copy = p.clone();
        if i == 0 {
            let prefix = format!("{marker} ");
            if let Some(first_run) = p_copy.runs.first_mut() {
                first_run.text = format!("{prefix}{}", first_run.text);
            } else {
                p_copy.runs.push(Run::text(0, prefix));
            }
        }
        let ts = typeset_paragraph(&p_copy, ts_ctx, &[(0.0, usable_w)]);
        if ts.lines.is_empty() {
            lines.push(MeasuredNoteLine::simple_text(
                p_copy.plain_text(),
                "'Noto Serif KR', serif",
                9.5,
                PaintColor::BLACK,
                usable_w,
                13.5,
            ));
        } else {
            for tl in &ts.lines {
                let mut adj = tl.clone();
                adj.anchor.vpos_px = 0.0;
                let cmds = emit_typeset_line_commands(&adj, 0.0, doc_info);
                let text: String = tl.broken.clusters.iter().map(|c| c.text.as_str()).collect();
                lines.push(MeasuredNoteLine {
                    height_px: tl.anchor.line_height_px.max(12.0),
                    text,
                    commands: cmds,
                });
            }
        }
    }

    if lines.is_empty() {
        lines.push(MeasuredNoteLine::simple_text(
            marker.clone(),
            "'Noto Serif KR', serif",
            9.5,
            PaintColor::BLACK,
            usable_w,
            13.5,
        ));
    }

    MeasuredNote {
        number: num,
        marker,
        is_endnote: fn_obj.is_endnote,
        source_col,
        lines,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_table_into_page_v2(
    table: &Table,
    rich_table: Option<&RichTable>,
    doc_info: &DocInfo,
    doc_info_ext: Option<&DocInfoExt>,
    ts_ctx: &TypesetContext<'_>,
    origin_x: f64,
    origin_y: f64,
    container_width: f64,
    available_height: f64,
    compat: CompatFlags,
    page: &mut PaintPage,
    arena: &mut ResourceArena,
) -> f64 {
    let flat_rich_cells: Vec<&crate::model::TableCell> = rich_table
        .map(|rt| {
            rt.rows
                .iter()
                .flat_map(|row| row.iter().map(|rc| &rc.cell))
                .collect()
        })
        .unwrap_or_default();
    let flat_legacy_cells: Vec<&crate::model::TableCell> =
        table.rows.iter().flat_map(|row| row.cells.iter()).collect();

    let positioned_res: Result<PositionedTable, _> = if let Some(rt) = rich_table {
        let col_count = rt.col_count.max(1) as usize;
        let constraints = vec![ColumnWidthConstraint::default(); col_count];
        let mut metrics = Vec::with_capacity(flat_rich_cells.len());
        for cell in &flat_rich_cells {
            let cw = cell.width.to_px().clamp(24.0, container_width);
            let mut content_h = 0.0f64;
            for p in &cell.paragraphs {
                let ts = typeset_paragraph(p, ts_ctx, &[(0.0, (cw - 8.0).max(16.0))]);
                content_h += ts.total_height_px.max(14.0);
            }
            let (mt, mb) = clamp_table_cell_margins(
                cell.margin.top.to_px(),
                cell.margin.bottom.to_px(),
                content_h.max(cell.height.to_px()),
                compat,
            );
            metrics.push(CellContentMetrics {
                content_height: content_h + mt + mb,
            });
        }
        layout_rich_table(
            rt,
            0,
            &constraints,
            &metrics,
            container_width,
            ColumnSizingMode::Auto,
            RowHeightDistribution::LastSpannedRow,
        )
    } else {
        let col_count = table.col_count.max(1) as usize;
        let constraints = vec![ColumnWidthConstraint::default(); col_count];
        let mut metrics = Vec::with_capacity(flat_legacy_cells.len());
        for cell in &flat_legacy_cells {
            let cw = cell.width.to_px().clamp(24.0, container_width);
            let mut content_h = 0.0f64;
            for p in &cell.paragraphs {
                let ts = typeset_paragraph(p, ts_ctx, &[(0.0, (cw - 8.0).max(16.0))]);
                content_h += ts.total_height_px.max(14.0);
            }
            let (mt, mb) = clamp_table_cell_margins(
                cell.margin.top.to_px(),
                cell.margin.bottom.to_px(),
                content_h.max(cell.height.to_px()),
                compat,
            );
            metrics.push(CellContentMetrics {
                content_height: content_h + mt + mb,
            });
        }
        layout_table(
            table,
            0,
            &constraints,
            &metrics,
            container_width,
            ColumnSizingMode::Auto,
            RowHeightDistribution::LastSpannedRow,
        )
    };

    let Ok(positioned) = positioned_res else {
        return 24.0;
    };

    // Invoke `split_table_across_pages` cleanly to respect `TablePageBreak` / `CellBreakMode`.
    let break_mode = match table.page_break {
        TablePageBreak::None => CellBreakMode::None,
        TablePageBreak::Table => CellBreakMode::RowBreak,
        TablePageBreak::Cell => CellBreakMode::CellBreak,
    };
    let split_cfg = SplitConfig {
        break_mode,
        repeat_header: table.repeat_header,
        first_page_available_height: available_height.max(40.0),
        continuation_page_height: available_height.max(40.0),
        row_break_split_straddling_spans: true,
        close_split_borders: true,
        max_header_page_ratio: 0.5,
    };
    let cell_lines: Vec<CellLineSlice> =
        vec![CellLineSlice::default(); positioned.grid.cells.len()];
    let _split = split_table_across_pages(&positioned, &cell_lines, &split_cfg);

    let table_rbf = resolve_rich_border_fill(table.border_fill_id, doc_info, doc_info_ext);
    let arena_cell = std::cell::RefCell::new(arena);
    let mut cmds = paint_positioned_table(
        &positioned,
        origin_x,
        origin_y,
        |bf_id| resolve_rich_border_fill(bf_id, doc_info, doc_info_ext),
        Some(&table_rbf),
        |bin_id| {
            let mut a = arena_cell.borrow_mut();
            resolve_bin_image_asset(bin_id, doc_info, &mut a)
        },
    );

    // Emit cell text inside each positioned cell box.
    for (ci, entry) in positioned.grid.cells.iter().enumerate() {
        let Some(rect) = positioned.cell_rects.get(ci) else {
            continue;
        };
        let cell_paras: &[Paragraph] = if rich_table.is_some() {
            flat_rich_cells
                .get(entry.cell_index)
                .map(|c| c.paragraphs.as_slice())
                .unwrap_or(&[])
        } else {
            flat_legacy_cells
                .get(entry.cell_index)
                .map(|c| c.paragraphs.as_slice())
                .unwrap_or(&[])
        };
        let pad_l = entry.padding.left.max(2.0);
        let pad_t = entry.padding.top.max(2.0);
        let inner_w = (rect.width - entry.padding.left - entry.padding.right).max(12.0);
        let mut cy = origin_y + rect.y + pad_t;
        for p in cell_paras {
            let ts = typeset_paragraph(p, ts_ctx, &[(origin_x + rect.x + pad_l, inner_w)]);
            for line in &ts.lines {
                cmds.extend(emit_typeset_line_commands(line, cy, doc_info));
            }
            cy += ts.total_height_px.max(12.0);
        }
    }

    page.tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::semantic_group(SemanticRole::Table, vec![LayerNode::leaf(cmds)]),
    );
    positioned.total_height.max(16.0)
}

#[allow(clippy::too_many_arguments)]
fn build_anchor_ctx(
    page_index: usize,
    page_w: f64,
    page_h: f64,
    content_x0: f64,
    content_y0: f64,
    content_w: f64,
    content_h: f64,
    col_x: f64,
    col_w: f64,
    cur_y: f64,
) -> AnchorContext {
    AnchorContext {
        paper_rect: RectPx {
            x: 0.0,
            y: 0.0,
            width: page_w,
            height: page_h,
        },
        page_rect: RectPx {
            x: content_x0,
            y: content_y0,
            width: content_w,
            height: content_h,
        },
        column_rect: RectPx {
            x: col_x,
            y: content_y0,
            width: col_w,
            height: content_h,
        },
        para_rect: RectPx {
            x: col_x,
            y: cur_y,
            width: col_w,
            height: 18.0,
        },
        char_rect: RectPx {
            x: col_x,
            y: cur_y,
            width: 10.0,
            height: 18.0,
        },
        is_even_page: (page_index + 1).is_multiple_of(2),
    }
}

fn build_shape_ctx<'a>(doc_info: &DocInfo, arena: &'a mut ResourceArena) -> ShapeRenderContext<'a> {
    let mut ctx = ShapeRenderContext::with_arena(arena);
    for item in &doc_info.bin_data {
        ctx.insert_bin_data(item.id, item.data.clone());
    }
    ctx
}

fn extract_hyperlink_url(command: &str) -> String {
    let trimmed = command.trim();
    if let Some(semi) = trimmed.find(';') {
        trimmed[..semi].trim().to_string()
    } else {
        trimmed.to_string()
    }
}
