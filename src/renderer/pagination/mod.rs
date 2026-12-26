//! Deep Pagination & Page Furniture Engine (Wave 7B — Spec §4).
//!
//! Modular architecture:
//! - [`columns`]: `ColDef` multi-column flow (`Newspaper`, `BalancedNewspaper`, `Parallel`),
//!   unequal / 32768-proportional widths, `LeftToRight`/`RightToLeft`/`Mirror` directions,
//!   explicit column breaks, and 18-style column separator rules.
//! - [`notes`]: Dynamic footnote budget convergence (fixed-point iteration), long-footnote
//!   continuation splits with continuation rules, `EachColumn`/`MergedColumn`/`RightMostColumn`,
//!   `EndOfSection`/`EndOfDocument` endnotes, and `Continue`/`RestartSection`/`RestartPage`.
//! - [`furniture`]: `Both`/`Even`/`Odd` header & footer resolution, `PageHidingFlags`,
//!   `RichMasterPage` (`MasterBackground` vs `master_front` `PageForeground`), `PageBorderFill`,
//!   `WatermarkSpec`, `LineNumberShape`, and `AutoNum`/`NewNum`/`PageNumPos`.
//! - [`track_changes`]: `TrackChangeViewMode` (`Final`, `Original`, `Markup`), author-colored
//!   insert/delete rendering + margin change bars, margin memo callout balloons with dashed
//!   leader lines, and Screen-vs-Print suppression of hidden comments & ClickHere placeholders.

pub mod columns;
pub mod furniture;
pub mod notes;
pub mod track_changes;

#[cfg(test)]
mod tests;

pub use columns::{
    ColumnBandItem, ColumnBandResult, ColumnGeometry, ColumnPlacement, ColumnSpan,
    emit_column_separators, emit_column_separators_v1, layout_balanced_newspaper_columns,
    layout_column_band, layout_newspaper_columns, layout_parallel_columns,
};
pub use furniture::{
    AutoNumCounters, LineNumberState, compute_page_border_and_fill_rects, effective_page_hiding,
    emit_line_number_command, emit_page_border_fill, emit_page_num_pos, emit_watermark,
    master_page_paint_plane, resolve_bin_image_asset, resolve_rich_border_fill,
    select_footer_for_page, select_header_for_page, select_master_pages_for_page,
};
pub use notes::{
    BodyLineNoteRef, ContinuationNote, EndnoteCollector, EndnotePageBlock, FootnotePageConvergence,
    MeasuredNote, MeasuredNoteLine, NoteCounterState, compute_notes_area_height,
    converge_page_footnotes, emit_endnotes_paginated, emit_note_separator, emit_page_footnotes,
    footnote_separator_overhead_px,
};
pub use track_changes::{
    MemoCalloutCard, MemoCalloutInput, TRACK_CHANGE_ALL_MARKUP, TrackedSegmentKind,
    TrackedTextSegment, emit_hidden_comment_indicator, emit_margin_change_bar,
    emit_tracked_line_commands, layout_and_emit_memo_balloons, resolve_author_color,
    resolve_memo_shape, resolve_track_change_segments, should_suppress_clickhere_field,
    should_suppress_rich_clickhere,
};

use crate::emf;
use crate::model::{
    BorderLineKind, BorderLineStyle, CellBreakMode, ColumnType, DocInfo, DocInfoExt, Document,
    DocumentLossless, FieldKind, FootnoteObject, HeadingKind, InlineControl, MasterPageTarget,
    MemoEntry, PageDef, PageHidingFlags, PageNumPos, Paragraph, RichBorderEdge, RichBorderFill,
    RichFieldKind, RichHeaderFooter, RichInlineControl, RichMasterPage, RichPictureObject,
    RichTable, Section, SectionDef, Table, TablePageBreak, TextWrapMode, TrackChangeViewMode,
    VerticalTextMode,
};
use crate::ooxml_chart::{self, ExtendedChart};
use crate::paint::{
    BlendMode, BookmarkNode, ClipShape, GroupMetadata, LayerNode, LinkAnnotation, LinkTarget,
    LogicalPos, PaintBrush, PaintColor, PaintCommand, PaintDocument, PaintOp, PaintPage,
    PaintPlane, ReplayPlane, ResourceArena, SemanticRole, StrokeStyle, VisualGlyphBox,
    is_safe_uri_str, paint_ops_to_commands,
};
use crate::renderer::equation;
use crate::renderer::float_placement::{
    AnchorContext, FloatMargins, FloatPlacementEngine, FloatPlacementRequest, FloatWrapMode,
    HorzObjAlign, HorzRelTo, VertObjAlign, VertRelTo,
};
use crate::renderer::font_env::{FontCategory, FontEnvironment};
use crate::renderer::layout::{self, NumberingState, RenderProfile, ReservedZone};
use crate::renderer::shapes::{
    self, ShapeRenderContext,
    picture::{detect_image_mime, render_picture},
};
use crate::renderer::table_layout::{
    self, CellContentMetrics, CellLineSlice, ColumnSizingMode, ColumnWidthConstraint,
    PositionedTable, RowHeightDistribution, SplitConfig, emit_border_edge_commands,
    emit_fill_brush, layout_rich_table, layout_table, paint_positioned_table,
    split_table_across_pages,
};
use crate::renderer::typeset::{
    self, TypesetContext, VerticalLayoutConfig, emit_char_overlap_commands,
    emit_typeset_line_commands, emit_vertical_paint_commands, layout_vertical_text,
    solve_char_overlap, solve_ruby_layout, typeset_paragraph,
};
use crate::units::{ColorRef, HwpUnit, RectPx};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutItemSummary {
    pub section_index: usize,
    pub para_index: usize,
    pub control_index: Option<usize>,
    pub kind: String,
    pub x_px: f64,
    pub y_px: f64,
    pub width_px: f64,
    pub height_px: f64,
    pub row_range: Option<(usize, usize)>,
}

impl LayoutItemSummary {
    pub fn debug_label(&self) -> String {
        match self.control_index {
            Some(ci) => format!(
                "s{}:pi={} ci={} y={:.0}",
                self.section_index, self.para_index, ci, self.y_px
            ),
            None => format!(
                "s{}:pi={} y={:.0}",
                self.section_index, self.para_index, self.y_px
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LayoutPage {
    pub page_index: usize,
    pub width_px: f64,
    pub height_px: f64,
    pub items: Vec<LayoutItemSummary>,
    pub paint_ops: Vec<(ReplayPlane, PaintOp)>,
}

/// Paginate the full document into pages supporting multi-column flow, column separator lines,
/// numbering counters, footnotes at page bottom, `LINE_SEG` `vpos` reconciliation,
/// `shape_reserved` float avoidance zones, cell-level `RowBreak` & `row_span` straddle cuts,
/// headers/footers, and master pages (Screen profile default).
pub fn paginate_document(doc: &Document) -> Vec<LayoutPage> {
    paginate_document_with_profile(doc, RenderProfile::Screen)
}

/// Paginate the document under an explicit `RenderProfile` (`Screen` vs `Print`).
pub fn paginate_document_with_profile(doc: &Document, profile: RenderProfile) -> Vec<LayoutPage> {
    let mut pages: Vec<LayoutPage> = Vec::new();

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        paginate_section(doc, sec, s_idx, profile, &mut pages);
    }

    if pages.is_empty() {
        let pd = crate::model::PageDef::default();
        pages.push(LayoutPage {
            page_index: 0,
            width_px: pd.effective_width().to_px(),
            height_px: pd.effective_height().to_px(),
            items: Vec::new(),
            paint_ops: Vec::new(),
        });
    }

    pages
}

fn paginate_section(
    doc: &Document,
    sec: &Section,
    s_idx: usize,
    profile: RenderProfile,
    pages: &mut Vec<LayoutPage>,
) {
    let pd = &sec.page_def;
    let page_w = pd.effective_width().to_px();
    let page_h = pd.effective_height().to_px();
    let content_x0 = pd.margins.left.to_px() + pd.gutter.to_px();
    let content_y0 = pd.content_top().to_px();
    let content_y1 = pd.content_bottom().to_px();
    let content_w = pd.content_width().to_px();
    let full_page_h = (content_y1 - content_y0).max(40.0);

    let col_count = usize::from(sec.column_def.count.max(1));
    let col_gap = sec.column_def.gap.to_px();
    let col_w = ((content_w - col_gap * ((col_count - 1) as f64)) / (col_count as f64)).max(40.0);

    let start_new_page = |pages: &mut Vec<LayoutPage>| -> usize {
        let idx = pages.len();
        let mut page = LayoutPage {
            page_index: idx,
            width_px: page_w,
            height_px: page_h,
            items: Vec::new(),
            paint_ops: Vec::new(),
        };
        for mp in &sec.master_pages {
            if mp.target.matches_page(idx) {
                let mut my = content_y0;
                for p in &mp.paragraphs {
                    let blk = layout::layout_paragraph_for_profile(
                        p,
                        &doc.doc_info,
                        content_x0,
                        my,
                        content_w,
                        profile,
                    );
                    for (_, op) in blk.ops {
                        page.paint_ops.push((ReplayPlane::Background, op));
                    }
                    my += blk.height_px;
                }
            }
        }
        if col_count > 1 && sec.column_def.separator_line {
            for c in 1..col_count {
                let sep_x = content_x0 + (c as f64) * col_w + ((c as f64) - 0.5) * col_gap;
                page.paint_ops.push((
                    ReplayPlane::Background,
                    PaintOp::StrokeLine {
                        x1: sep_x,
                        y1: content_y0,
                        x2: sep_x,
                        y2: content_y1,
                        width: 0.75,
                        color: ColorRef::rgb(148, 163, 184),
                        style: BorderLineKind::Solid,
                    },
                ));
            }
        }
        for h in &sec.headers {
            if h.target.matches_page(idx) {
                let mut hy = pd.margins.top.to_px();
                for p in &h.paragraphs {
                    let blk = layout::layout_paragraph_for_profile(
                        p,
                        &doc.doc_info,
                        content_x0,
                        hy,
                        content_w,
                        profile,
                    );
                    page.paint_ops.extend(blk.ops);
                    hy += blk.height_px;
                }
            }
        }
        for f in &sec.footers {
            if f.target.matches_page(idx) {
                let mut fy = content_y1 + 6.0;
                for p in &f.paragraphs {
                    let blk = layout::layout_paragraph_for_profile(
                        p,
                        &doc.doc_info,
                        content_x0,
                        fy,
                        content_w,
                        profile,
                    );
                    page.paint_ops.extend(blk.ops);
                    fy += blk.height_px;
                }
            }
        }
        pages.push(page);
        idx
    };

    let mut cur_page_idx = start_new_page(pages);
    let mut cur_col = 0usize;
    let mut cur_y = content_y0;
    let mut numbering = NumberingState::default();
    let mut page_footnotes: Vec<FootnoteObject> = Vec::new();
    let mut page_reserved_zones: Vec<ReservedZone> = Vec::new();
    let mut last_para_vpos: Option<f64> = None;
    let mut page_started_by_overflow = false;

    let flush_footnotes = |page: &mut LayoutPage, fns: &mut Vec<FootnoteObject>| {
        if fns.is_empty() {
            return;
        }
        let fn_h: f64 = (fns.len() as f64) * 18.0 + 10.0;
        let mut fy = (content_y1 - fn_h).max(content_y0);
        page.paint_ops.push((
            ReplayPlane::Body,
            PaintOp::StrokeLine {
                x1: content_x0,
                y1: fy,
                x2: content_x0 + (content_w * 0.35),
                y2: fy,
                width: 0.75,
                color: ColorRef::BLACK,
                style: BorderLineKind::Solid,
            },
        ));
        fy += 5.0;
        for f in fns.drain(..) {
            let txt = f
                .paragraphs
                .iter()
                .map(|p| p.plain_text())
                .collect::<Vec<_>>()
                .join(" ");
            let label = format!("{}) {txt}", f.number);
            let approx_w = (label.chars().count() as f64 * 8.0).min(content_w);
            page.paint_ops.push((
                ReplayPlane::Body,
                PaintOp::TextRun {
                    x: content_x0,
                    y: fy + 10.0,
                    text: label,
                    font_family: "'Noto Serif KR', serif".to_string(),
                    font_size_px: 10.0,
                    bold: false,
                    italic: false,
                    underline: false,
                    strikeout: false,
                    color: ColorRef::rgb(51, 65, 85),
                    width_px: approx_w,
                },
            ));
            fy += 16.0;
        }
    };

    let advance_column_or_page =
        |cur_col: &mut usize,
         cur_y: &mut f64,
         cur_page_idx: &mut usize,
         pages: &mut Vec<LayoutPage>,
         page_footnotes: &mut Vec<FootnoteObject>,
         page_reserved_zones: &mut Vec<ReservedZone>,
         last_para_vpos: &mut Option<f64>| {
            if *cur_col + 1 < col_count {
                *cur_col += 1;
                let next_col_x = content_x0 + (*cur_col as f64) * (col_w + col_gap);
                // Respect body-wide TopAndBottom zones spanning all columns on the same page
                *cur_y = layout::advance_past_top_and_bottom_zones(
                    page_reserved_zones,
                    next_col_x,
                    next_col_x + col_w,
                    content_y0,
                    16.0,
                );
                *last_para_vpos = None;
            } else {
                flush_footnotes(&mut pages[*cur_page_idx], page_footnotes);
                *cur_col = 0;
                *cur_y = content_y0;
                *cur_page_idx = start_new_page(pages);
                page_reserved_zones.clear();
                *last_para_vpos = None;
            }
        };

    for (p_idx, para) in sec.paragraphs.iter().enumerate() {
        let col_x_pre = content_x0 + (cur_col as f64) * (col_w + col_gap);

        // P0-7: LINE_SEG vpos reset detection (signals page break outside active Square wrap zones)
        let first_seg = para.line_segs.first().copied();
        let seg_in_wrap_zone = first_seg.is_some_and(|seg| {
            let sx = seg.column_start_x.to_px();
            let sw = seg.segment_width.to_px();
            sx > 1.0 || (sw > 1.0 && sw < col_w - 2.0)
        });
        let in_square_wrap = seg_in_wrap_zone
            || layout::is_inside_square_wrap_zone(&page_reserved_zones, col_x_pre, col_w, cur_y);

        let raw_vpos_reset = if let (Some(seg), Some(prev_v)) = (first_seg, last_para_vpos) {
            let v = seg.vpos.to_px();
            v + 4.0 < prev_v && !in_square_wrap && cur_y > content_y0
        } else {
            false
        };
        let vpos_page_break = if raw_vpos_reset && page_started_by_overflow {
            page_started_by_overflow = false;
            false
        } else {
            raw_vpos_reset
        };

        if (para.page_break || vpos_page_break) && cur_y > content_y0 {
            flush_footnotes(&mut pages[cur_page_idx], &mut page_footnotes);
            cur_col = 0;
            cur_y = content_y0;
            cur_page_idx = start_new_page(pages);
            page_reserved_zones.clear();
            last_para_vpos = None;
            page_started_by_overflow = false;
        } else if para.column_break && cur_y > content_y0 {
            advance_column_or_page(
                &mut cur_col,
                &mut cur_y,
                &mut cur_page_idx,
                pages,
                &mut page_footnotes,
                &mut page_reserved_zones,
                &mut last_para_vpos,
            );
            page_started_by_overflow = false;
        }

        let ps = doc.doc_info.para_shape(para.para_shape_id);
        let prefix = numbering.prefix_for(&ps, &doc.doc_info);

        let has_tables = para.tables().next().is_some();
        let has_non_table_content = !para.plain_text().is_empty()
            || prefix.is_some()
            || para.runs.iter().any(|r| {
                matches!(
                    r.control,
                    Some(
                        InlineControl::Equation(_)
                            | InlineControl::Picture(_)
                            | InlineControl::Shape(_)
                            | InlineControl::TextBox(_)
                            | InlineControl::Chart(_)
                            | InlineControl::Emf(_)
                    )
                )
            });

        if has_non_table_content || !has_tables {
            let col_x = content_x0 + (cur_col as f64) * (col_w + col_gap);
            // Reconcile cur_y with TopAndBottom reserved zones in this column (or body-wide)
            cur_y = layout::advance_past_top_and_bottom_zones(
                &page_reserved_zones,
                col_x,
                col_x + col_w,
                cur_y,
                16.0,
            );
            // If cur_y sits inside a Square zone with no horizontal room left, push below it
            if layout::available_slot_for_line(&page_reserved_zones, col_x, col_w, cur_y, 16.0)
                .is_none()
                && let Some(max_bot) = page_reserved_zones
                    .iter()
                    .filter(|z| {
                        matches!(z.wrap_mode, TextWrapMode::Square | TextWrapMode::Tight)
                            && cur_y < z.y_bottom
                            && cur_y + 16.0 > z.y_top
                    })
                    .map(|z| z.y_bottom)
                    .reduce(f64::max)
            {
                cur_y = max_bot;
            }

            let mut blk = layout::layout_paragraph_with_zones(
                para,
                &doc.doc_info,
                col_x,
                cur_y,
                col_w,
                prefix.as_deref(),
                sec.vertical_mode,
                profile,
                &page_reserved_zones,
            );
            let reserve_fn = (page_footnotes.len() as f64) * 18.0;
            if cur_y + blk.height_px > (content_y1 - reserve_fn) && cur_y > content_y0 {
                advance_column_or_page(
                    &mut cur_col,
                    &mut cur_y,
                    &mut cur_page_idx,
                    pages,
                    &mut page_footnotes,
                    &mut page_reserved_zones,
                    &mut last_para_vpos,
                );
                page_started_by_overflow = true;
                let new_col_x = content_x0 + (cur_col as f64) * (col_w + col_gap);
                blk = layout::layout_paragraph_with_zones(
                    para,
                    &doc.doc_info,
                    new_col_x,
                    cur_y,
                    col_w,
                    prefix.as_deref(),
                    sec.vertical_mode,
                    profile,
                    &page_reserved_zones,
                );
            }
            let draw_x = content_x0 + (cur_col as f64) * (col_w + col_gap);
            pages[cur_page_idx].items.push(LayoutItemSummary {
                section_index: s_idx,
                para_index: p_idx,
                control_index: None,
                kind: "paragraph".to_string(),
                x_px: draw_x,
                y_px: cur_y,
                width_px: col_w,
                height_px: blk.height_px,
                row_range: None,
            });
            pages[cur_page_idx].paint_ops.extend(blk.ops);
            page_footnotes.extend(blk.footnotes);
            page_reserved_zones.extend(blk.reserved_zones);
            cur_y += blk.height_px;
        }

        if let Some(last_seg) = para.line_segs.last() {
            last_para_vpos = Some(last_seg.vpos.to_px());
        }

        for (t_idx, tbl) in para.tables().enumerate() {
            let total_rows = tbl.rows.len();
            if total_rows == 0 {
                continue;
            }

            let col_x = content_x0 + (cur_col as f64) * (col_w + col_gap);

            // P0-7: Non-TAC floating BehindText / InFrontOfText tables consume zero flow height
            if !tbl.treat_as_char
                && matches!(
                    tbl.wrap_mode,
                    TextWrapMode::BehindText | TextWrapMode::InFrontOfText | TextWrapMode::Through
                )
            {
                let all_rows: Vec<usize> = (0..total_rows).collect();
                let blk = layout::layout_table_rows_with_profile(
                    tbl,
                    &all_rows,
                    &doc.doc_info,
                    col_x,
                    cur_y,
                    col_w,
                    profile,
                );
                let target_plane = match tbl.wrap_mode {
                    TextWrapMode::BehindText => ReplayPlane::BehindText,
                    TextWrapMode::InFrontOfText => ReplayPlane::InFrontOfText,
                    _ => ReplayPlane::Body,
                };
                for (_, op) in blk.ops {
                    pages[cur_page_idx].paint_ops.push((target_plane, op));
                }
                pages[cur_page_idx].items.push(LayoutItemSummary {
                    section_index: s_idx,
                    para_index: p_idx,
                    control_index: Some(t_idx),
                    kind: "table".to_string(),
                    x_px: col_x,
                    y_px: cur_y,
                    width_px: tbl.width.to_px().min(col_w),
                    height_px: blk.height_px,
                    row_range: Some((0, total_rows.saturating_sub(1))),
                });
                continue;
            }

            // P0-7: Non-TAC Square/Tight floating tables register a 2D wrap zone so following text wraps beside them
            if !tbl.treat_as_char
                && matches!(tbl.wrap_mode, TextWrapMode::Square | TextWrapMode::Tight)
            {
                let tbl_w = tbl.width.to_px().min(col_w).max(40.0);
                let all_rows: Vec<usize> = (0..total_rows).collect();
                let mut blk = layout::layout_table_rows_with_profile(
                    tbl,
                    &all_rows,
                    &doc.doc_info,
                    col_x,
                    cur_y,
                    tbl_w,
                    profile,
                );
                if cur_y + blk.height_px > content_y1 && cur_y > content_y0 {
                    advance_column_or_page(
                        &mut cur_col,
                        &mut cur_y,
                        &mut cur_page_idx,
                        pages,
                        &mut page_footnotes,
                        &mut page_reserved_zones,
                        &mut last_para_vpos,
                    );
                    page_started_by_overflow = true;
                    let new_col_x = content_x0 + (cur_col as f64) * (col_w + col_gap);
                    blk = layout::layout_table_rows_with_profile(
                        tbl,
                        &all_rows,
                        &doc.doc_info,
                        new_col_x,
                        cur_y,
                        tbl_w,
                        profile,
                    );
                }
                let draw_x = content_x0 + (cur_col as f64) * (col_w + col_gap);
                let y_bot = cur_y + blk.height_px + tbl.outer_margin.bottom.to_px() + 4.0;
                pages[cur_page_idx].paint_ops.extend(blk.ops);
                pages[cur_page_idx].items.push(LayoutItemSummary {
                    section_index: s_idx,
                    para_index: p_idx,
                    control_index: Some(t_idx),
                    kind: "table".to_string(),
                    x_px: draw_x,
                    y_px: cur_y,
                    width_px: tbl_w,
                    height_px: blk.height_px,
                    row_range: Some((0, total_rows.saturating_sub(1))),
                });
                page_reserved_zones.push(ReservedZone {
                    x_min: draw_x,
                    x_max: draw_x + tbl_w + 6.0,
                    y_top: cur_y,
                    y_bottom: y_bot,
                    wrap_mode: tbl.wrap_mode,
                    all_columns: false,
                });
                // If there is insufficient horizontal room beside the floating table, advance cur_y below it
                if col_w - tbl_w < 36.0 {
                    cur_y = y_bot;
                }
                continue;
            }

            cur_y = layout::advance_past_top_and_bottom_zones(
                &page_reserved_zones,
                col_x,
                col_x + col_w,
                cur_y + tbl.outer_margin.top.to_px(),
                24.0,
            );

            // P0-8: TablePageBreak::None keeps entire table intact (moves to next page if needed)
            if tbl.page_break == TablePageBreak::None {
                let all_rows: Vec<usize> = (0..total_rows).collect();
                let probe_x = content_x0 + (cur_col as f64) * (col_w + col_gap);
                let mut blk = layout::layout_table_rows_with_profile(
                    tbl,
                    &all_rows,
                    &doc.doc_info,
                    probe_x,
                    cur_y,
                    col_w,
                    profile,
                );
                if cur_y + blk.height_px > content_y1 && cur_y > content_y0 {
                    advance_column_or_page(
                        &mut cur_col,
                        &mut cur_y,
                        &mut cur_page_idx,
                        pages,
                        &mut page_footnotes,
                        &mut page_reserved_zones,
                        &mut last_para_vpos,
                    );
                    page_started_by_overflow = true;
                    let nx = content_x0 + (cur_col as f64) * (col_w + col_gap);
                    blk = layout::layout_table_rows_with_profile(
                        tbl,
                        &all_rows,
                        &doc.doc_info,
                        nx,
                        cur_y,
                        col_w,
                        profile,
                    );
                }
                let draw_x = content_x0 + (cur_col as f64) * (col_w + col_gap);
                let y_start = cur_y;
                pages[cur_page_idx].items.push(LayoutItemSummary {
                    section_index: s_idx,
                    para_index: p_idx,
                    control_index: Some(t_idx),
                    kind: "table".to_string(),
                    x_px: draw_x,
                    y_px: y_start,
                    width_px: tbl.width.to_px().min(col_w),
                    height_px: blk.height_px,
                    row_range: Some((0, total_rows.saturating_sub(1))),
                });
                pages[cur_page_idx].paint_ops.extend(blk.ops);
                cur_y += blk.height_px + tbl.outer_margin.bottom.to_px();
                if !tbl.treat_as_char && tbl.wrap_mode == TextWrapMode::TopAndBottom {
                    page_reserved_zones.push(ReservedZone {
                        x_min: draw_x,
                        x_max: draw_x + tbl.width.to_px().min(content_w),
                        y_top: y_start,
                        y_bottom: cur_y,
                        wrap_mode: TextWrapMode::TopAndBottom,
                        all_columns: col_count > 1 && tbl.width.to_px() > col_w + 2.0,
                    });
                }
                continue;
            }

            let row0_is_header = tbl
                .rows
                .first()
                .is_some_and(|r| r.cells.iter().any(|c| c.is_header));
            let repeat_hdr = tbl.repeat_header && row0_is_header;
            let mut next_row = 0usize;
            let mut is_continuation = false;

            while next_row < total_rows {
                let col_x = content_x0 + (cur_col as f64) * (col_w + col_gap);
                let mut chunk: Vec<usize> = Vec::new();
                if is_continuation && repeat_hdr && next_row > 0 {
                    chunk.push(0);
                }
                let start_data_row = next_row;
                let mut hit_oversized_single_row = false;

                while next_row < total_rows {
                    chunk.push(next_row);
                    let probe = layout::layout_table_rows_with_profile(
                        tbl,
                        &chunk,
                        &doc.doc_info,
                        col_x,
                        cur_y,
                        col_w,
                        profile,
                    );
                    if cur_y + probe.height_px > content_y1 {
                        let data_rows_in_chunk =
                            if is_continuation && repeat_hdr && start_data_row > 0 {
                                chunk.len().saturating_sub(1)
                            } else {
                                chunk.len()
                            };
                        if data_rows_in_chunk > 1 || cur_y > content_y0 {
                            chunk.pop();
                            break;
                        } else {
                            // Single row exceeds full page height!
                            if tbl.page_break == TablePageBreak::Cell
                                && tbl.rows[next_row]
                                    .cells
                                    .iter()
                                    .any(|c| c.paragraphs.len() > 1)
                            {
                                chunk.pop();
                                hit_oversized_single_row = true;
                            } else {
                                next_row += 1;
                            }
                            break;
                        }
                    }
                    next_row += 1;
                }

                // P0-8: Cell-level RowBreak splitting for an oversized single row (>1 page tall)
                if hit_oversized_single_row {
                    let row_to_split = next_row;
                    let draw_x = content_x0 + (cur_col as f64) * (col_w + col_gap);
                    let frags = layout::layout_split_table_row_fragments(
                        tbl,
                        row_to_split,
                        &doc.doc_info,
                        draw_x,
                        col_w,
                        (content_y1 - cur_y).max(60.0),
                        full_page_h,
                        profile,
                    );
                    for (fi, frag) in frags.into_iter().enumerate() {
                        if fi > 0 {
                            advance_column_or_page(
                                &mut cur_col,
                                &mut cur_y,
                                &mut cur_page_idx,
                                pages,
                                &mut page_footnotes,
                                &mut page_reserved_zones,
                                &mut last_para_vpos,
                            );
                            page_started_by_overflow = true;
                        }
                        let fx = content_x0 + (cur_col as f64) * (col_w + col_gap);
                        let dx = fx - draw_x;
                        let mut shifted = Vec::new();
                        for (plane, op) in &frag.ops {
                            let mut tmp = Vec::with_capacity(1);
                            crate::renderer::equation::offset_ops(
                                &mut tmp,
                                std::slice::from_ref(op),
                                dx,
                                cur_y,
                            );
                            for so in tmp {
                                shifted.push((*plane, so));
                            }
                        }
                        pages[cur_page_idx].items.push(LayoutItemSummary {
                            section_index: s_idx,
                            para_index: p_idx,
                            control_index: Some(t_idx),
                            kind: "partial_table".to_string(),
                            x_px: fx,
                            y_px: cur_y,
                            width_px: tbl.width.to_px().min(col_w),
                            height_px: frag.height_px,
                            row_range: Some((row_to_split, row_to_split)),
                        });
                        pages[cur_page_idx].paint_ops.extend(shifted);
                        cur_y += frag.height_px;
                    }
                    next_row += 1;
                    if next_row < total_rows {
                        is_continuation = true;
                        advance_column_or_page(
                            &mut cur_col,
                            &mut cur_y,
                            &mut cur_page_idx,
                            pages,
                            &mut page_footnotes,
                            &mut page_reserved_zones,
                            &mut last_para_vpos,
                        );
                        page_started_by_overflow = true;
                    }
                    continue;
                }

                if chunk.is_empty()
                    || (is_continuation && repeat_hdr && chunk.len() == 1 && chunk[0] == 0)
                {
                    advance_column_or_page(
                        &mut cur_col,
                        &mut cur_y,
                        &mut cur_page_idx,
                        pages,
                        &mut page_footnotes,
                        &mut page_reserved_zones,
                        &mut last_para_vpos,
                    );
                    page_started_by_overflow = true;
                    continue;
                }

                let draw_x = content_x0 + (cur_col as f64) * (col_w + col_gap);
                let y_start = cur_y;
                let blk = layout::layout_table_rows_with_profile(
                    tbl,
                    &chunk,
                    &doc.doc_info,
                    draw_x,
                    cur_y,
                    col_w,
                    profile,
                );
                let end_data_row = next_row.saturating_sub(1);
                let partial = start_data_row > 0 || next_row < total_rows;
                pages[cur_page_idx].items.push(LayoutItemSummary {
                    section_index: s_idx,
                    para_index: p_idx,
                    control_index: Some(t_idx),
                    kind: if partial {
                        "partial_table".to_string()
                    } else {
                        "table".to_string()
                    },
                    x_px: draw_x,
                    y_px: y_start,
                    width_px: tbl.width.to_px().min(col_w),
                    height_px: blk.height_px,
                    row_range: Some((start_data_row, end_data_row)),
                });
                pages[cur_page_idx].paint_ops.extend(blk.ops);
                cur_y += blk.height_px;

                if !tbl.treat_as_char && tbl.wrap_mode == TextWrapMode::TopAndBottom {
                    page_reserved_zones.push(ReservedZone {
                        x_min: draw_x,
                        x_max: draw_x + tbl.width.to_px().min(content_w),
                        y_top: y_start,
                        y_bottom: cur_y + tbl.outer_margin.bottom.to_px(),
                        wrap_mode: TextWrapMode::TopAndBottom,
                        all_columns: col_count > 1 && tbl.width.to_px() > col_w + 2.0,
                    });
                }

                if next_row < total_rows {
                    is_continuation = true;
                    advance_column_or_page(
                        &mut cur_col,
                        &mut cur_y,
                        &mut cur_page_idx,
                        pages,
                        &mut page_footnotes,
                        &mut page_reserved_zones,
                        &mut last_para_vpos,
                    );
                    page_started_by_overflow = true;
                }
            }
            cur_y += tbl.outer_margin.bottom.to_px();
        }
    }

    flush_footnotes(&mut pages[cur_page_idx], &mut page_footnotes);
}

// ─────────────────────────────────────────────────────────────────────────────
// Full Paint IR v2 Document Pagination Bridge (`Document` & `DocumentLossless`)
// ─────────────────────────────────────────────────────────────────────────────

/// Per-page metadata retained between Pass 1 (flow pagination) and Pass 2 (furniture & links).
struct PageFurnitureMeta {
    section_idx: usize,
    page_in_section: usize,
    page_number: u32,
    page_def: PageDef,
    hiding_override: Option<PageHidingFlags>,
    page_num_pos: Option<PageNumPos>,
    memos: Vec<(MemoEntry, RectPx)>,
}

struct PendingLink {
    page_idx: usize,
    rect: RectPx,
    raw_target: String,
    title: Option<String>,
}

/// Paginate a canonical [`Document`] into a complete Paint IR v2 [`PaintDocument`]
/// wiring `typeset`, `float_placement`, `table_layout`, `shapes`, `equation`, `ooxml_chart`,
/// `emf`, `ResourceArena`, `TextSourceTable`, `BookmarkNode` outlines, and `LinkAnnotation`s.
pub fn paginate_document_to_paint_document(
    doc: &Document,
    profile: RenderProfile,
) -> PaintDocument {
    let mut lossless = DocumentLossless::from_document(doc.clone());
    // Ensure legacy Section.master_pages are preserved inside synthesized SectionDefs.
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
    paginate_lossless_to_paint_document(&lossless, profile)
}

/// Paginate a full [`DocumentLossless`] envelope into a complete Paint IR v2 [`PaintDocument`]
/// with all 4 canonical `PaintPlane`s, `ResourceArena`, `TextSourceTable`, `BookmarkNode`s,
/// `LinkAnnotation`s, multi-column flow, dynamic footnote convergence, endnotes, page furniture,
/// watermarks, line numbers, memos, hidden comments, and track changes.
pub fn paginate_lossless_to_paint_document(
    lossless: &DocumentLossless,
    profile: RenderProfile,
) -> PaintDocument {
    let doc = &lossless.document;
    let doc_info = &doc.doc_info;
    let doc_info_ext = &lossless.doc_info_ext;
    let paint_profile: crate::paint::RenderProfile = profile;
    let mut paint_doc = PaintDocument::new(0, paint_profile);

    let font_env = FontEnvironment::default_system();
    let ts_ctx = TypesetContext::new(doc_info, font_env).with_doc_info_ext(doc_info_ext);

    let mut note_counters = NoteCounterState::new(
        lossless.doc_properties.footnote_start_num,
        lossless.doc_properties.endnote_start_num,
    );
    let mut endnote_collector = EndnoteCollector::new();
    let mut line_num_state = LineNumberState::new();
    let mut auto_nums = AutoNumCounters {
        page: u32::from(lossless.doc_properties.page_start_num.max(1)),
        total_pages: 1,
        footnote: u32::from(lossless.doc_properties.footnote_start_num.saturating_sub(1)),
        endnote: u32::from(lossless.doc_properties.endnote_start_num.saturating_sub(1)),
        picture: u32::from(lossless.doc_properties.picture_start_num.saturating_sub(1)),
        table: u32::from(lossless.doc_properties.table_start_num.saturating_sub(1)),
        equation: u32::from(lossless.doc_properties.equation_start_num.saturating_sub(1)),
    };

    let tc_view_mode = doc_info_ext
        .track_change_config
        .as_ref()
        .map(|c| c.view_mode)
        .unwrap_or(TrackChangeViewMode::Final);

    let mut section_defs: Vec<SectionDef> = Vec::with_capacity(doc.sections.len());
    let mut page_meta: Vec<PageFurnitureMeta> = Vec::new();
    let mut flat_headings: Vec<(u8, String, usize, f64)> = Vec::new();
    let mut named_dests: BTreeMap<String, (usize, f64, f64)> = BTreeMap::new();
    let mut pending_links: Vec<PendingLink> = Vec::new();

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        let sec_def = resolve_effective_section_def(lossless, sec, s_idx);
        let pd = sec_def.page_def.page;
        let page_w = pd.effective_width().to_px().max(1.0);
        let page_h = pd.effective_height().to_px().max(1.0);
        let content_x0 = pd.margins.left.to_px() + pd.gutter.to_px();
        let content_y0 = pd.content_top().to_px();
        let content_y1 = pd.content_bottom().to_px();
        let content_w = pd.content_width().to_px().max(40.0);
        let content_h = (content_y1 - content_y0).max(40.0);

        if sec_def.start_numbers.page > 0 {
            auto_nums.page = u32::from(sec_def.start_numbers.page);
        }
        note_counters.on_new_section(&sec_def.footnote_shape, &sec_def.endnote_shape);
        line_num_state.on_new_section(sec_def.line_number_shape);

        let mut active_col_def = sec_def.col_def.clone();
        let mut active_page_num_pos: Option<PageNumPos> = None;
        let mut numbering = NumberingState::default();

        // Start first page of this section
        let mut cur_page_idx = push_blank_v2_page(
            &mut paint_doc,
            &mut page_meta,
            s_idx,
            0,
            auto_nums.page,
            pd,
            active_page_num_pos.clone(),
        );
        let mut page_in_section = 0usize;
        let mut col_geom =
            ColumnGeometry::from_col_def(&active_col_def, content_x0, content_w, cur_page_idx);
        let mut cur_col = 0usize;
        let mut cur_y = content_y0;
        let mut col_band_top_y = content_y0;
        let mut col_band_bottom_y = content_y0;
        let mut float_engine = FloatPlacementEngine::new();
        let mut page_footnotes: Vec<MeasuredNote> = Vec::new();
        let mut carryover_fn: Option<ContinuationNote> = None;
        let mut page_starts_with_cont = false;
        let mut page_body_lines_h = 0.0f64;

        let flush_page_end = |paint_doc: &mut PaintDocument,
                              page_idx: usize,
                              col_geom: &ColumnGeometry,
                              col_sep: &RichBorderEdge,
                              band_top: f64,
                              band_bot: f64,
                              fns: &mut Vec<MeasuredNote>,
                              is_cont: bool| {
            // Emit styled column separators strictly over the active band
            let sep_cmds = emit_column_separators(col_geom, col_sep, band_top, band_bot);
            if !sep_cmds.is_empty() {
                paint_doc.pages[page_idx]
                    .tree
                    .push_node(PaintPlane::MasterBackground, LayerNode::leaf(sep_cmds));
            }
            // Emit converged footnotes for this page
            if !fns.is_empty() {
                let fn_nodes = emit_page_footnotes(
                    fns,
                    &sec_def.footnote_shape,
                    col_geom,
                    content_y1,
                    is_cont,
                );
                for node in fn_nodes {
                    paint_doc.pages[page_idx]
                        .tree
                        .push_node(PaintPlane::FlowContent, node);
                }
                fns.clear();
            }
        };

        // Fast balanced/parallel batch handling when a multi-column section uses BalancedNewspaper or Parallel
        if active_col_def.count > 1
            && matches!(
                active_col_def.column_type,
                ColumnType::BalancedNewspaper | ColumnType::Parallel
            )
            && sec.paragraphs.iter().all(|p| p.tables().next().is_none())
        {
            let mut measured_paras: Vec<(usize, f64, Vec<LayerNode>, Vec<VisualGlyphBox>)> =
                Vec::with_capacity(sec.paragraphs.len());
            let mut band_items: Vec<ColumnBandItem> = Vec::with_capacity(sec.paragraphs.len());
            let base_col_w = col_geom.col(0).width_px;

            for (p_idx, para) in sec.paragraphs.iter().enumerate() {
                let ts = typeset_paragraph(para, &ts_ctx, &[(0.0, base_col_w)]);
                let h = ts.total_height_px.max(14.0);
                band_items.push(ColumnBandItem::new(p_idx, h).with_column_break(para.column_break));
                measured_paras.push((p_idx, h, Vec::new(), Vec::new()));
            }

            let mut start_idx = 0usize;
            while start_idx < band_items.len() {
                let slice = &band_items[start_idx..];
                let res = layout_column_band(&col_geom, slice, cur_y, content_y1);
                for pl in &res.placements {
                    let para = &sec.paragraphs[pl.item_index];
                    let span = col_geom.col(pl.col_index);
                    let ts = typeset_paragraph(para, &ts_ctx, &[(span.x_px, span.width_px)]);
                    emit_typeset_paragraph_into_page(
                        &ts,
                        para,
                        s_idx,
                        pl.item_index,
                        cur_page_idx,
                        pl.y_px,
                        span.x_px,
                        doc_info,
                        sec_def.line_number_shape,
                        &mut line_num_state,
                        &mut paint_doc,
                    );
                }
                col_band_top_y = res.band_top_y;
                col_band_bottom_y = res.band_bottom_y;
                if let Some(ov) = res.overflow_start_index {
                    flush_page_end(
                        &mut paint_doc,
                        cur_page_idx,
                        &col_geom,
                        &active_col_def.separator_line,
                        col_band_top_y,
                        col_band_bottom_y,
                        &mut page_footnotes,
                        page_starts_with_cont,
                    );
                    start_idx += ov.max(1);
                    auto_nums.page += 1;
                    page_in_section += 1;
                    cur_page_idx = push_blank_v2_page(
                        &mut paint_doc,
                        &mut page_meta,
                        s_idx,
                        page_in_section,
                        auto_nums.page,
                        pd,
                        active_page_num_pos.clone(),
                    );
                    note_counters.on_new_page(&sec_def.footnote_shape);
                    line_num_state.on_new_page(sec_def.line_number_shape);
                    col_geom = ColumnGeometry::from_col_def(
                        &active_col_def,
                        content_x0,
                        content_w,
                        cur_page_idx,
                    );
                    cur_y = content_y0;
                } else {
                    break;
                }
            }
            flush_page_end(
                &mut paint_doc,
                cur_page_idx,
                &col_geom,
                &active_col_def.separator_line,
                col_band_top_y,
                col_band_bottom_y,
                &mut page_footnotes,
                page_starts_with_cont,
            );
            section_defs.push(sec_def);
            continue;
        }

        // Standard rich flow loop across paragraphs in this section
        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            let p_ext = lossless.paragraph_exts.get(&(s_idx, p_idx));

            // 1. Handle paragraph-level break flags
            if para.page_break && (cur_y > content_y0 + 0.5 || cur_col > 0) {
                flush_page_end(
                    &mut paint_doc,
                    cur_page_idx,
                    &col_geom,
                    &active_col_def.separator_line,
                    col_band_top_y,
                    col_band_bottom_y,
                    &mut page_footnotes,
                    page_starts_with_cont,
                );
                auto_nums.page += 1;
                page_in_section += 1;
                cur_page_idx = push_blank_v2_page(
                    &mut paint_doc,
                    &mut page_meta,
                    s_idx,
                    page_in_section,
                    auto_nums.page,
                    pd,
                    active_page_num_pos.clone(),
                );
                note_counters.on_new_page(&sec_def.footnote_shape);
                line_num_state.on_new_page(sec_def.line_number_shape);
                col_geom = ColumnGeometry::from_col_def(
                    &active_col_def,
                    content_x0,
                    content_w,
                    cur_page_idx,
                );
                cur_col = 0;
                cur_y = content_y0;
                col_band_top_y = content_y0;
                col_band_bottom_y = content_y0;
                float_engine = FloatPlacementEngine::new();
                page_body_lines_h = 0.0;
                page_starts_with_cont = false;
            } else if para.column_break && cur_y > content_y0 + 0.5 {
                if cur_col + 1 < col_geom.count() {
                    cur_col += 1;
                    cur_y = col_band_top_y;
                } else {
                    flush_page_end(
                        &mut paint_doc,
                        cur_page_idx,
                        &col_geom,
                        &active_col_def.separator_line,
                        col_band_top_y,
                        col_band_bottom_y,
                        &mut page_footnotes,
                        page_starts_with_cont,
                    );
                    auto_nums.page += 1;
                    page_in_section += 1;
                    cur_page_idx = push_blank_v2_page(
                        &mut paint_doc,
                        &mut page_meta,
                        s_idx,
                        page_in_section,
                        auto_nums.page,
                        pd,
                        active_page_num_pos.clone(),
                    );
                    note_counters.on_new_page(&sec_def.footnote_shape);
                    line_num_state.on_new_page(sec_def.line_number_shape);
                    col_geom = ColumnGeometry::from_col_def(
                        &active_col_def,
                        content_x0,
                        content_w,
                        cur_page_idx,
                    );
                    cur_col = 0;
                    cur_y = content_y0;
                    col_band_top_y = content_y0;
                    col_band_bottom_y = content_y0;
                    float_engine = FloatPlacementEngine::new();
                    page_body_lines_h = 0.0;
                    page_starts_with_cont = false;
                }
            }

            // 2. Process lossless `ParagraphExt.rich_controls`
            if let Some(ext) = p_ext {
                for rctrl in &ext.rich_controls {
                    match rctrl {
                        RichInlineControl::PageHiding(flags) => {
                            let slot = &mut page_meta[cur_page_idx].hiding_override;
                            let mut merged = slot.unwrap_or_default();
                            merged.hide_header |= flags.hide_header;
                            merged.hide_footer |= flags.hide_footer;
                            merged.hide_master_page |= flags.hide_master_page;
                            merged.hide_border |= flags.hide_border;
                            merged.hide_fill |= flags.hide_fill;
                            merged.hide_page_num |= flags.hide_page_num;
                            *slot = Some(merged);
                        }
                        RichInlineControl::PageNumPos(pnp) => {
                            active_page_num_pos = Some(pnp.clone());
                            page_meta[cur_page_idx].page_num_pos = Some(pnp.clone());
                        }
                        RichInlineControl::NewNum(nn) => {
                            auto_nums.apply_new_num(nn);
                            match nn.kind {
                                crate::model::AutoNumKind::Page => {
                                    page_meta[cur_page_idx].page_number = auto_nums.page;
                                }
                                crate::model::AutoNumKind::Footnote => {
                                    note_counters.reset_footnote(nn.number);
                                }
                                crate::model::AutoNumKind::Endnote => {
                                    note_counters.reset_endnote(nn.number);
                                }
                                _ => {}
                            }
                        }
                        RichInlineControl::ColumnDef(new_col) => {
                            // Flush separator rules for the previous band before switching column def
                            let sep_cmds = emit_column_separators(
                                &col_geom,
                                &active_col_def.separator_line,
                                col_band_top_y,
                                col_band_bottom_y,
                            );
                            if !sep_cmds.is_empty() {
                                paint_doc.pages[cur_page_idx].tree.push_node(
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
                            cur_col = 0;
                            cur_y = col_band_bottom_y.max(cur_y);
                            col_band_top_y = cur_y;
                            col_band_bottom_y = cur_y;
                        }
                        RichInlineControl::Bookmark(bm) => {
                            let span = col_geom.col(cur_col);
                            named_dests.entry(bm.name.clone()).or_insert((
                                cur_page_idx,
                                span.x_px,
                                cur_y,
                            ));
                        }
                        RichInlineControl::Hyperlink(hl) => {
                            let span = col_geom.col(cur_col);
                            let w =
                                (hl.text.chars().count().max(4) as f64 * 8.0).min(span.width_px);
                            pending_links.push(PendingLink {
                                page_idx: cur_page_idx,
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
                            if let Some(node) =
                                emit_hidden_comment_indicator(hc, span.x_px, cur_y, profile)
                            {
                                paint_doc.pages[cur_page_idx]
                                    .tree
                                    .push_node(PaintPlane::PageForeground, node);
                            }
                        }
                        RichInlineControl::Memo(memo) => {
                            let span = col_geom.col(cur_col);
                            page_meta[cur_page_idx].memos.push((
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
                            let rl =
                                solve_ruby_layout(ruby, main_fs, FontCategory::CjkSerif, false);
                            let baseline_y = cur_y + rl.visual_ascent_px;
                            let mut cmds = Vec::new();
                            cmds.push(PaintCommand::DrawText {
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
                            });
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
                            paint_doc.pages[cur_page_idx]
                                .tree
                                .push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));
                            cur_y +=
                                (rl.visual_ascent_px + rl.visual_descent_px).max(main_fs * 1.4);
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
                            paint_doc.pages[cur_page_idx]
                                .tree
                                .push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));
                            cur_y += layout_co.box_size_px.max(fs * 1.2) + 4.0;
                            col_band_bottom_y = col_band_bottom_y.max(cur_y);
                        }
                        RichInlineControl::Shape(rich_shape) => {
                            let span = col_geom.col(cur_col);
                            let h = rich_shape.common.height.to_px().max(16.0);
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
                            let req = FloatPlacementRequest::from_common_attr(
                                rich_shape.common.instance_id,
                                &rich_shape.common,
                                &anchor_ctx,
                            );
                            let resolved = float_engine.place_float(req, &anchor_ctx, false);
                            let mut sctx = build_shape_ctx(doc_info, &mut paint_doc.resources);
                            let out = shapes::render_shape(
                                rich_shape,
                                resolved.float_box.rect.x,
                                resolved.float_box.rect.y,
                                &mut sctx,
                            );
                            let plane = resolved.float_box.paint_plane();
                            paint_doc.pages[cur_page_idx]
                                .tree
                                .push_node(plane, out.node);
                            if rich_shape.common.treat_as_char {
                                cur_y += h + 4.0;
                                col_band_bottom_y = col_band_bottom_y.max(cur_y);
                            }
                        }
                        RichInlineControl::Table(rich_tbl) => {
                            let span = col_geom.col(cur_col);
                            let next_y = emit_rich_table_v2(
                                rich_tbl,
                                doc_info,
                                Some(doc_info_ext),
                                &ts_ctx,
                                span.x_px,
                                cur_y,
                                span.width_px,
                                content_y0,
                                content_y1,
                                cur_page_idx,
                                &mut paint_doc,
                            );
                            cur_y = next_y;
                            col_band_bottom_y = col_band_bottom_y.max(cur_y);
                        }
                        RichInlineControl::Field(rf) => {
                            if rf.kind == RichFieldKind::Bookmark {
                                let span = col_geom.col(cur_col);
                                let name = if !rf.name.is_empty() {
                                    rf.name.clone()
                                } else {
                                    rf.text.clone()
                                };
                                if !name.is_empty() {
                                    named_dests.entry(name).or_insert((
                                        cur_page_idx,
                                        span.x_px,
                                        cur_y,
                                    ));
                                }
                            } else if rf.kind == RichFieldKind::Hyperlink {
                                let span = col_geom.col(cur_col);
                                let url = rf
                                    .parameters
                                    .get_str("Path")
                                    .map(str::to_string)
                                    .unwrap_or_else(|| extract_hyperlink_url(&rf.command));
                                if !url.is_empty() {
                                    let w = (rf.text.chars().count().max(4) as f64 * 8.0)
                                        .min(span.width_px);
                                    pending_links.push(PendingLink {
                                        page_idx: cur_page_idx,
                                        rect: RectPx {
                                            x: span.x_px,
                                            y: cur_y,
                                            width: w,
                                            height: 16.0,
                                        },
                                        raw_target: url,
                                        title: (!rf.text.is_empty()).then(|| rf.text.clone()),
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }

            // 3. Record outline heading bookmarks from `ParaShape.heading_kind`
            let ps = doc_info.para_shape(para.para_shape_id);
            let para_plain = para.plain_text();
            if ps.heading_kind == HeadingKind::Outline && !para_plain.trim().is_empty() {
                flat_headings.push((
                    ps.heading_level,
                    para_plain.trim().to_string(),
                    cur_page_idx,
                    cur_y,
                ));
            }
            let _prefix = numbering.prefix_for(&ps, doc_info);

            // 4. Scan legacy inline controls for bookmarks, links, footnotes/endnotes, charts, EMFs, equations, pictures, shapes
            let mut para_footnotes: Vec<MeasuredNote> = Vec::new();
            for run in &para.runs {
                if let Some(ref ctrl) = run.control {
                    match ctrl {
                        InlineControl::Field(f) => {
                            let span = col_geom.col(cur_col);
                            if f.kind == FieldKind::Bookmark {
                                let name = if !f.name.is_empty() {
                                    f.name.clone()
                                } else {
                                    f.text.clone()
                                };
                                if !name.is_empty() {
                                    named_dests.entry(name).or_insert((
                                        cur_page_idx,
                                        span.x_px,
                                        cur_y,
                                    ));
                                }
                            } else if f.kind == FieldKind::Hyperlink {
                                let url = extract_hyperlink_url(&f.command);
                                if !url.is_empty() {
                                    let w = (f.text.chars().count().max(4) as f64 * 8.0)
                                        .min(span.width_px);
                                    pending_links.push(PendingLink {
                                        page_idx: cur_page_idx,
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
                        InlineControl::Footnote(fn_obj) => {
                            let span = col_geom.col(cur_col);
                            let measured = measure_footnote_object(
                                fn_obj,
                                cur_col,
                                span.width_px,
                                &sec_def,
                                &mut note_counters,
                                doc_info,
                                &ts_ctx,
                            );
                            if fn_obj.is_endnote {
                                endnote_collector.push(measured);
                            } else {
                                para_footnotes.push(measured);
                            }
                        }
                        _ => {}
                    }
                }
            }

            // 5. Typeset and place paragraph body text (honoring Track Changes, ClickHere print suppression, Vertical writing, FloatExclusionField, and Footnote Convergence)
            let span = col_geom.col(cur_col);

            if let Some(ext) = p_ext.filter(|e| !e.track_change_markers.is_empty()) {
                let (segs, has_changes, bar_color) = resolve_track_change_segments(
                    &para_plain,
                    &ext.track_change_markers,
                    &doc_info_ext.track_changes,
                    &doc_info_ext.track_change_authors,
                    tc_view_mode,
                );
                let cs0 =
                    doc_info.char_shape(para.runs.first().map(|r| r.char_shape_id).unwrap_or(0));
                let fs = cs0.base_size.to_px().max(10.0);
                let line_h = fs * 1.5;
                if cur_y + line_h > content_y1 && cur_y > content_y0 {
                    flush_page_end(
                        &mut paint_doc,
                        cur_page_idx,
                        &col_geom,
                        &active_col_def.separator_line,
                        col_band_top_y,
                        col_band_bottom_y,
                        &mut page_footnotes,
                        page_starts_with_cont,
                    );
                    auto_nums.page += 1;
                    page_in_section += 1;
                    cur_page_idx = push_blank_v2_page(
                        &mut paint_doc,
                        &mut page_meta,
                        s_idx,
                        page_in_section,
                        auto_nums.page,
                        pd,
                        active_page_num_pos.clone(),
                    );
                    note_counters.on_new_page(&sec_def.footnote_shape);
                    line_num_state.on_new_page(sec_def.line_number_shape);
                    col_geom = ColumnGeometry::from_col_def(
                        &active_col_def,
                        content_x0,
                        content_w,
                        cur_page_idx,
                    );
                    cur_col = 0;
                    cur_y = content_y0;
                    col_band_top_y = content_y0;
                    col_band_bottom_y = content_y0;
                    float_engine = FloatPlacementEngine::new();
                    page_body_lines_h = 0.0;
                    page_starts_with_cont = false;
                }
                let span = col_geom.col(cur_col);
                let cmds = emit_tracked_line_commands(
                    &segs,
                    span.x_px,
                    cur_y + fs * 0.85,
                    doc_info.font_css(cs0.font_ids[0]),
                    fs,
                    PaintColor::from(cs0.text_color),
                    |s| layout::measure_text_px(s, fs, &cs0),
                );
                if !cmds.is_empty() {
                    paint_doc.pages[cur_page_idx].tree.push_node(
                        PaintPlane::FlowContent,
                        LayerNode::semantic_group(
                            SemanticRole::Paragraph,
                            vec![LayerNode::leaf(cmds)],
                        ),
                    );
                }
                if has_changes && tc_view_mode == TrackChangeViewMode::Markup {
                    let bar_c = bar_color.unwrap_or_else(|| PaintColor::rgb(200, 30, 50));
                    let bar = emit_margin_change_bar(span.x_px - 8.0, cur_y, cur_y + line_h, bar_c);
                    paint_doc.pages[cur_page_idx]
                        .tree
                        .push_node(PaintPlane::PageForeground, bar);
                }
                cur_y += line_h;
                page_body_lines_h += line_h;
                col_band_bottom_y = col_band_bottom_y.max(cur_y);
            } else if sec_def.text_direction != VerticalTextMode::Horizontal
                && !para_plain.is_empty()
            {
                let cs0 =
                    doc_info.char_shape(para.runs.first().map(|r| r.char_shape_id).unwrap_or(0));
                let fs = cs0.base_size.to_px().max(10.0);
                let vcfg = VerticalLayoutConfig {
                    mode: sec_def.text_direction,
                    box_right_x: span.x_px + span.width_px,
                    box_top_y: cur_y,
                    column_height_px: content_h.min(260.0),
                    column_pitch_px: fs * 1.5,
                    font_size_px: fs,
                    auto_tate_chu_yoko_digits: true,
                };
                let vcols =
                    layout_vertical_text(&para_plain, &vcfg, FontCategory::CjkSerif, cs0.bold);
                let vcmds = emit_vertical_paint_commands(
                    &vcols,
                    doc_info.font_css(cs0.font_ids[0]),
                    fs,
                    cs0.bold,
                    cs0.italic,
                    PaintColor::from(cs0.text_color),
                );
                if !vcmds.is_empty() {
                    paint_doc.pages[cur_page_idx].tree.push_node(
                        PaintPlane::FlowContent,
                        LayerNode::semantic_group(
                            SemanticRole::Paragraph,
                            vec![LayerNode::leaf(vcmds)],
                        ),
                    );
                }
                cur_y += vcfg.column_height_px.min(content_y1 - cur_y).max(20.0);
                col_band_bottom_y = col_band_bottom_y.max(cur_y);
            } else {
                // Filter out Print-suppressed unmodified ClickHere fields before typesetting
                let effective_para = filter_para_for_profile(para, profile);
                let has_text = !effective_para.plain_text().is_empty()
                    || effective_para
                        .runs
                        .iter()
                        .any(|r| matches!(r.control, Some(InlineControl::Tab)));
                if has_text || para.tables().next().is_none() {
                    // Build variable per-line horizontal segments from `FloatExclusionField`!
                    let est_lh = 18.0;
                    let mut line_segs_in: Vec<(f64, f64)> = Vec::with_capacity(8);
                    for li in 0..8 {
                        let ly = cur_y + (li as f64) * est_lh;
                        let segs = float_engine.field().available_segments(
                            ly,
                            est_lh,
                            span.x_px,
                            span.right_px(),
                        );
                        if let Some(&(sx, sr)) = segs
                            .iter()
                            .max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0)))
                        {
                            line_segs_in.push((sx, (sr - sx).max(24.0)));
                        } else {
                            line_segs_in.push((span.x_px, span.width_px));
                        }
                    }
                    let ts = typeset_paragraph(&effective_para, &ts_ctx, &line_segs_in);
                    let para_h = ts.total_height_px.max(14.0);

                    // Dynamic footnote budget convergence check!
                    let candidate_body = vec![BodyLineNoteRef {
                        line_index: p_idx,
                        height_px: page_body_lines_h + para_h,
                        footnotes: {
                            let mut all = page_footnotes.clone();
                            all.extend(para_footnotes.clone());
                            all
                        },
                    }];
                    let conv = converge_page_footnotes(
                        &candidate_body,
                        content_h,
                        &sec_def.footnote_shape,
                        carryover_fn.clone(),
                    );
                    let remaining_budget = content_y1 - conv.footnote_area_height_px;

                    if cur_y + para_h > remaining_budget + 0.5 && cur_y > content_y0 + 0.5 {
                        // Advance column or flush page (pushing referencing line + its footnotes together!)
                        if cur_col + 1 < col_geom.count() && para_footnotes.is_empty() {
                            cur_col += 1;
                            cur_y = col_band_top_y;
                        } else {
                            flush_page_end(
                                &mut paint_doc,
                                cur_page_idx,
                                &col_geom,
                                &active_col_def.separator_line,
                                col_band_top_y,
                                col_band_bottom_y,
                                &mut page_footnotes,
                                page_starts_with_cont,
                            );
                            auto_nums.page += 1;
                            page_in_section += 1;
                            cur_page_idx = push_blank_v2_page(
                                &mut paint_doc,
                                &mut page_meta,
                                s_idx,
                                page_in_section,
                                auto_nums.page,
                                pd,
                                active_page_num_pos.clone(),
                            );
                            note_counters.on_new_page(&sec_def.footnote_shape);
                            line_num_state.on_new_page(sec_def.line_number_shape);
                            col_geom = ColumnGeometry::from_col_def(
                                &active_col_def,
                                content_x0,
                                content_w,
                                cur_page_idx,
                            );
                            cur_col = 0;
                            cur_y = content_y0;
                            col_band_top_y = content_y0;
                            col_band_bottom_y = content_y0;
                            float_engine = FloatPlacementEngine::new();
                            page_body_lines_h = 0.0;
                            page_starts_with_cont = carryover_fn.is_some();
                        }
                    }

                    // Re-converge if newly placed on fresh page with large footnote(s) -> splits cleanly!
                    if !para_footnotes.is_empty() || carryover_fn.is_some() {
                        let fresh_body = vec![BodyLineNoteRef {
                            line_index: p_idx,
                            height_px: para_h,
                            footnotes: para_footnotes.clone(),
                        }];
                        let placed_conv = converge_page_footnotes(
                            &fresh_body,
                            (content_y1 - cur_y).max(24.0),
                            &sec_def.footnote_shape,
                            carryover_fn.take(),
                        );
                        page_footnotes.extend(placed_conv.placed_notes);
                        carryover_fn = placed_conv.carryover_to_next_page;
                        if placed_conv.starts_with_continuation {
                            page_starts_with_cont = true;
                        }
                    }

                    let draw_span = col_geom.col(cur_col);
                    let final_ts = if (draw_span.x_px - span.x_px).abs() > 0.5
                        || (draw_span.width_px - span.width_px).abs() > 0.5
                    {
                        typeset_paragraph(
                            &effective_para,
                            &ts_ctx,
                            &[(draw_span.x_px, draw_span.width_px)],
                        )
                    } else {
                        ts
                    };
                    emit_typeset_paragraph_into_page(
                        &final_ts,
                        &effective_para,
                        s_idx,
                        p_idx,
                        cur_page_idx,
                        cur_y,
                        draw_span.x_px,
                        doc_info,
                        sec_def.line_number_shape,
                        &mut line_num_state,
                        &mut paint_doc,
                    );
                    cur_y += final_ts.total_height_px.max(14.0);
                    page_body_lines_h += final_ts.total_height_px.max(14.0);
                    col_band_bottom_y = col_band_bottom_y.max(cur_y);
                }
            }

            // 6. Emit embedded objects (Equations, Charts, Pictures, EMFs, Shapes, TextBoxes, Tables)
            for run in &para.runs {
                let Some(ref ctrl) = run.control else {
                    continue;
                };
                let draw_span = col_geom.col(cur_col);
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
                        paint_doc.pages[cur_page_idx]
                            .tree
                            .push_node(PaintPlane::FlowContent, eq_node);
                        cur_y += eq_box.height.max(12.0) + 4.0;
                        col_band_bottom_y = col_band_bottom_y.max(cur_y);
                    }
                    InlineControl::Chart(chart) => {
                        let w = chart.width.to_px().min(draw_span.width_px).max(120.0);
                        let h = chart.height.to_px().max(80.0);
                        let model = ExtendedChart::from_chart_object(chart).to_chart_model();
                        let ops = ooxml_chart::render_chart_to_paint_commands(
                            &model,
                            draw_span.x_px,
                            cur_y,
                            w,
                            h,
                        );
                        let cmds = paint_ops_to_commands(&ops);
                        paint_doc.pages[cur_page_idx].tree.push_node(
                            PaintPlane::FlowContent,
                            LayerNode::semantic_group(
                                SemanticRole::Chart,
                                vec![LayerNode::leaf(cmds)],
                            ),
                        );
                        cur_y += h + 6.0;
                        col_band_bottom_y = col_band_bottom_y.max(cur_y);
                    }
                    InlineControl::Picture(pic) => {
                        let raw_w = pic.width.to_px().max(24.0);
                        let raw_h = pic.height.to_px().max(24.0);
                        let (w, h) = if raw_w > draw_span.width_px {
                            let scale = draw_span.width_px / raw_w;
                            (draw_span.width_px, (raw_h * scale).max(16.0))
                        } else {
                            (raw_w, raw_h)
                        };
                        let payload = doc_info
                            .bin_data
                            .iter()
                            .find(|b| b.id == pic.bin_item_id)
                            .map(|b| b.data.as_slice());

                        let (px, py, target_plane) = if pic.treat_as_char {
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
                                text_flow: crate::model::TextFlowSide::BothSides,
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
                        paint_doc.pages[cur_page_idx]
                            .tree
                            .push_node(target_plane, node);
                        if pic.treat_as_char || pic.wrap_mode == TextWrapMode::TopAndBottom {
                            cur_y = (py + h + 4.0).max(cur_y);
                            col_band_bottom_y = col_band_bottom_y.max(cur_y);
                        }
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
                            paint_doc.pages[cur_page_idx].tree.push_node(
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
                            id: p_idx as u32,
                            width: w,
                            height: h,
                            horz_rel_to: HorzRelTo::Column,
                            vert_rel_to: VertRelTo::Para,
                            horz_align: HorzObjAlign::Left,
                            vert_align: VertObjAlign::Top,
                            horz_offset: sh.x_offset.to_px(),
                            vert_offset: sh.y_offset.to_px(),
                            wrap_mode: FloatWrapMode::from(sh.wrap_mode),
                            text_flow: crate::model::TextFlowSide::BothSides,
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
                            crate::model::ShapeKind::Ellipse | crate::model::ShapeKind::Arc => {
                                cmds.push(PaintCommand::DrawEllipse {
                                    cx: r.x + r.width * 0.5,
                                    cy: r.y + r.height * 0.5,
                                    rx: r.width * 0.5,
                                    ry: r.height * 0.5,
                                    fill: sh
                                        .fill_color
                                        .map(|c| PaintBrush::Solid(PaintColor::from(c))),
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
                                    border_style: crate::paint::BorderLineStyle::Solid,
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
                        paint_doc.pages[cur_page_idx].tree.push_node(
                            res.float_box.paint_plane(),
                            LayerNode::semantic_group(
                                SemanticRole::Shape,
                                vec![LayerNode::leaf(cmds)],
                            ),
                        );
                        if sh.treat_as_char || sh.wrap_mode == TextWrapMode::TopAndBottom {
                            cur_y = (r.y + r.height + 4.0).max(cur_y);
                            col_band_bottom_y = col_band_bottom_y.max(cur_y);
                        }
                    }
                    InlineControl::TextBox(tb) => {
                        let w = tb.width.to_px().min(draw_span.width_px).max(40.0);
                        let h = tb.height.to_px().max(28.0);
                        let bx = draw_span.x_px;
                        let by = cur_y;
                        let rect = RectPx {
                            x: bx,
                            y: by,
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
                            let arena_cell = std::cell::RefCell::new(&mut paint_doc.resources);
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
                        let mut inner_y = by + 6.0;
                        let inner_w = (w - 12.0).max(16.0);
                        let mut inner_cmds = Vec::new();
                        for cp in &tb.paragraphs {
                            let cts = typeset_paragraph(cp, &ts_ctx, &[(bx + 6.0, inner_w)]);
                            for line in &cts.lines {
                                inner_cmds
                                    .extend(emit_typeset_line_commands(line, inner_y, doc_info));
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
                        paint_doc.pages[cur_page_idx].tree.push_node(
                            FloatWrapMode::from(tb.wrap_mode).paint_plane(),
                            LayerNode::semantic_group(SemanticRole::Shape, children),
                        );
                        if tb.treat_as_char || tb.wrap_mode == TextWrapMode::TopAndBottom {
                            cur_y = (by + h + 6.0).max(cur_y);
                            col_band_bottom_y = col_band_bottom_y.max(cur_y);
                        }
                    }
                    InlineControl::Table(tbl) => {
                        // Prefer matching `RichTable` from `lossless.rich_tables` if present!
                        if let Some(rt) = lossless.rich_tables.get(&tbl.id) {
                            let next_y = emit_rich_table_v2(
                                rt,
                                doc_info,
                                Some(doc_info_ext),
                                &ts_ctx,
                                draw_span.x_px,
                                cur_y,
                                draw_span.width_px,
                                content_y0,
                                content_y1,
                                cur_page_idx,
                                &mut paint_doc,
                            );
                            cur_y = next_y;
                            col_band_bottom_y = col_band_bottom_y.max(cur_y);
                        } else {
                            let (new_page_idx, next_y) = emit_table_v2(
                                tbl,
                                doc_info,
                                Some(doc_info_ext),
                                &ts_ctx,
                                draw_span.x_px,
                                cur_y,
                                draw_span.width_px,
                                content_y0,
                                content_y1,
                                cur_page_idx,
                                s_idx,
                                &mut page_in_section,
                                &mut auto_nums,
                                pd,
                                &active_page_num_pos,
                                &mut page_meta,
                                &mut paint_doc,
                            );
                            cur_page_idx = new_page_idx;
                            cur_y = next_y;
                            col_band_bottom_y = col_band_bottom_y.max(cur_y);
                        }
                    }
                    _ => {}
                }
            }
        }

        // Flush remaining footnotes and any carryover continuation pages for this section
        flush_page_end(
            &mut paint_doc,
            cur_page_idx,
            &col_geom,
            &active_col_def.separator_line,
            col_band_top_y,
            col_band_bottom_y,
            &mut page_footnotes,
            page_starts_with_cont,
        );
        while let Some(co) = carryover_fn.take() {
            auto_nums.page += 1;
            page_in_section += 1;
            cur_page_idx = push_blank_v2_page(
                &mut paint_doc,
                &mut page_meta,
                s_idx,
                page_in_section,
                auto_nums.page,
                pd,
                active_page_num_pos.clone(),
            );
            let conv = converge_page_footnotes(&[], content_h, &sec_def.footnote_shape, Some(co));
            let fn_nodes = emit_page_footnotes(
                &conv.placed_notes,
                &sec_def.footnote_shape,
                &col_geom,
                content_y1,
                true,
            );
            for node in fn_nodes {
                paint_doc.pages[cur_page_idx]
                    .tree
                    .push_node(PaintPlane::FlowContent, node);
            }
            carryover_fn = conv.carryover_to_next_page;
        }

        // Flush EndOfSection endnotes
        if endnote_collector.should_flush_at_section_end(&sec_def.endnote_shape) {
            let drained = endnote_collector.drain_all();
            let blocks = emit_endnotes_paginated(
                &drained,
                &sec_def.endnote_shape,
                content_x0,
                content_w,
                (cur_y + 12.0).min(content_y1),
                content_y0,
                content_y1,
            );
            for (bi, blk) in blocks.into_iter().enumerate() {
                if bi > 0 || blk.is_continuation {
                    auto_nums.page += 1;
                    page_in_section += 1;
                    cur_page_idx = push_blank_v2_page(
                        &mut paint_doc,
                        &mut page_meta,
                        s_idx,
                        page_in_section,
                        auto_nums.page,
                        pd,
                        active_page_num_pos.clone(),
                    );
                }
                paint_doc.pages[cur_page_idx]
                    .tree
                    .push_node(PaintPlane::FlowContent, blk.node);
            }
        }

        section_defs.push(sec_def);
    }

    // Ensure at least one page exists
    if paint_doc.pages.is_empty() {
        let pd = PageDef::default();
        push_blank_v2_page(&mut paint_doc, &mut page_meta, 0, 0, 1, pd, None);
        section_defs.push(SectionDef::default());
    }

    // Flush remaining EndOfDocument endnotes on the final section's geometry
    if !endnote_collector.is_empty() {
        let last_s_idx = section_defs.len().saturating_sub(1);
        let last_def = &section_defs[last_s_idx];
        let pd = last_def.page_def.page;
        let content_x0 = pd.margins.left.to_px() + pd.gutter.to_px();
        let content_y0 = pd.content_top().to_px();
        let content_y1 = pd.content_bottom().to_px();
        let content_w = pd.content_width().to_px().max(40.0);
        let drained = endnote_collector.drain_all();
        let blocks = emit_endnotes_paginated(
            &drained,
            &last_def.endnote_shape,
            content_x0,
            content_w,
            content_y0,
            content_y0,
            content_y1,
        );
        for blk in blocks {
            auto_nums.page += 1;
            let page_in_sec = page_meta.len();
            let pidx = push_blank_v2_page(
                &mut paint_doc,
                &mut page_meta,
                last_s_idx,
                page_in_sec,
                auto_nums.page,
                pd,
                None,
            );
            paint_doc.pages[pidx]
                .tree
                .push_node(PaintPlane::FlowContent, blk.node);
        }
    }

    // ── Pass 2 Finalize: TotalPage, Bookmarks, Links, Furniture (Borders, Watermarks, Masters, Headers/Footers, PageNums, Memos) ──
    let total_pages = paint_doc.pages.len();
    auto_nums.total_pages = total_pages.max(1) as u32;
    let total_pages_u32 = auto_nums.total_pages;

    // 1. Hierarchical bookmark outline tree from headings (fallback to named destinations)
    paint_doc.bookmarks = build_bookmark_outline_tree(&flat_headings, &named_dests);

    // 2. Resolve pending URI & internal bookmark `/GoTo` link annotations
    for pl in pending_links {
        if pl.page_idx >= total_pages {
            continue;
        }
        let trimmed = pl.raw_target.trim();
        let target = if let Some(bname) = trimmed.strip_prefix('#') {
            if let Some(&(dest_page, dx, dy)) = named_dests.get(bname) {
                LinkTarget::InternalDest {
                    page: dest_page.min(total_pages.saturating_sub(1)),
                    x: dx,
                    y: dy,
                }
            } else {
                LinkTarget::Uri(trimmed.to_string())
            }
        } else if let Some(&(dest_page, dx, dy)) = named_dests.get(trimmed) {
            LinkTarget::InternalDest {
                page: dest_page.min(total_pages.saturating_sub(1)),
                x: dx,
                y: dy,
            }
        } else if is_safe_uri_str(trimmed) {
            LinkTarget::Uri(trimmed.to_string())
        } else {
            continue;
        };

        let annot = LinkAnnotation {
            rect: pl.rect,
            target,
            title: pl.title,
        };
        paint_doc.pages[pl.page_idx].links.push(annot.clone());
        paint_doc.pages[pl.page_idx].tree.links.push(annot);
    }

    // 3. Emit per-page furniture onto all 4 planes
    for (pidx, meta) in page_meta.iter().enumerate() {
        let sec_def = &section_defs[meta.section_idx];
        let pd = &meta.page_def;
        let hiding = effective_page_hiding(sec_def, meta.page_in_section, meta.hiding_override);
        let content_x0 = pd.margins.left.to_px() + pd.gutter.to_px();
        let content_y0 = pd.content_top().to_px();
        let content_y1 = pd.content_bottom().to_px();
        let content_w = pd.content_width().to_px().max(40.0);
        let page_w = pd.effective_width().to_px().max(1.0);
        let page_h = pd.effective_height().to_px().max(1.0);

        // PageBorderFill (MasterBackground, z_order = -10)
        if let Some(pbf_node) = emit_page_border_fill(
            sec_def,
            pidx,
            hiding,
            doc_info,
            Some(doc_info_ext),
            &mut paint_doc.resources,
        ) {
            paint_doc.pages[pidx]
                .tree
                .push_node(PaintPlane::MasterBackground, pbf_node);
        }

        // WatermarkSpec (MasterBackground or PageForeground)
        if let Some(ref wm) = sec_def.watermark
            && let Some((wm_plane, wm_node)) =
                emit_watermark(wm, pd, doc_info, &mut paint_doc.resources)
        {
            paint_doc.pages[pidx].tree.push_node(wm_plane, wm_node);
        }

        // MasterPages (BehindText -> MasterBackground vs master_front -> PageForeground)
        let active_masters =
            select_master_pages_for_page(&sec_def.master_pages, pidx, total_pages, hiding);
        for (mi, mp) in active_masters.into_iter().enumerate() {
            let mut my = content_y0;
            let mut m_cmds = Vec::new();
            for p in &mp.paragraphs {
                let ts = typeset_paragraph(p, &ts_ctx, &[(content_x0, content_w)]);
                for line in &ts.lines {
                    m_cmds.extend(emit_typeset_line_commands(line, my, doc_info));
                }
                my += ts.total_height_px.max(14.0);
            }
            if !m_cmds.is_empty() {
                let plane = master_page_paint_plane(mp);
                paint_doc.pages[pidx].tree.push_node(
                    plane,
                    LayerNode::Group {
                        transform: None,
                        clip: None,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        isolation: false,
                        metadata: Some(GroupMetadata {
                            role: None,
                            id: Some(format!("master-page-{mi}")),
                            label: Some(if mp.master_front {
                                "master-front".to_string()
                            } else {
                                "master-behind-text".to_string()
                            }),
                            z_order: if mp.master_front { 10 } else { 1 },
                            editor_only: false,
                        }),
                        children: vec![LayerNode::leaf(m_cmds)],
                    },
                );
            }
        }

        // Header (specific Even/Odd overrides Both)
        if let Some(hdr) = select_header_for_page(&sec_def.headers, pidx, hiding) {
            let mut hy = pd.margins.top.to_px();
            let mut h_cmds = Vec::new();
            for p in &hdr.paragraphs {
                let resolved_p =
                    substitute_page_tokens_in_para(p, meta.page_number, total_pages_u32);
                let ts = typeset_paragraph(&resolved_p, &ts_ctx, &[(content_x0, content_w)]);
                for line in &ts.lines {
                    h_cmds.extend(emit_typeset_line_commands(line, hy, doc_info));
                }
                hy += ts.total_height_px.max(14.0);
            }
            if !h_cmds.is_empty() {
                paint_doc.pages[pidx].tree.push_node(
                    PaintPlane::FlowContent,
                    LayerNode::semantic_group(SemanticRole::Header, vec![LayerNode::leaf(h_cmds)]),
                );
            }
        }

        // Footer (specific Even/Odd overrides Both)
        if let Some(ftr) = select_footer_for_page(&sec_def.footers, pidx, hiding) {
            let mut fy =
                (content_y1 + 6.0).min((page_h - pd.margins.bottom.to_px() - 16.0).max(content_y1));
            let mut f_cmds = Vec::new();
            for p in &ftr.paragraphs {
                let resolved_p =
                    substitute_page_tokens_in_para(p, meta.page_number, total_pages_u32);
                let ts = typeset_paragraph(&resolved_p, &ts_ctx, &[(content_x0, content_w)]);
                for line in &ts.lines {
                    f_cmds.extend(emit_typeset_line_commands(line, fy, doc_info));
                }
                fy += ts.total_height_px.max(14.0);
            }
            if !f_cmds.is_empty() {
                paint_doc.pages[pidx].tree.push_node(
                    PaintPlane::FlowContent,
                    LayerNode::semantic_group(SemanticRole::Footer, vec![LayerNode::leaf(f_cmds)]),
                );
            }
        }

        // PageNumPos (PageForeground, suppressed by hide_page_num)
        if let Some(ref pnp) = meta.page_num_pos
            && let Some(cmd) = emit_page_num_pos(pnp, meta.page_number, pidx, pd, hiding)
        {
            paint_doc.pages[pidx]
                .tree
                .push_command(PaintPlane::PageForeground, cmd);
        }

        // Margin Memo Callout Balloons (PageForeground, suppressed in Print mode)
        if !meta.memos.is_empty() {
            let inputs: Vec<MemoCalloutInput<'_>> = meta
                .memos
                .iter()
                .map(|(m, r)| MemoCalloutInput {
                    memo: m,
                    anchor_rect: *r,
                })
                .collect();
            let (_, memo_node) = layout_and_emit_memo_balloons(
                &inputs,
                page_w,
                content_x0 + content_w,
                content_y0,
                Some(doc_info_ext),
                profile,
                false,
            );
            if let Some(node) = memo_node {
                paint_doc.pages[pidx]
                    .tree
                    .push_node(PaintPlane::PageForeground, node);
            }
        }
    }

    paint_doc
}

// ── Internal Paint IR v2 Helpers ─────────────────────────────────────────────

fn resolve_effective_section_def(
    lossless: &DocumentLossless,
    sec: &Section,
    s_idx: usize,
) -> SectionDef {
    let mut def = lossless
        .section_defs
        .get(&s_idx)
        .cloned()
        .unwrap_or_else(|| SectionDef {
            page_def: crate::model::RichPageDef {
                page: sec.page_def,
                ..Default::default()
            },
            col_def: crate::model::ColDef::from(sec.column_def),
            text_direction: sec.vertical_mode,
            ..SectionDef::default()
        });
    if def.headers.is_empty() && !sec.headers.is_empty() {
        def.headers = sec.headers.iter().map(RichHeaderFooter::from).collect();
    }
    if def.footers.is_empty() && !sec.footers.is_empty() {
        def.footers = sec.footers.iter().map(RichHeaderFooter::from).collect();
    }
    if def.master_pages.is_empty() && !sec.master_pages.is_empty() {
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
    def
}

fn push_blank_v2_page(
    paint_doc: &mut PaintDocument,
    page_meta: &mut Vec<PageFurnitureMeta>,
    section_idx: usize,
    page_in_section: usize,
    page_number: u32,
    pd: PageDef,
    page_num_pos: Option<PageNumPos>,
) -> usize {
    let idx = paint_doc.pages.len();
    let page = PaintPage::new(
        idx,
        pd.effective_width().to_px().max(1.0),
        pd.effective_height().to_px().max(1.0),
    );
    paint_doc.add_page(page);
    page_meta.push(PageFurnitureMeta {
        section_idx,
        page_in_section,
        page_number,
        page_def: pd,
        hiding_override: None,
        page_num_pos,
        memos: Vec::new(),
    });
    idx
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
    col_x0: f64,
    col_w: f64,
    para_y: f64,
) -> AnchorContext {
    let col_rect = RectPx {
        x: col_x0,
        y: content_y0,
        width: col_w,
        height: content_h,
    };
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
        column_rect: col_rect,
        para_rect: RectPx {
            x: col_x0,
            y: para_y,
            width: col_w,
            height: 20.0,
        },
        char_rect: RectPx {
            x: col_x0,
            y: para_y,
            width: 0.0,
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

fn filter_para_for_profile(para: &Paragraph, profile: RenderProfile) -> Paragraph {
    if profile == RenderProfile::Screen {
        return para.clone();
    }
    let mut filtered = para.clone();
    filtered.runs.retain(|r| match &r.control {
        Some(InlineControl::Field(f)) => !should_suppress_clickhere_field(f, profile),
        _ => true,
    });
    filtered
}

fn substitute_page_tokens_in_para(para: &Paragraph, page_num: u32, total_pages: u32) -> Paragraph {
    let mut out = para.clone();
    for run in &mut out.runs {
        if run.text.contains("{PAGE}") {
            run.text = run.text.replace("{PAGE}", &page_num.to_string());
        }
        if run.text.contains("{NUMPAGES}") {
            run.text = run.text.replace("{NUMPAGES}", &total_pages.to_string());
        }
        if let Some(InlineControl::Field(ref mut f)) = run.control
            && f.kind == FieldKind::PageNum
        {
            f.text = page_num.to_string();
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn emit_typeset_paragraph_into_page(
    ts: &typeset::TypesetParagraph,
    _para: &Paragraph,
    section_idx: usize,
    para_idx: usize,
    page_idx: usize,
    origin_y: f64,
    col_x0: f64,
    doc_info: &DocInfo,
    line_num_shape: Option<crate::model::LineNumberShape>,
    line_num_state: &mut LineNumberState,
    paint_doc: &mut PaintDocument,
) {
    let total_lines = ts.lines.len();
    let mut para_cmds = Vec::new();
    let mut running_char_off = 0usize;

    for (line_idx, line) in ts.lines.iter().enumerate() {
        let baseline_y = origin_y + line.anchor.vpos_px + line.anchor.baseline_distance_px;

        // Emit margin line number into PageForeground when enabled
        if let Some(ln) = line_num_state.next_line(line_num_shape)
            && let Some(shape) = line_num_shape
        {
            let ln_cmd = emit_line_number_command(ln, col_x0, baseline_y, shape);
            paint_doc.pages[page_idx]
                .tree
                .push_command(PaintPlane::PageForeground, ln_cmd);
        }

        let mut cmds = emit_typeset_line_commands(line, origin_y, doc_info);
        let is_last_line = line_idx + 1 == total_lines;
        let draw_text_count = cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::DrawText { .. }))
            .count();
        let mut seen_dt = 0usize;

        for cmd in &mut cmds {
            if let PaintCommand::DrawText {
                x,
                y,
                text,
                font_size_px,
                width_px,
                source_id,
                ..
            } = cmd
            {
                seen_dt += 1;
                let char_len = text.chars().count();
                let ascent = (*font_size_px * 0.82).max(1.0);
                let height = (*font_size_px * 1.15).max(1.0);
                let top_y = (*y - ascent).max(0.0);
                let sid = paint_doc.text_sources.push_box(VisualGlyphBox {
                    id: crate::paint::TextSourceId(0),
                    page_idx,
                    x: *x,
                    y: top_y,
                    width: (*width_px).max(0.0),
                    height,
                    baseline_y: *y,
                    text: text.clone(),
                    logical_start: LogicalPos::new(section_idx, para_idx, running_char_off),
                    char_len,
                    char_offsets_x: None,
                    is_rtl: line.bidi_has_rtl,
                    ends_line: seen_dt == draw_text_count,
                    ends_paragraph: is_last_line && seen_dt == draw_text_count,
                });
                *source_id = Some(sid);
                running_char_off += char_len;
            }
        }
        para_cmds.extend(cmds);
    }

    if !para_cmds.is_empty() {
        paint_doc.pages[page_idx].tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::semantic_group(SemanticRole::Paragraph, vec![LayerNode::leaf(para_cmds)]),
        );
    }
}

fn measure_footnote_object(
    fn_obj: &FootnoteObject,
    source_col: usize,
    col_width_px: f64,
    sec_def: &SectionDef,
    counters: &mut NoteCounterState,
    doc_info: &DocInfo,
    ts_ctx: &TypesetContext<'_>,
) -> MeasuredNote {
    let (number, marker) = if fn_obj.is_endnote {
        counters.next_endnote(&sec_def.endnote_shape)
    } else {
        counters.next_footnote(&sec_def.footnote_shape)
    };

    let mut lines = Vec::new();
    let note_w = col_width_px.max(60.0);
    for (pi, p) in fn_obj.paragraphs.iter().enumerate() {
        let mut p_copy = p.clone();
        if pi == 0 {
            let prefix = format!("{marker} ");
            if let Some(first_run) = p_copy.runs.first_mut() {
                first_run.text = format!("{prefix}{}", first_run.text);
            } else {
                p_copy.runs.push(crate::model::Run::text(0, prefix));
            }
        }
        let ts = typeset_paragraph(&p_copy, ts_ctx, &[(0.0, note_w)]);
        if ts.lines.is_empty() {
            let txt = p_copy.plain_text();
            lines.push(MeasuredNoteLine::simple_text(
                txt,
                "'Noto Serif KR', serif",
                9.5,
                PaintColor::rgb(51, 65, 85),
                note_w,
                14.0,
            ));
        } else {
            for line in &ts.lines {
                let cmds = emit_typeset_line_commands(line, -line.anchor.vpos_px, doc_info);
                let txt: String = line
                    .broken
                    .clusters
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect();
                let lh = (line.anchor.line_height_px + line.anchor.line_spacing_px).max(12.0);
                lines.push(MeasuredNoteLine {
                    height_px: lh,
                    text: txt,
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
            PaintColor::rgb(51, 65, 85),
            note_w,
            14.0,
        ));
    }
    MeasuredNote {
        number,
        marker,
        is_endnote: fn_obj.is_endnote,
        source_col,
        lines,
    }
}

fn extract_hyperlink_url(command: &str) -> String {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    {
        let _ = rest;
        return trimmed
            .split([';', ' '])
            .next()
            .unwrap_or(trimmed)
            .to_string();
    }
    for part in trimmed.split(';') {
        let p = part.trim().replace("\\:", ":");
        if p.starts_with("http://")
            || p.starts_with("https://")
            || p.starts_with("mailto:")
            || p.starts_with('#')
        {
            return p;
        }
    }
    trimmed.split(';').next().unwrap_or("").trim().to_string()
}

fn build_bookmark_outline_tree(
    flat_headings: &[(u8, String, usize, f64)],
    named_dests: &BTreeMap<String, (usize, f64, f64)>,
) -> Vec<BookmarkNode> {
    if flat_headings.is_empty() {
        return named_dests
            .iter()
            .map(|(name, &(page, _x, y))| BookmarkNode::new(name.clone(), page, y))
            .collect();
    }

    let mut roots: Vec<BookmarkNode> = Vec::new();
    let mut stack: Vec<(u8, BookmarkNode)> = Vec::new();

    for (lvl, title, page, y) in flat_headings {
        let node = BookmarkNode::new(title.clone(), *page, *y);
        while stack.last().is_some_and(|&(top_lvl, _)| top_lvl >= *lvl) {
            let Some((_, finished)) = stack.pop() else {
                break;
            };
            if let Some((_, parent)) = stack.last_mut() {
                parent.children.push(finished);
            } else {
                roots.push(finished);
            }
        }
        stack.push((*lvl, node));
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

/// Lay out & emit a legacy [`Table`] through `crate::renderer::table_layout` (with 18 border styles,
/// fills, cell rotation, nested tables, `CellBreak`/`RowBreak`, and `repeat_header`) into Paint IR v2!
#[allow(clippy::too_many_arguments)]
fn emit_table_v2(
    tbl: &Table,
    doc_info: &DocInfo,
    doc_info_ext: Option<&DocInfoExt>,
    ts_ctx: &TypesetContext<'_>,
    origin_x: f64,
    origin_y: f64,
    avail_w: f64,
    content_y0: f64,
    content_y1: f64,
    cur_page_idx: usize,
    section_idx: usize,
    page_in_section: &mut usize,
    auto_nums: &mut AutoNumCounters,
    pd: PageDef,
    page_num_pos: &Option<PageNumPos>,
    page_meta: &mut Vec<PageFurnitureMeta>,
    paint_doc: &mut PaintDocument,
) -> (usize, f64) {
    if tbl.rows.is_empty() {
        return (cur_page_idx, origin_y);
    }

    // Measure intrinsic content metrics for each cell in grid order
    let mut cell_metrics = Vec::new();
    let mut cell_lines = Vec::new();
    let mut cell_paras_list: Vec<&[Paragraph]> = Vec::new();
    for row in &tbl.rows {
        for cell in &row.cells {
            let cw = (cell.width.to_px() - cell.margin.left.to_px() - cell.margin.right.to_px())
                .max(20.0);
            let mut h = 0.0f64;
            let mut lh_vec = Vec::new();
            for p in &cell.paragraphs {
                let ts = typeset_paragraph(p, ts_ctx, &[(0.0, cw)]);
                for l in &ts.lines {
                    let lh = (l.anchor.line_height_px + l.anchor.line_spacing_px).max(12.0);
                    lh_vec.push(lh);
                    h += lh;
                }
                if ts.lines.is_empty() {
                    lh_vec.push(14.0);
                    h += 14.0;
                }
            }
            cell_metrics.push(CellContentMetrics { content_height: h });
            cell_lines.push(CellLineSlice::new(lh_vec));
            cell_paras_list.push(&cell.paragraphs);
        }
    }

    let intrinsic: Vec<ColumnWidthConstraint> = Vec::new();
    let Ok(pos_tbl) = layout_table(
        tbl,
        0,
        &intrinsic,
        &cell_metrics,
        avail_w,
        ColumnSizingMode::FitContainer,
        RowHeightDistribution::Proportional,
    ) else {
        return (cur_page_idx, origin_y);
    };

    let split_cfg = SplitConfig {
        break_mode: CellBreakMode::from(tbl.page_break),
        repeat_header: tbl.repeat_header,
        first_page_available_height: (content_y1 - origin_y).max(20.0),
        continuation_page_height: (content_y1 - content_y0).max(40.0),
        row_break_split_straddling_spans: true,
        close_split_borders: false,
        max_header_page_ratio: 0.5,
    };
    let split_res = split_table_across_pages(&pos_tbl, &cell_lines, &split_cfg);

    let mut page_idx = cur_page_idx;
    let mut cur_y = origin_y;

    for (si, slice) in split_res.slices.iter().enumerate() {
        if (si == 0 && slice.pushed_to_next_page && cur_y > content_y0 + 0.5) || si > 0 {
            auto_nums.page += 1;
            *page_in_section += 1;
            page_idx = push_blank_v2_page(
                paint_doc,
                page_meta,
                section_idx,
                *page_in_section,
                auto_nums.page,
                pd,
                page_num_pos.clone(),
            );
            cur_y = content_y0;
        }

        let node = paint_table_slice_v2(
            &pos_tbl,
            slice,
            &cell_paras_list,
            tbl.border_fill_id,
            origin_x,
            cur_y,
            doc_info,
            doc_info_ext,
            ts_ctx,
            &mut paint_doc.resources,
            0,
        );
        paint_doc.pages[page_idx]
            .tree
            .push_node(PaintPlane::FlowContent, node);
        cur_y += slice.total_height;
    }

    (page_idx, cur_y + tbl.outer_margin.bottom.to_px())
}

/// Lay out & emit a lossless [`RichTable`] through `crate::renderer::table_layout` into Paint IR v2.
#[allow(clippy::too_many_arguments)]
fn emit_rich_table_v2(
    tbl: &RichTable,
    doc_info: &DocInfo,
    doc_info_ext: Option<&DocInfoExt>,
    ts_ctx: &TypesetContext<'_>,
    origin_x: f64,
    origin_y: f64,
    avail_w: f64,
    _content_y0: f64,
    _content_y1: f64,
    page_idx: usize,
    paint_doc: &mut PaintDocument,
) -> f64 {
    if tbl.rows.is_empty() {
        return origin_y;
    }
    let mut cell_metrics = Vec::new();
    let mut cell_paras_list: Vec<&[Paragraph]> = Vec::new();
    for row in &tbl.rows {
        for rcell in row {
            let cw = (rcell.cell.width.to_px()
                - rcell.cell.margin.left.to_px()
                - rcell.cell.margin.right.to_px())
            .max(20.0);
            let mut h = 0.0f64;
            for p in &rcell.cell.paragraphs {
                let ts = typeset_paragraph(p, ts_ctx, &[(0.0, cw)]);
                h += ts.total_height_px.max(14.0);
            }
            cell_metrics.push(CellContentMetrics { content_height: h });
            cell_paras_list.push(&rcell.cell.paragraphs);
        }
    }
    let Ok(pos_tbl) = layout_rich_table(
        tbl,
        0,
        &[],
        &cell_metrics,
        avail_w,
        ColumnSizingMode::FitContainer,
        RowHeightDistribution::Proportional,
    ) else {
        return origin_y;
    };

    let tbf = resolve_rich_border_fill(tbl.border_fill_id, doc_info, doc_info_ext);
    let arena_cell = std::cell::RefCell::new(&mut paint_doc.resources);
    let mut cmds = paint_positioned_table(
        &pos_tbl,
        origin_x,
        origin_y,
        |bf_id| resolve_rich_border_fill(bf_id, doc_info, doc_info_ext),
        Some(&tbf),
        |bin_id| {
            let mut a = arena_cell.borrow_mut();
            resolve_bin_image_asset(bin_id, doc_info, &mut a)
        },
    );
    // Register any gradient brushes generated in table cells into ResourceArena
    {
        let mut a = arena_cell.borrow_mut();
        for cmd in &cmds {
            if let PaintCommand::FillRect { brush, .. } = cmd
                && matches!(
                    brush,
                    PaintBrush::LinearGradient { .. }
                        | PaintBrush::RadialGradient { .. }
                        | PaintBrush::ConicalGradient { .. }
                        | PaintBrush::SquareGradient { .. }
                )
            {
                a.insert_gradient(brush.clone());
            }
        }
    }
    let mut children = vec![LayerNode::leaf(std::mem::take(&mut cmds))];
    for entry in &pos_tbl.grid.cells {
        if let Some(paras) = cell_paras_list.get(entry.cell_index) {
            let tb = pos_tbl.cell_text_boxes[entry.cell_index];
            let valign = pos_tbl.cell_valign_offsets[entry.cell_index];
            let mut cy = origin_y + tb.content_rect.y + valign;
            let mut cell_cmds = Vec::new();
            for p in *paras {
                let ts = typeset_paragraph(
                    p,
                    ts_ctx,
                    &[(origin_x + tb.content_rect.x, tb.measure_width.max(12.0))],
                );
                for line in &ts.lines {
                    cell_cmds.extend(emit_typeset_line_commands(line, cy, doc_info));
                }
                cy += ts.total_height_px.max(12.0);
            }
            if !cell_cmds.is_empty() {
                children.push(LayerNode::semantic_group(
                    SemanticRole::Cell,
                    vec![LayerNode::leaf(cell_cmds)],
                ));
            }
        }
    }

    paint_doc.pages[page_idx].tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::semantic_group(SemanticRole::Table, children),
    );
    origin_y + pos_tbl.total_height + tbl.outer_margin.bottom.to_px()
}

#[allow(clippy::too_many_arguments)]
fn paint_table_slice_v2(
    pos_tbl: &PositionedTable,
    slice: &table_layout::TablePageSlice,
    cell_paras_list: &[&[Paragraph]],
    table_bf_id: u16,
    origin_x: f64,
    origin_y: f64,
    doc_info: &DocInfo,
    doc_info_ext: Option<&DocInfoExt>,
    ts_ctx: &TypesetContext<'_>,
    arena: &mut ResourceArena,
    depth: usize,
) -> LayerNode {
    // If single unsplit slice, use full `paint_positioned_table` (includes shared-edge precedence & diagonals!)
    if slice.slice_index == 0
        && slice.repeated_header_rows == 0
        && slice.row_range == (0..pos_tbl.grid.row_count)
        && slice
            .cells
            .iter()
            .all(|c| !c.is_continuation_head && !c.is_continuation_tail)
    {
        let tbf = resolve_rich_border_fill(table_bf_id, doc_info, doc_info_ext);
        let bg_and_borders = {
            let arena_cell = std::cell::RefCell::new(&mut *arena);
            let cmds = paint_positioned_table(
                pos_tbl,
                origin_x,
                origin_y,
                |bf_id| resolve_rich_border_fill(bf_id, doc_info, doc_info_ext),
                Some(&tbf),
                |bin_id| {
                    let mut a = arena_cell.borrow_mut();
                    resolve_bin_image_asset(bin_id, doc_info, &mut a)
                },
            );
            let mut a = arena_cell.borrow_mut();
            for cmd in &cmds {
                if let PaintCommand::FillRect { brush, .. } = cmd
                    && matches!(
                        brush,
                        PaintBrush::LinearGradient { .. }
                            | PaintBrush::RadialGradient { .. }
                            | PaintBrush::ConicalGradient { .. }
                            | PaintBrush::SquareGradient { .. }
                    )
                {
                    a.insert_gradient(brush.clone());
                }
            }
            cmds
        };

        let mut children = vec![LayerNode::leaf(bg_and_borders)];
        for entry in &pos_tbl.grid.cells {
            if let Some(paras) = cell_paras_list.get(entry.cell_index) {
                let tb = pos_tbl.cell_text_boxes[entry.cell_index];
                let valign = pos_tbl.cell_valign_offsets[entry.cell_index];
                let mut cy = origin_y + tb.content_rect.y + valign;
                let mut cell_children = Vec::new();
                for p in *paras {
                    let ts = typeset_paragraph(
                        p,
                        ts_ctx,
                        &[(origin_x + tb.content_rect.x, tb.measure_width.max(12.0))],
                    );
                    let mut p_cmds = Vec::new();
                    for line in &ts.lines {
                        p_cmds.extend(emit_typeset_line_commands(line, cy, doc_info));
                    }
                    if !p_cmds.is_empty() {
                        cell_children.push(LayerNode::leaf(p_cmds));
                    }
                    cy += ts.total_height_px.max(12.0);
                    // Nested table recursion (depth-guarded <= 8)
                    if depth < table_layout::MAX_NESTED_TABLE_DEPTH {
                        for nt in p.tables() {
                            if let Ok(npos) = layout_table(
                                nt,
                                depth + 1,
                                &[],
                                &[],
                                tb.measure_width.max(24.0),
                                ColumnSizingMode::FitContainer,
                                RowHeightDistribution::Proportional,
                            ) {
                                let n_paras: Vec<&[Paragraph]> = nt
                                    .rows
                                    .iter()
                                    .flat_map(|r| r.cells.iter().map(|c| c.paragraphs.as_slice()))
                                    .collect();
                                let nslice = split_table_across_pages(
                                    &npos,
                                    &[],
                                    &SplitConfig {
                                        break_mode: CellBreakMode::None,
                                        first_page_available_height: 10_000.0,
                                        continuation_page_height: 10_000.0,
                                        ..SplitConfig::default()
                                    },
                                );
                                if let Some(first_s) = nslice.slices.first() {
                                    let nnode = paint_table_slice_v2(
                                        &npos,
                                        first_s,
                                        &n_paras,
                                        nt.border_fill_id,
                                        origin_x + tb.content_rect.x,
                                        cy,
                                        doc_info,
                                        doc_info_ext,
                                        ts_ctx,
                                        arena,
                                        depth + 1,
                                    );
                                    cell_children.push(nnode);
                                    cy += npos.total_height;
                                }
                            }
                        }
                    }
                }
                if !cell_children.is_empty() {
                    children.push(LayerNode::semantic_group(SemanticRole::Cell, cell_children));
                }
            }
        }
        return LayerNode::semantic_group(SemanticRole::Table, children);
    }

    // Multi-page split fragment: render each fragment cell with its exact `local_rect`, `border_flags`, and clipped viewport!
    let mut children = Vec::new();
    for fcell in &slice.cells {
        let Some(entry) = pos_tbl.grid.cells.get(fcell.cell_index) else {
            continue;
        };
        let bf: RichBorderFill =
            resolve_rich_border_fill(entry.border_fill_id, doc_info, doc_info_ext);
        let rect = RectPx {
            x: origin_x + fcell.local_rect.x,
            y: origin_y + fcell.local_rect.y,
            width: fcell.local_rect.width,
            height: fcell.local_rect.height,
        };
        let mut cmds = Vec::new();
        {
            let arena_cell = std::cell::RefCell::new(&mut *arena);
            emit_fill_brush(
                rect,
                &bf.fill,
                &|bin_id| {
                    let mut a = arena_cell.borrow_mut();
                    resolve_bin_image_asset(bin_id, doc_info, &mut a)
                },
                &mut cmds,
            );
        }
        let x0 = rect.x;
        let y0 = rect.y;
        let x1 = rect.x + rect.width;
        let y1 = rect.y + rect.height;
        if fcell.border_flags.top && bf.top.style != BorderLineStyle::None {
            emit_border_edge_commands(x0, y0, x1, y0, bf.top, false, 0.25, &mut cmds);
        }
        if fcell.border_flags.bottom && bf.bottom.style != BorderLineStyle::None {
            emit_border_edge_commands(x0, y1, x1, y1, bf.bottom, true, 0.25, &mut cmds);
        }
        if fcell.border_flags.left && bf.left.style != BorderLineStyle::None {
            emit_border_edge_commands(x0, y0, x0, y1, bf.left, false, 0.25, &mut cmds);
        }
        if fcell.border_flags.right && bf.right.style != BorderLineStyle::None {
            emit_border_edge_commands(x1, y0, x1, y1, bf.right, true, 0.25, &mut cmds);
        }

        let mut cell_nodes = vec![LayerNode::leaf(cmds)];
        if let Some(paras) = cell_paras_list.get(fcell.cell_index) {
            let pad_l = entry.padding.left;
            let pad_t = entry.padding.top;
            let inner_w = (rect.width - pad_l - entry.padding.right).max(12.0);
            let mut cy = rect.y + pad_t - fcell.content_y_offset;
            let mut text_cmds = Vec::new();
            for p in *paras {
                let ts = typeset_paragraph(p, ts_ctx, &[(rect.x + pad_l, inner_w)]);
                for line in &ts.lines {
                    text_cmds.extend(emit_typeset_line_commands(line, cy, doc_info));
                }
                cy += ts.total_height_px.max(12.0);
            }
            if !text_cmds.is_empty() {
                cell_nodes.push(LayerNode::Clip {
                    shape: ClipShape::Rect(rect),
                    child: Box::new(LayerNode::leaf(text_cmds)),
                });
            }
        }
        children.push(LayerNode::semantic_group(SemanticRole::Cell, cell_nodes));
    }

    let _ = detect_image_mime;
    LayerNode::semantic_group(SemanticRole::Table, children)
}
