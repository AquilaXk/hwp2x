//! Full `tategaki` Vertical Section Page Flow Engine (Spec §2.2.10).
//!
//! Elevates vertical writing into a first-class pagination axis in `LayoutEngineV2`:
//! - Lines (vertical columns) advance **right-to-left** (`cur_x` decreases from `content_right`
//!   toward `content_x0` by `line_height_px` / column pitch).
//! - Inline runs flow **top-to-bottom** inside each column.
//! - Multi-column vertical sections (`ColDef.count > 1`) partition the page into horizontal tiers
//!   stacked top-to-bottom.
//! - Automatic `VerticalRotateLatin` (90° CW Latin/numeric runs), `VerticalUprightLatin`, and
//!   `tate-chu-yoko` (`세로중가로`) upright horizontal clusters centered in 1 em.
//! - Dynamic vertical footnote placement anchored at the bottom of the active column/tier with
//!   separator rule and body height reservation (zero overlap!).
//! - Top-margin vertical line numbers honoring `LineNumberShape`.

use crate::model::{
    DocInfo, DocInfoExt, HeadingKind, InlineControl, LineNumberShape, Paragraph, ParagraphExt,
    RichInlineControl, Section, SectionDef, TrackChangeViewMode, VerticalTextMode,
};
use crate::paint::{
    BorderLineStyle, LayerNode, LogicalPos, PaintColor, PaintCommand, SemanticRole, StrokeStyle,
    VisualGlyphBox,
};
use crate::renderer::font_env::FontCategory;
use crate::renderer::layout_v2::compat::{
    CompatFlags, GridContainerScope, LineMetricsInput, compute_line_metrics,
};
use crate::renderer::layout_v2::cross_ref::{
    BookmarkLocation, CrossRefTable, TocEntry, substitute_paragraph_fields,
};
use crate::renderer::pagination::{
    LineNumberState, NoteCounterState, resolve_track_change_segments,
};
use crate::renderer::typeset::{
    VerticalLayoutConfig, VerticalSegment, emit_vertical_paint_commands, layout_vertical_segments,
};

/// Configuration for paginating a `tategaki` vertical section.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VerticalSectionConfig {
    pub mode: VerticalTextMode,
    pub page_width_px: f64,
    pub page_height_px: f64,
    pub content_x0: f64,
    pub content_y0: f64,
    pub content_w: f64,
    pub content_h: f64,
    /// Horizontal tiers stacked top-to-bottom (`ColDef.count.max(1)`).
    pub tier_count: usize,
    pub tier_gap_px: f64,
    pub auto_tate_chu_yoko_digits: bool,
    pub line_grid_pitch_px: f64,
    pub compat: CompatFlags,
}

impl VerticalSectionConfig {
    /// Derive vertical section geometry directly from a [`SectionDef`] and resolved [`CompatFlags`].
    pub fn from_section_def(sec_def: &SectionDef, compat: CompatFlags) -> Self {
        let pd = sec_def.page_def.page;
        let page_w = pd.effective_width().to_px().max(1.0);
        let page_h = pd.effective_height().to_px().max(1.0);
        let content_x0 = pd.margins.left.to_px() + pd.gutter.to_px();
        let content_y0 = pd.content_top().to_px();
        let content_y1 = pd.content_bottom().to_px();
        let content_w = pd.content_width().to_px().max(40.0);
        let content_h = (content_y1 - content_y0).max(40.0);
        let tier_count = usize::from(sec_def.col_def.count.max(1));
        let tier_gap_px = sec_def.col_def.gap.to_px().max(0.0);

        Self {
            mode: sec_def.text_direction,
            page_width_px: page_w,
            page_height_px: page_h,
            content_x0,
            content_y0,
            content_w,
            content_h,
            tier_count,
            tier_gap_px,
            auto_tate_chu_yoko_digits: true,
            line_grid_pitch_px: sec_def.line_grid.to_px().max(0.0),
            compat,
        }
    }

    /// Available height of a single horizontal tier in pixels.
    #[inline]
    pub fn tier_height_px(&self) -> f64 {
        let tiers = self.tier_count.max(1) as f64;
        let gaps = (self.tier_count.saturating_sub(1) as f64) * self.tier_gap_px;
        ((self.content_h - gaps) / tiers).max(32.0)
    }

    /// Top Y coordinate of `tier_idx` (`0..tier_count`).
    #[inline]
    pub fn tier_top_y(&self, tier_idx: usize) -> f64 {
        self.content_y0 + (tier_idx as f64) * (self.tier_height_px() + self.tier_gap_px)
    }
}

/// Measured vertical footnote placed at the bottom of a vertical column/tier.
#[derive(Debug, Clone)]
struct VerticalFootnoteItem {
    marker: String,
    text: String,
    anchor_center_x: f64,
    tier_idx: usize,
    height_px: f64,
}

/// Complete rendered output for a single page produced by [`layout_vertical_section`].
#[derive(Debug, Clone)]
pub struct VerticalPageOutput {
    pub page_index: usize,
    pub page_in_section: usize,
    pub page_number: u32,
    pub first_para_idx: usize,
    pub next_para_idx: usize,
    pub body_nodes: Vec<LayerNode>,
    pub footnote_nodes: Vec<LayerNode>,
    pub line_number_nodes: Vec<LayerNode>,
    pub glyph_boxes: Vec<VisualGlyphBox>,
    pub columns_emitted: usize,
    pub footnotes_placed: usize,
    pub footnote_area_height_px: f64,
    pub has_dynamic_fields: bool,
}

/// Result of paginating an entire `tategaki` vertical section.
#[derive(Debug, Clone, Default)]
pub struct VerticalSectionOutput {
    pub pages: Vec<VerticalPageOutput>,
    pub bookmarks: Vec<BookmarkLocation>,
    pub toc_entries: Vec<TocEntry>,
    pub resolved_fields: Vec<((usize, usize, usize), String)>,
}

/// Filter paragraph text according to `TrackChangeViewMode` BEFORE vertical typesetting.
fn extract_vertical_text_for_view(
    para: &Paragraph,
    p_ext: Option<&ParagraphExt>,
    doc_info_ext: &DocInfoExt,
    tc_view_mode: TrackChangeViewMode,
) -> String {
    let raw = para.plain_text();
    let Some(ext) = p_ext else {
        return raw;
    };
    if ext.track_change_markers.is_empty() {
        return raw;
    }
    let (segs, _, _) = resolve_track_change_segments(
        &raw,
        &ext.track_change_markers,
        &doc_info_ext.track_changes,
        &doc_info_ext.track_change_authors,
        tc_view_mode,
    );
    let mut out = String::with_capacity(raw.len());
    for seg in segs {
        out.push_str(&seg.text);
    }
    out
}

/// Lay out a full `tategaki` vertical section into one or more [`VerticalPageOutput`] pages.
#[allow(clippy::too_many_arguments)]
pub fn layout_vertical_section(
    sec: &Section,
    sec_idx: usize,
    sec_def: &SectionDef,
    doc_info: &DocInfo,
    doc_info_ext: &DocInfoExt,
    paragraph_exts: &std::collections::BTreeMap<(usize, usize), ParagraphExt>,
    start_page_index: usize,
    start_page_number: u32,
    tc_view_mode: TrackChangeViewMode,
    compat: CompatFlags,
    cross_ref: &CrossRefTable,
    toc_snapshot: &[TocEntry],
    note_counters: &mut NoteCounterState,
    line_num_state: &mut LineNumberState,
) -> VerticalSectionOutput {
    let cfg = VerticalSectionConfig::from_section_def(sec_def, compat);
    let tier_h = cfg.tier_height_px();
    let content_right_x = cfg.content_x0 + cfg.content_w;

    let mut out = VerticalSectionOutput::default();
    let mut cur_page_idx = start_page_index;
    let mut page_in_sec = 0usize;
    let mut cur_page_num = start_page_number.max(1);
    let mut cur_tier = 0usize;
    let mut cur_x = content_right_x;

    let mut body_nodes: Vec<LayerNode> = Vec::new();
    let mut line_num_nodes: Vec<LayerNode> = Vec::new();
    let mut glyph_boxes: Vec<VisualGlyphBox> = Vec::new();
    let mut page_footnotes: Vec<VerticalFootnoteItem> = Vec::new();
    let mut page_cols_emitted = 0usize;
    let mut page_first_para = 0usize;
    let mut page_has_dynamic = false;

    let flush_vertical_page = |pages: &mut Vec<VerticalPageOutput>,
                               page_idx: usize,
                               page_in_sec: usize,
                               page_num: u32,
                               first_para: usize,
                               next_para: usize,
                               body_nodes: &mut Vec<LayerNode>,
                               line_num_nodes: &mut Vec<LayerNode>,
                               glyph_boxes: &mut Vec<VisualGlyphBox>,
                               page_footnotes: &mut Vec<VerticalFootnoteItem>,
                               cols_emitted: &mut usize,
                               has_dynamic: &mut bool| {
        let mut fn_nodes = Vec::new();
        let mut max_fn_h = 0.0f64;
        let fn_count = page_footnotes.len();

        if !page_footnotes.is_empty() {
            // Group footnotes at the bottom of their respective horizontal tier, right-to-left,
            // separated from body columns by a clean horizontal rule.
            let mut fn_cmds = Vec::new();
            let mut tier_fn_heights: [f64; 8] = [0.0; 8];
            for item in page_footnotes.iter() {
                let t = item.tier_idx.min(7);
                tier_fn_heights[t] = tier_fn_heights[t].max(item.height_px);
                max_fn_h = max_fn_h.max(tier_fn_heights[t]);
            }

            // Emit horizontal separator rule above footnote area for each tier carrying footnotes.
            for (t_idx, &fh) in tier_fn_heights.iter().enumerate() {
                if fh <= 0.0 {
                    continue;
                }
                let tier_bottom = cfg.tier_top_y(t_idx) + tier_h;
                let sep_y = (tier_bottom - fh - 4.0).max(cfg.tier_top_y(t_idx) + 20.0);
                fn_cmds.push(PaintCommand::StrokeLine {
                    x1: cfg.content_x0,
                    y1: sep_y,
                    x2: content_right_x,
                    y2: sep_y,
                    stroke: StrokeStyle::solid(0.6),
                    color: PaintColor::rgb(90, 90, 90),
                    border_style: BorderLineStyle::Solid,
                });
            }

            let fn_fs = 9.0;
            for item in page_footnotes.drain(..) {
                let tier_bottom = cfg.tier_top_y(item.tier_idx) + tier_h;
                let note_top_y =
                    (tier_bottom - item.height_px).max(cfg.tier_top_y(item.tier_idx) + 24.0);
                let label = format!("{} {}", item.marker, item.text);
                let note_cfg = VerticalLayoutConfig {
                    mode: cfg.mode,
                    box_right_x: (item.anchor_center_x + fn_fs * 0.75)
                        .clamp(cfg.content_x0 + fn_fs * 1.5, content_right_x),
                    box_top_y: note_top_y,
                    column_height_px: item.height_px.max(fn_fs * 2.0),
                    column_pitch_px: fn_fs * 1.35,
                    font_size_px: fn_fs,
                    auto_tate_chu_yoko_digits: true,
                };
                let vcols = layout_vertical_segments(
                    &[VerticalSegment::Text(&label)],
                    &note_cfg,
                    FontCategory::CjkSerif,
                    false,
                );
                let cmds = emit_vertical_paint_commands(
                    &vcols,
                    "'Noto Serif KR', serif",
                    fn_fs,
                    false,
                    false,
                    PaintColor::rgb(55, 55, 55),
                );
                fn_cmds.extend(cmds);
            }

            if !fn_cmds.is_empty() {
                fn_nodes.push(LayerNode::semantic_group(
                    SemanticRole::Footnote,
                    vec![LayerNode::leaf(fn_cmds)],
                ));
            }
        }

        pages.push(VerticalPageOutput {
            page_index: page_idx,
            page_in_section: page_in_sec,
            page_number: page_num,
            first_para_idx: first_para,
            next_para_idx: next_para,
            body_nodes: std::mem::take(body_nodes),
            footnote_nodes: fn_nodes,
            line_number_nodes: std::mem::take(line_num_nodes),
            glyph_boxes: std::mem::take(glyph_boxes),
            columns_emitted: *cols_emitted,
            footnotes_placed: fn_count,
            footnote_area_height_px: max_fn_h,
            has_dynamic_fields: *has_dynamic,
        });
        *cols_emitted = 0;
        *has_dynamic = false;
    };

    for (p_idx, para) in sec.paragraphs.iter().enumerate() {
        let p_ext = paragraph_exts.get(&(sec_idx, p_idx));
        let ps = doc_info.para_shape(para.para_shape_id);

        // Explicit page break before paragraph
        if (para.page_break || ps.page_break_before)
            && (page_cols_emitted > 0 || cur_tier > 0 || cur_x < content_right_x - 0.5)
        {
            flush_vertical_page(
                &mut out.pages,
                cur_page_idx,
                page_in_sec,
                cur_page_num,
                page_first_para,
                p_idx,
                &mut body_nodes,
                &mut line_num_nodes,
                &mut glyph_boxes,
                &mut page_footnotes,
                &mut page_cols_emitted,
                &mut page_has_dynamic,
            );
            cur_page_idx += 1;
            page_in_sec += 1;
            cur_page_num += 1;
            cur_tier = 0;
            cur_x = content_right_x;
            page_first_para = p_idx;
            note_counters.on_new_page(&sec_def.footnote_shape);
            line_num_state.on_new_page(sec_def.line_number_shape);
        } else if para.column_break && cur_x < content_right_x - 0.5 {
            if cur_tier + 1 < cfg.tier_count {
                cur_tier += 1;
                cur_x = content_right_x;
            } else {
                flush_vertical_page(
                    &mut out.pages,
                    cur_page_idx,
                    page_in_sec,
                    cur_page_num,
                    page_first_para,
                    p_idx,
                    &mut body_nodes,
                    &mut line_num_nodes,
                    &mut glyph_boxes,
                    &mut page_footnotes,
                    &mut page_cols_emitted,
                    &mut page_has_dynamic,
                );
                cur_page_idx += 1;
                page_in_sec += 1;
                cur_page_num += 1;
                cur_tier = 0;
                cur_x = content_right_x;
                page_first_para = p_idx;
                note_counters.on_new_page(&sec_def.footnote_shape);
                line_num_state.on_new_page(sec_def.line_number_shape);
            }
        }

        // Substitute dynamic fields (`PageNum`, `TotalPage`, `CrossRef`, `TOC`) before vertical layout.
        let sub = substitute_paragraph_fields(para, p_ext, cur_page_num, cross_ref, toc_snapshot);
        if sub.references_dynamic_field {
            page_has_dynamic = true;
        }
        for (fseq, fstr) in sub.resolved_fields {
            out.resolved_fields.push(((sec_idx, p_idx, fseq), fstr));
        }

        // Record bookmarks and TOC headings at current vertical position.
        let tier_top_y = cfg.tier_top_y(cur_tier);
        if let Some(ext) = p_ext {
            for rc in &ext.rich_controls {
                if let RichInlineControl::Bookmark(bm) = rc
                    && !bm.name.is_empty()
                {
                    out.bookmarks.push(BookmarkLocation {
                        name: bm.name.clone(),
                        page_index: cur_page_idx,
                        page_number: cur_page_num,
                        section_index: sec_idx,
                        para_index: p_idx,
                        x_px: cur_x,
                        y_px: tier_top_y,
                    });
                }
            }
        }
        for run in &sub.paragraph.runs {
            if let Some(InlineControl::Field(f)) = &run.control
                && f.kind == crate::model::FieldKind::Bookmark
            {
                let name = if !f.name.is_empty() {
                    f.name.clone()
                } else {
                    f.text.clone()
                };
                if !name.is_empty() {
                    out.bookmarks.push(BookmarkLocation {
                        name,
                        page_index: cur_page_idx,
                        page_number: cur_page_num,
                        section_index: sec_idx,
                        para_index: p_idx,
                        x_px: cur_x,
                        y_px: tier_top_y,
                    });
                }
            }
        }

        // Pre-shaping track-change filtering
        let visible_text =
            extract_vertical_text_for_view(&sub.paragraph, p_ext, doc_info_ext, tc_view_mode);

        if ps.heading_kind == HeadingKind::Outline && !visible_text.trim().is_empty() {
            out.toc_entries.push(TocEntry {
                level: ps.heading_level,
                title: visible_text.trim().to_string(),
                section_index: sec_idx,
                para_index: p_idx,
                page_index: cur_page_idx,
                page_number: cur_page_num,
                y_px: tier_top_y,
                bookmark_name: None,
            });
        }

        // Collect any footnotes referenced in this paragraph.
        let mut para_fn_items: Vec<(String, String)> = Vec::new();
        for run in &sub.paragraph.runs {
            if let Some(InlineControl::Footnote(fn_obj)) = &run.control
                && !fn_obj.is_endnote
            {
                let (_, marker) = note_counters.next_footnote(&sec_def.footnote_shape);
                let fn_text: String = fn_obj
                    .paragraphs
                    .iter()
                    .map(Paragraph::plain_text)
                    .collect::<Vec<_>>()
                    .join(" ");
                para_fn_items.push((marker, fn_text));
            }
        }

        let cs0 = doc_info.char_shape(
            sub.paragraph
                .runs
                .first()
                .map(|r| r.char_shape_id)
                .unwrap_or(0),
        );
        let fs = cs0.base_size.to_px().clamp(8.0, 96.0);

        // Compute exact column pitch using 4-mode Hancom line-height & line_grid calculator!
        let mut lm_in =
            LineMetricsInput::from_font_size(fs, ps.line_spacing_kind, ps.line_spacing_value);
        lm_in.snap_to_grid = ps.snap_to_grid;
        lm_in.line_grid_pitch_px = cfg.line_grid_pitch_px;
        lm_in.container_scope = GridContainerScope::Body;
        let line_box = compute_line_metrics(&lm_in, compat);
        let col_pitch = line_box.line_height_px.max(fs * 1.2);

        // Reserve bottom space in current tier for active footnotes so vertical columns never collide.
        let new_fn_reserve = if para_fn_items.is_empty() {
            0.0
        } else {
            (para_fn_items.len() as f64 * 46.0 + 14.0).min(tier_h * 0.4)
        };
        let existing_fn_reserve = page_footnotes
            .iter()
            .filter(|f| f.tier_idx == cur_tier)
            .map(|f| f.height_px + 10.0)
            .fold(0.0f64, f64::max);
        let active_fn_reserve = existing_fn_reserve.max(new_fn_reserve);
        let eff_col_h = (tier_h - active_fn_reserve).max(fs * 2.0);

        if visible_text.is_empty() {
            // Empty paragraph still advances by 1 vertical column pitch (matching vertical blank line).
            if cur_x - col_pitch < cfg.content_x0 - 0.5 {
                if cur_tier + 1 < cfg.tier_count {
                    cur_tier += 1;
                    cur_x = content_right_x;
                } else {
                    flush_vertical_page(
                        &mut out.pages,
                        cur_page_idx,
                        page_in_sec,
                        cur_page_num,
                        page_first_para,
                        p_idx,
                        &mut body_nodes,
                        &mut line_num_nodes,
                        &mut glyph_boxes,
                        &mut page_footnotes,
                        &mut page_cols_emitted,
                        &mut page_has_dynamic,
                    );
                    cur_page_idx += 1;
                    page_in_sec += 1;
                    cur_page_num += 1;
                    cur_tier = 0;
                    cur_x = content_right_x;
                    page_first_para = p_idx;
                    note_counters.on_new_page(&sec_def.footnote_shape);
                    line_num_state.on_new_page(sec_def.line_number_shape);
                }
            }
            cur_x -= col_pitch;
            page_cols_emitted += 1;
            continue;
        }

        // Lay out paragraph text into vertical columns (starting from `cur_x` flowing right-to-left).
        let vcfg = VerticalLayoutConfig {
            mode: cfg.mode,
            box_right_x: cur_x,
            box_top_y: cfg.tier_top_y(cur_tier),
            column_height_px: eff_col_h,
            column_pitch_px: col_pitch,
            font_size_px: fs,
            auto_tate_chu_yoko_digits: cfg.auto_tate_chu_yoko_digits,
        };

        let raw_vcols = layout_vertical_segments(
            &[VerticalSegment::Text(&visible_text)],
            &vcfg,
            FontCategory::CjkSerif,
            cs0.bold,
        );

        let font_css = doc_info.font_css(cs0.font_ids[0]);
        let color = PaintColor::from(cs0.text_color);

        // Emit columns one by one, breaking cleanly across tiers & pages when `cur_x` passes `content_x0`.
        let mut char_cursor = 0usize;
        let mut placed_anchor_x = cur_x - col_pitch * 0.5;

        for mut vcol in raw_vcols {
            if cur_x - col_pitch < cfg.content_x0 - 0.5 && page_cols_emitted > 0 {
                if cur_tier + 1 < cfg.tier_count {
                    cur_tier += 1;
                    cur_x = content_right_x;
                } else {
                    flush_vertical_page(
                        &mut out.pages,
                        cur_page_idx,
                        page_in_sec,
                        cur_page_num,
                        page_first_para,
                        p_idx,
                        &mut body_nodes,
                        &mut line_num_nodes,
                        &mut glyph_boxes,
                        &mut page_footnotes,
                        &mut page_cols_emitted,
                        &mut page_has_dynamic,
                    );
                    cur_page_idx += 1;
                    page_in_sec += 1;
                    cur_page_num += 1;
                    cur_tier = 0;
                    cur_x = content_right_x;
                    page_first_para = p_idx;
                    note_counters.on_new_page(&sec_def.footnote_shape);
                    line_num_state.on_new_page(sec_def.line_number_shape);
                }
            }

            // Re-anchor this column cleanly at `(cur_x, tier_top_y)`.
            let target_center_x = cur_x - col_pitch * 0.5;
            let dx = target_center_x - vcol.center_x;
            let dy = cfg.tier_top_y(cur_tier) - vcol.top_y;
            vcol.center_x = target_center_x;
            vcol.top_y = cfg.tier_top_y(cur_tier);
            for item in &mut vcol.items {
                item.x += dx;
                item.y += dy;
                item.right_flank_x += dx;
            }
            placed_anchor_x = target_center_x;

            // Emit vertical top-margin line number if configured.
            if !ps.suppress_line_numbers
                && let Some(ln) = line_num_state.next_line(sec_def.line_number_shape)
                && let Some(lshape) = sec_def.line_number_shape
            {
                let cmd =
                    emit_vertical_line_number_command(ln, target_center_x, vcol.top_y, lshape);
                line_num_nodes.push(LayerNode::leaf(vec![cmd]));
            }

            // Populate TextSourceTable glyph boxes for selection/hit-testing in vertical text.
            for item in &vcol.items {
                let len = item.original_text.chars().count().max(1);
                glyph_boxes.push(VisualGlyphBox {
                    id: crate::paint::TextSourceId(0),
                    page_idx: cur_page_idx,
                    x: item.x.max(0.0),
                    y: (item.y - fs * 0.85).max(0.0),
                    width: item.width_px.max(fs * 0.5),
                    height: item.vertical_advance_px.max(fs * 0.5),
                    baseline_y: item.y.max(0.0),
                    text: item.original_text.clone(),
                    logical_start: LogicalPos::new(sec_idx, p_idx, char_cursor),
                    char_len: len,
                    char_offsets_x: None,
                    is_rtl: false,
                    ends_line: false,
                    ends_paragraph: false,
                });
                char_cursor += len;
            }

            let vcmds =
                emit_vertical_paint_commands(&[vcol], font_css, fs, cs0.bold, cs0.italic, color);
            if !vcmds.is_empty() {
                body_nodes.push(LayerNode::semantic_group(
                    SemanticRole::Paragraph,
                    vec![LayerNode::leaf(vcmds)],
                ));
            }

            cur_x -= col_pitch;
            page_cols_emitted += 1;
        }

        // Attach footnotes referenced by this paragraph to the current page/tier bottom.
        for (marker, fn_text) in para_fn_items {
            let fn_h = (fn_text.chars().count().clamp(4, 24) as f64 * 9.0 * 0.55 + 16.0)
                .clamp(36.0, tier_h * 0.35);
            page_footnotes.push(VerticalFootnoteItem {
                marker,
                text: fn_text,
                anchor_center_x: placed_anchor_x,
                tier_idx: cur_tier,
                height_px: fn_h,
            });
        }
    }

    // Flush the final page of the vertical section (ensuring at least 1 page per section).
    flush_vertical_page(
        &mut out.pages,
        cur_page_idx,
        page_in_sec,
        cur_page_num,
        page_first_para,
        sec.paragraphs.len(),
        &mut body_nodes,
        &mut line_num_nodes,
        &mut glyph_boxes,
        &mut page_footnotes,
        &mut page_cols_emitted,
        &mut page_has_dynamic,
    );

    out
}

/// Emit a centered top-margin line-number label above a vertical column.
fn emit_vertical_line_number_command(
    line_num: u32,
    col_center_x: f64,
    tier_top_y: f64,
    shape: LineNumberShape,
) -> PaintCommand {
    let label = line_num.to_string();
    let fs = 9.0;
    let est_w = (label.len() as f64) * fs * 0.6;
    let dist = shape.distance.to_px().max(4.0);
    let y = (tier_top_y - dist).max(fs + 2.0);
    let x = (col_center_x - est_w * 0.5).max(2.0);
    PaintCommand::DrawText {
        x,
        y,
        text: label,
        font_family: "'Noto Sans KR', sans-serif".to_string(),
        font_resource_id: None,
        font_size_px: fs,
        bold: false,
        italic: false,
        color: PaintColor::rgb(100, 116, 139),
        width_px: est_w.max(1.0),
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::default(),
        source_id: None,
        editor_only: false,
    }
}
