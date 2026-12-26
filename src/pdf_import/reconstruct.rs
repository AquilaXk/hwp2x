//! Document IR reconstruction from interpreted PDF pages supporting both
//! `ImportProfile::Editable` (multi-column reading order, running header/footer bands,
//! flowing paragraphs, headings, lists, cross-page paragraph rejoining, native IR tables
//! with merged cells) and `ImportProfile::Fidelity` (exact page dimensions, tables,
//! vector shapes, images, and positioned textboxes including rotated text).

use crate::model::{
    Alignment, ApplyPageTarget, BinDataItem, BorderEdge, BorderFill, BorderLineKind, CharShape,
    ColumnDef, Document, DocumentFormat, DocumentSummary, FontFace, HeaderFooter, HeadingKind,
    InlineControl, PageDef, ParaShape, Paragraph, PictureObject, Run, Section, ShapeKind,
    ShapeObject, Table, TableCell, TablePageBreak, TableRow, TextBoxObject, TextWrapMode,
    VerticalAlign,
};
use crate::pdf_import::ImportProfile;
use crate::pdf_import::content::{
    PdfExtractedImage, PdfFilledRect, PdfLineSegment, PdfPageContent, PdfTextRun,
};
use crate::pdf_import::parser::PdfMetadata;
use crate::pdf_import::tables::{
    DetectedGrid, TextLine, cluster_runs_into_lines, detect_and_order_columns,
    detect_running_headers_footers, detect_table_grids, find_interval,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use std::collections::{HashMap, HashSet};

/// Summary counters produced during Document IR reconstruction.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReconstructCounts {
    pub extracted_paragraphs: usize,
    pub detected_tables: usize,
    pub extracted_images: usize,
}

enum PageFlowItem {
    Paragraph(f64, Paragraph, bool), // (y_top, para, ends_near_right_margin)
    Table(f64, Table),
    Image(f64, PictureObject),
    Shape(f64, ShapeObject),
}

impl PageFlowItem {
    fn y_top(&self) -> f64 {
        match self {
            Self::Paragraph(y, _, _)
            | Self::Table(y, _)
            | Self::Image(y, _)
            | Self::Shape(y, _) => *y,
        }
    }
}

#[derive(Hash, PartialEq, Eq, Clone)]
struct CharKey {
    font_id: u16,
    half_pt: i32,
    bold: bool,
    italic: bool,
    superscript: bool,
    subscript: bool,
    color: ColorRef,
}

#[derive(Hash, PartialEq, Eq, Clone)]
struct BorderKey {
    left: (u8, i32, ColorRef),
    right: (u8, i32, ColorRef),
    top: (u8, i32, ColorRef),
    bottom: (u8, i32, ColorRef),
    bg: Option<ColorRef>,
}

struct StyleInterner {
    font_map: HashMap<String, u16>,
    char_map: HashMap<CharKey, u16>,
    para_map: HashMap<(u8, u8, u8, i32, i32, i32), u16>,
    border_map: HashMap<BorderKey, u16>,
    image_map: HashMap<Vec<u8>, u16>,
    next_table_id: u32,
}

fn alignment_key(a: Alignment) -> u8 {
    match a {
        Alignment::Justify => 0,
        Alignment::Left => 1,
        Alignment::Right => 2,
        Alignment::Center => 3,
        Alignment::Distribute => 4,
        Alignment::DistributeSpace => 5,
    }
}

fn heading_kind_key(h: HeadingKind) -> u8 {
    match h {
        HeadingKind::None => 0,
        HeadingKind::Outline => 1,
        HeadingKind::Number => 2,
        HeadingKind::Bullet => 3,
    }
}

fn edge_key(e: BorderEdge) -> (u8, i32, ColorRef) {
    let k = match e.kind {
        BorderLineKind::None => 0,
        BorderLineKind::Solid => 1,
        _ => 2,
    };
    (k, e.width.raw(), e.color)
}

impl StyleInterner {
    fn new() -> Self {
        Self {
            font_map: HashMap::new(),
            char_map: HashMap::new(),
            para_map: HashMap::new(),
            border_map: HashMap::new(),
            image_map: HashMap::new(),
            next_table_id: 1,
        }
    }

    fn intern_font(&mut self, doc: &mut Document, name: &str) -> u16 {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return 0;
        }
        if let Some(&id) = self.font_map.get(trimmed) {
            return id;
        }
        if let Some(existing) = doc.doc_info.fonts.iter().find(|f| f.name == trimmed) {
            self.font_map.insert(trimmed.to_string(), existing.id);
            return existing.id;
        }
        let id = doc.doc_info.fonts.len() as u16;
        doc.doc_info.fonts.push(FontFace::new(id, trimmed));
        self.font_map.insert(trimmed.to_string(), id);
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn intern_char(
        &mut self,
        doc: &mut Document,
        font_name: &str,
        font_size_pt: f64,
        bold: bool,
        italic: bool,
        rise_pt: f64,
        color: ColorRef,
    ) -> u16 {
        let font_id = self.intern_font(doc, font_name);
        let half_pt = (font_size_pt.clamp(6.0, 96.0) * 2.0).round() as i32;
        let superscript = rise_pt > font_size_pt * 0.18;
        let subscript = rise_pt < -font_size_pt * 0.14;
        let key = CharKey {
            font_id,
            half_pt,
            bold,
            italic,
            superscript,
            subscript,
            color,
        };
        if let Some(&id) = self.char_map.get(&key) {
            return id;
        }
        let id = doc.doc_info.push_char_shape(CharShape {
            font_ids: [font_id; 7],
            base_size: HwpUnit::from_pt(f64::from(half_pt) / 2.0),
            bold,
            italic,
            superscript,
            subscript,
            text_color: color,
            ..CharShape::default()
        });
        self.char_map.insert(key, id);
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn intern_para(
        &mut self,
        doc: &mut Document,
        alignment: Alignment,
        heading_kind: HeadingKind,
        heading_level: u8,
        space_before_pt: f64,
        space_after_pt: f64,
        margin_left_pt: f64,
    ) -> u16 {
        let sb = space_before_pt.round().clamp(0.0, 72.0) as i32;
        let sa = space_after_pt.round().clamp(0.0, 72.0) as i32;
        let ml = margin_left_pt.round().clamp(0.0, 300.0) as i32;
        let key = (
            alignment_key(alignment),
            heading_kind_key(heading_kind),
            heading_level,
            sb,
            sa,
            ml,
        );
        if let Some(&id) = self.para_map.get(&key) {
            return id;
        }
        let id = doc.doc_info.push_para_shape(ParaShape {
            alignment,
            margin_left: HwpUnit::from_pt(f64::from(ml)),
            space_before: HwpUnit::from_pt(f64::from(sb)),
            space_after: HwpUnit::from_pt(f64::from(sa)),
            heading_kind,
            heading_level,
            keep_with_next: heading_kind == HeadingKind::Outline,
            ..ParaShape::default()
        });
        self.para_map.insert(key, id);
        id
    }

    fn intern_cell_border_edges(
        &mut self,
        doc: &mut Document,
        left: BorderEdge,
        right: BorderEdge,
        top: BorderEdge,
        bottom: BorderEdge,
        bg: Option<ColorRef>,
    ) -> u16 {
        let key = BorderKey {
            left: edge_key(left),
            right: edge_key(right),
            top: edge_key(top),
            bottom: edge_key(bottom),
            bg,
        };
        if let Some(&id) = self.border_map.get(&key) {
            return id;
        }
        let id = doc.doc_info.border_fills.len() as u16;
        doc.doc_info.border_fills.push(BorderFill {
            id,
            left,
            right,
            top,
            bottom,
            background_color: bg,
        });
        self.border_map.insert(key, id);
        id
    }

    fn intern_image(&mut self, doc: &mut Document, img: &PdfExtractedImage) -> u16 {
        if let Some(&id) = self.image_map.get(&img.bytes) {
            return id;
        }
        let id = (doc.doc_info.bin_data.len() + 1) as u16;
        let name = format!("BIN{:04}.{}", id, img.ext);
        doc.doc_info.bin_data.push(BinDataItem {
            id,
            name,
            ext: img.ext.clone(),
            data: img.bytes.clone(),
        });
        self.image_map.insert(img.bytes.clone(), id);
        id
    }

    fn alloc_table_id(&mut self) -> u32 {
        let id = self.next_table_id;
        self.next_table_id += 1;
        id
    }
}

/// Reconstruct a unified `Document` IR from interpreted PDF pages.
pub fn reconstruct_document(
    pages: &[PdfPageContent],
    metadata: &PdfMetadata,
    profile: ImportProfile,
) -> (Document, ReconstructCounts) {
    let mut doc = Document::new_blank();
    doc.format = DocumentFormat::Synthetic;
    doc.summary = DocumentSummary {
        title: metadata.title.clone(),
        author: metadata.author.clone(),
        subject: metadata.subject.clone(),
        keywords: metadata.keywords.clone(),
        created: String::new(),
        modified: String::new(),
    };
    doc.sections.clear();

    let mut counts = ReconstructCounts::default();
    if pages.is_empty() {
        let mut sec = Section::new(0);
        sec.paragraphs.push(Paragraph::default());
        doc.sections.push(sec);
        return (doc, counts);
    }

    let body_font_size = compute_median_font_size(pages);
    let running_bands = if profile == ImportProfile::Editable {
        detect_running_headers_footers(pages)
    } else {
        Default::default()
    };

    let mut interner = StyleInterner::new();
    let mut current_section = Section::new(0);
    current_section.page_def = build_page_def(&pages[0], profile);
    if profile == ImportProfile::Editable {
        attach_running_headers_footers(&mut current_section, &running_bands);
    }
    let mut prev_page_dims = (pages[0].page_width_pt, pages[0].page_height_pt);
    let mut prev_page_ended_open = false;

    for (page_idx, page) in pages.iter().enumerate() {
        let dims_changed = page_idx > 0
            && ((page.page_width_pt - prev_page_dims.0).abs() > 5.0
                || (page.page_height_pt - prev_page_dims.1).abs() > 5.0);

        if dims_changed {
            if current_section.paragraphs.is_empty() {
                current_section.paragraphs.push(Paragraph::default());
            }
            doc.sections.push(current_section);
            current_section = Section::new(doc.sections.len());
            current_section.page_def = build_page_def(page, profile);
            if profile == ImportProfile::Editable {
                attach_running_headers_footers(&mut current_section, &running_bands);
            }
            prev_page_dims = (page.page_width_pt, page.page_height_pt);
            prev_page_ended_open = false;
        }

        let excluded = running_bands.excluded_runs.get(page_idx);
        let (mut flow_items, detected_cols, gutter_pt) = reconstruct_page_items(
            page,
            profile,
            body_font_size,
            excluded,
            &mut doc,
            &mut interner,
        );

        if profile == ImportProfile::Editable && detected_cols > current_section.column_def.count {
            current_section.column_def = ColumnDef {
                count: detected_cols,
                gap: HwpUnit::from_pt(gutter_pt.clamp(8.0, 48.0)),
                same_width: true,
                separator_line: false,
            };
        }

        // Preserve reading order: for multi-column pages, paragraphs are already in column reading
        // order; sort non-multi-column items by Y top-to-bottom.
        if detected_cols <= 1 {
            flow_items.sort_by(|a, b| a.y_top().total_cmp(&b.y_top()));
        }

        let start_len = current_section.paragraphs.len();
        let mut last_para_open = false;
        let mut rejoined_first = false;

        for (item_idx, item) in flow_items.into_iter().enumerate() {
            match item {
                PageFlowItem::Paragraph(_, p, is_open) => {
                    // Cross-page paragraph rejoining in Editable mode when previous page ended
                    // mid-sentence near the right margin and this page opens with a plain body para.
                    if profile == ImportProfile::Editable
                        && item_idx == 0
                        && page_idx > 0
                        && !dims_changed
                        && prev_page_ended_open
                        && can_rejoin_across_pages(&current_section, &p, &doc)
                        && let Some(prev_para) = current_section.paragraphs.last_mut()
                    {
                        append_paragraph_runs(prev_para, p.runs);
                        rejoined_first = true;
                        last_para_open = is_open;
                        continue;
                    }
                    counts.extracted_paragraphs += 1;
                    current_section.paragraphs.push(p);
                    last_para_open = is_open;
                }
                PageFlowItem::Table(_, tbl) => {
                    counts.detected_tables += 1;
                    current_section.paragraphs.push(Paragraph::with_table(tbl));
                    last_para_open = false;
                }
                PageFlowItem::Image(_, pic) => {
                    counts.extracted_images += 1;
                    current_section.paragraphs.push(Paragraph {
                        runs: vec![Run::control(0, InlineControl::Picture(pic))],
                        ..Paragraph::default()
                    });
                    last_para_open = false;
                }
                PageFlowItem::Shape(_, shape) => {
                    current_section.paragraphs.push(Paragraph {
                        runs: vec![Run::control(0, InlineControl::Shape(Box::new(shape)))],
                        ..Paragraph::default()
                    });
                    last_para_open = false;
                }
            }
        }

        prev_page_ended_open = last_para_open;

        // Insert explicit page break on the first emitted paragraph of subsequent pages within the same section.
        if page_idx > 0
            && !dims_changed
            && !rejoined_first
            && current_section.paragraphs.len() > start_len
            && let Some(first_new) = current_section.paragraphs.get_mut(start_len)
        {
            first_new.page_break = true;
        }
    }

    if current_section.paragraphs.is_empty() {
        current_section.paragraphs.push(Paragraph::default());
    }
    doc.sections.push(current_section);
    (doc, counts)
}

fn attach_running_headers_footers(
    section: &mut Section,
    bands: &crate::pdf_import::tables::RunningBands,
) {
    if let Some(hdr) = &bands.header_text {
        section.headers.push(HeaderFooter {
            is_footer: false,
            target: ApplyPageTarget::Both,
            paragraphs: vec![Paragraph::from_text(hdr.clone())],
        });
    }
    if let Some(ftr) = &bands.footer_text {
        section.footers.push(HeaderFooter {
            is_footer: true,
            target: ApplyPageTarget::Both,
            paragraphs: vec![Paragraph::from_text(ftr.clone())],
        });
    }
}

fn can_rejoin_across_pages(sec: &Section, next_para: &Paragraph, doc: &Document) -> bool {
    let Some(prev) = sec.paragraphs.last() else {
        return false;
    };
    if next_para.column_break || next_para.runs.is_empty() || prev.runs.is_empty() {
        return false;
    }
    if prev.runs.iter().any(|r| r.control.is_some())
        || next_para.runs.iter().any(|r| r.control.is_some())
    {
        return false;
    }
    let prev_ps = doc.doc_info.para_shape(prev.para_shape_id);
    let next_ps = doc.doc_info.para_shape(next_para.para_shape_id);
    if prev_ps.heading_kind != HeadingKind::None || next_ps.heading_kind != HeadingKind::None {
        return false;
    }
    let prev_text = prev.plain_text();
    let next_text = next_para.plain_text();
    let trimmed_prev = prev_text.trim_end();
    if trimmed_prev.is_empty() || next_text.trim().is_empty() {
        return false;
    }
    if starts_with_list_marker(&next_text) {
        return false;
    }
    let ends_terminal = trimmed_prev.ends_with('.')
        || trimmed_prev.ends_with('!')
        || trimmed_prev.ends_with('?')
        || trimmed_prev.ends_with(':')
        || trimmed_prev.ends_with('。');
    !ends_terminal
}

fn append_paragraph_runs(target: &mut Paragraph, incoming: Vec<Run>) {
    if let Some(last) = target.runs.last_mut()
        && last.control.is_none()
    {
        if last.text.ends_with('-') && !last.text.ends_with(" -") {
            last.text.pop();
        } else if !last.text.ends_with(' ')
            && !incoming.first().is_some_and(|r| r.text.starts_with(' '))
        {
            last.text.push(' ');
        }
    }
    for r in incoming {
        if let Some(last) = target.runs.last_mut()
            && last.char_shape_id == r.char_shape_id
            && last.control.is_none()
            && r.control.is_none()
        {
            last.text.push_str(&r.text);
        } else {
            target.runs.push(r);
        }
    }
}

fn build_page_def(page: &PdfPageContent, profile: ImportProfile) -> PageDef {
    let w = page.page_width_pt;
    let h = page.page_height_pt;
    let landscape = w > h;
    let (short_w, long_h) = if landscape { (h, w) } else { (w, h) };

    let (mut min_x, mut max_x, mut min_y, mut max_y) = (
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
    );
    for r in &page.text_runs {
        min_x = min_x.min(r.x);
        max_x = max_x.max(r.x + r.width);
        min_y = min_y.min((r.y_top - r.font_size * 0.85).max(0.0));
        max_y = max_y.max(r.y_top);
    }
    for img in &page.images {
        min_x = min_x.min(img.x);
        max_x = max_x.max(img.x + img.width);
        min_y = min_y.min(img.y_top);
        max_y = max_y.max(img.y_top + img.height);
    }

    let (ml, mr, mt, mb, hdr_m, ftr_m) = if min_x.is_finite() {
        match profile {
            ImportProfile::Fidelity => (
                // Compensate for TextBox internal layout padding (8px = 6pt horizontal, 10px = 7.5pt top)
                // so reconstructed fidelity text aligns with the original PDF glyph coordinates.
                (min_x - 6.0).clamp(12.0, 150.0),
                (w - max_x).clamp(12.0, 150.0),
                (min_y - 7.5).clamp(12.0, 150.0),
                (h - max_y).clamp(12.0, 150.0),
                0.0,
                0.0,
            ),
            ImportProfile::Editable => (
                min_x.clamp(28.0, 85.0),
                (w - max_x).clamp(28.0, 85.0),
                min_y.clamp(28.0, 72.0),
                (h - max_y).clamp(28.0, 72.0),
                20.0,
                20.0,
            ),
        }
    } else {
        (56.7, 56.7, 56.7, 42.5, 20.0, 20.0)
    };

    PageDef {
        width: HwpUnit::from_pt(short_w),
        height: HwpUnit::from_pt(long_h),
        landscape,
        margins: Margins {
            left: HwpUnit::from_pt(ml),
            right: HwpUnit::from_pt(mr),
            top: HwpUnit::from_pt(mt),
            bottom: HwpUnit::from_pt(mb),
        },
        header_margin: HwpUnit::from_pt(hdr_m),
        footer_margin: HwpUnit::from_pt(ftr_m),
        gutter: HwpUnit::ZERO,
    }
}

fn reconstruct_page_items(
    page: &PdfPageContent,
    profile: ImportProfile,
    body_font_size: f64,
    excluded_runs: Option<&HashSet<usize>>,
    doc: &mut Document,
    interner: &mut StyleInterner,
) -> (Vec<PageFlowItem>, u16, f64) {
    let mut items = Vec::new();
    let mut consumed_run = vec![false; page.text_runs.len()];
    if let Some(ex) = excluded_runs {
        for &idx in ex {
            if idx < consumed_run.len() {
                consumed_run[idx] = true;
            }
        }
    }

    // 1. Detect ruled-line table grids (with merged cell topology) and assign text runs.
    let grids = detect_table_grids(&page.line_segments, &page.filled_rects);
    let mut table_bboxes: Vec<[f64; 4]> = Vec::new();
    for grid in &grids {
        if let Some(tbl) =
            build_table_from_grid(grid, &page.text_runs, &mut consumed_run, doc, interner)
        {
            table_bboxes.push([grid.min_x(), grid.min_y(), grid.max_x(), grid.max_y()]);
            items.push(PageFlowItem::Table(grid.min_y(), tbl));
        }
    }

    // 2. Register extracted images as PictureObject controls.
    for img in &page.images {
        let bin_id = interner.intern_image(doc, img);
        let pic = PictureObject {
            bin_item_id: bin_id,
            width: HwpUnit::from_pt(img.width.clamp(8.0, page.page_width_pt)),
            height: HwpUnit::from_pt(img.height.clamp(8.0, page.page_height_pt)),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: format!("Imported PDF image {bin_id}"),
        };
        items.push(PageFlowItem::Image(img.y_top, pic));
    }

    // 3. Collect remaining text runs (excluding consumed table/header/footer runs).
    let remaining_runs: Vec<PdfTextRun> = page
        .text_runs
        .iter()
        .enumerate()
        .filter(|(idx, r)| !consumed_run[*idx] && !r.text.trim().is_empty())
        .map(|(_, r)| r.clone())
        .collect();

    let mut max_cols = 1u16;
    let mut gutter_pt = 0.0f64;

    match profile {
        ImportProfile::Editable => {
            let col_layout = detect_and_order_columns(&remaining_runs, page.page_width_pt);
            max_cols = col_layout.max_columns;
            gutter_pt = col_layout.gutter_pt;

            for region in &col_layout.regions {
                let col_w = (region.col_x_max - region.col_x_min).max(72.0);
                let mut paras = build_editable_paragraphs(
                    &region.lines,
                    col_w,
                    region.col_x_min,
                    body_font_size,
                    doc,
                    interner,
                );
                if region.starts_new_column
                    && let Some((_, first_p, _)) = paras.first_mut()
                {
                    first_p.column_break = true;
                }
                for (y, p, is_open) in paras {
                    items.push(PageFlowItem::Paragraph(y, p, is_open));
                }
            }

            // Preserve any rotated text runs as standalone paragraphs at the end of the page.
            let rotated_runs: Vec<PdfTextRun> = remaining_runs
                .iter()
                .filter(|r| r.rotation_deg.abs() > 15.0)
                .cloned()
                .collect();
            if !rotated_runs.is_empty() {
                let rot_lines = cluster_runs_into_lines(&rotated_runs);
                for line in &rot_lines {
                    let runs = line_to_runs(line, doc, interner);
                    if !runs.is_empty() {
                        items.push(PageFlowItem::Paragraph(
                            line.y_top,
                            Paragraph {
                                runs,
                                ..Paragraph::default()
                            },
                            false,
                        ));
                    }
                }
            }
        }
        ImportProfile::Fidelity => {
            // Preserve non-table vector graphics (meaningful rules & filled callout rectangles)
            emit_fidelity_vector_shapes(
                &page.line_segments,
                &page.filled_rects,
                &table_bboxes,
                page.page_width_pt,
                page.page_height_pt,
                &mut items,
            );

            let lines = cluster_runs_into_lines(&remaining_runs);
            let boxes = build_fidelity_blocks(&lines, page.page_width_pt, doc, interner);
            for (y, p) in boxes {
                items.push(PageFlowItem::Paragraph(y, p, false));
            }
        }
    }

    (items, max_cols, gutter_pt)
}

fn emit_fidelity_vector_shapes(
    segments: &[PdfLineSegment],
    filled_rects: &[PdfFilledRect],
    table_bboxes: &[[f64; 4]],
    page_w: f64,
    page_h: f64,
    out: &mut Vec<PageFlowItem>,
) {
    let inside_any_table = |x0: f64, y0: f64, x1: f64, y1: f64| -> bool {
        table_bboxes.iter().any(|tb| {
            x0 >= tb[0] - 4.0 && x1 <= tb[2] + 4.0 && y0 >= tb[1] - 4.0 && y1 <= tb[3] + 4.0
        })
    };

    // Cap emitted decorative vector shapes per page to keep Fidelity IR lean
    let mut emitted = 0usize;
    for fr in filled_rects {
        if emitted >= 64 {
            break;
        }
        // Skip white backgrounds, full-page backgrounds, tiny sub-pixel specks, and
        // glyph-sized boxes (e.g. fallback outlines / bullets) that are not layout shapes.
        if fr.color == ColorRef::WHITE
            || (fr.width >= page_w * 0.92 && fr.height >= page_h * 0.92)
            || fr.width < 4.0
            || fr.height < 4.0
            || (fr.width <= 12.0 && fr.height <= 12.0)
            || inside_any_table(fr.x, fr.y_top, fr.x + fr.width, fr.y_top + fr.height)
        {
            continue;
        }
        out.push(PageFlowItem::Shape(
            fr.y_top,
            ShapeObject {
                kind: ShapeKind::Rectangle,
                width: HwpUnit::from_pt(fr.width.clamp(4.0, page_w)),
                height: HwpUnit::from_pt(fr.height.clamp(4.0, page_h)),
                x_offset: HwpUnit::from_pt(fr.x.max(0.0)),
                y_offset: HwpUnit::from_pt(fr.y_top.max(0.0)),
                stroke_color: fr.color,
                stroke_width: HwpUnit::ZERO,
                fill_color: Some(fr.color),
                points: Vec::new(),
                treat_as_char: true,
                wrap_mode: TextWrapMode::BehindText,
                paragraphs: Vec::new(),
            },
        ));
        emitted += 1;
    }

    for seg in segments {
        if emitted >= 96 {
            break;
        }
        let min_x = seg.x1.min(seg.x2);
        let max_x = seg.x1.max(seg.x2);
        let min_y = seg.y1.min(seg.y2);
        let max_y = seg.y1.max(seg.y2);
        let len = (seg.x2 - seg.x1).hypot(seg.y2 - seg.y1);
        if len < 20.0 || inside_any_table(min_x, min_y, max_x, max_y) {
            continue;
        }
        out.push(PageFlowItem::Shape(
            min_y,
            ShapeObject {
                kind: ShapeKind::Line,
                width: HwpUnit::from_pt((max_x - min_x).max(1.0)),
                height: HwpUnit::from_pt((max_y - min_y).max(1.0)),
                x_offset: HwpUnit::from_pt(min_x.max(0.0)),
                y_offset: HwpUnit::from_pt(min_y.max(0.0)),
                stroke_color: seg.color,
                stroke_width: HwpUnit::from_pt(seg.line_width.clamp(0.25, 8.0)),
                fill_color: None,
                points: vec![
                    (
                        HwpUnit::from_pt((seg.x1 - min_x).max(0.0)),
                        HwpUnit::from_pt((seg.y1 - min_y).max(0.0)),
                    ),
                    (
                        HwpUnit::from_pt((seg.x2 - min_x).max(0.0)),
                        HwpUnit::from_pt((seg.y2 - min_y).max(0.0)),
                    ),
                ],
                treat_as_char: true,
                wrap_mode: TextWrapMode::BehindText,
                paragraphs: Vec::new(),
            },
        ));
        emitted += 1;
    }
}

fn compute_median_font_size(pages: &[PdfPageContent]) -> f64 {
    let mut sizes: Vec<f64> = pages
        .iter()
        .flat_map(|p| p.text_runs.iter())
        .filter(|r| !r.text.trim().is_empty())
        .map(|r| r.font_size)
        .collect();
    if sizes.is_empty() {
        return 10.0;
    }
    sizes.sort_by(f64::total_cmp);
    sizes[sizes.len() / 2]
}

fn line_to_runs(line: &TextLine, doc: &mut Document, interner: &mut StyleInterner) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    for (idx, r) in line.runs.iter().enumerate() {
        let mut piece = String::new();
        if idx > 0 {
            let prev = &line.runs[idx - 1];
            let gap = r.x - (prev.x + prev.width);
            if gap > r.font_size.min(prev.font_size) * 0.22
                && !out.last().is_some_and(|lr| lr.text.ends_with(' '))
                && !r.text.starts_with(' ')
            {
                piece.push(' ');
            }
        }
        piece.push_str(&r.text);
        let cs_id = interner.intern_char(
            doc,
            &r.font_name,
            r.font_size,
            r.bold,
            r.italic,
            r.rise_pt,
            r.color,
        );
        if let Some(last) = out.last_mut()
            && last.char_shape_id == cs_id
            && last.control.is_none()
        {
            last.text.push_str(&piece);
        } else {
            out.push(Run::text(cs_id, piece));
        }
    }
    out
}

fn build_editable_paragraphs(
    lines: &[TextLine],
    region_width_pt: f64,
    region_left_pt: f64,
    body_font_size: f64,
    doc: &mut Document,
    interner: &mut StyleInterner,
) -> Vec<(f64, Paragraph, bool)> {
    if lines.is_empty() {
        return Vec::new();
    }

    let max_line_width = lines
        .iter()
        .map(|l| (l.x_max - l.x_min).max(1.0))
        .fold(1.0f64, f64::max);
    let page_left = lines
        .iter()
        .map(|l| l.x_min)
        .fold(f64::INFINITY, f64::min)
        .min(region_left_pt);

    let mut result: Vec<(f64, Paragraph, bool)> = Vec::new();
    let mut cur_y = 0.0f64;
    let mut cur_lines: Vec<&TextLine> = Vec::new();

    let flush_group = |group: &mut Vec<&TextLine>,
                       start_y: f64,
                       doc: &mut Document,
                       interner: &mut StyleInterner,
                       out: &mut Vec<(f64, Paragraph, bool)>| {
        let (Some(&first), Some(&last_line)) = (group.first(), group.last()) else {
            return;
        };
        let text_preview = first.plain_text();
        let (heading_kind, heading_level) = detect_heading(first, body_font_size, &text_preview);
        let alignment =
            detect_line_alignment(first, region_width_pt, region_left_pt, group.len() > 1);
        let indent_pt = (first.x_min - page_left).max(0.0);
        let margin_left = if alignment == Alignment::Center || indent_pt < 10.0 {
            0.0
        } else {
            indent_pt
        };
        let space_after = if heading_kind == HeadingKind::Outline {
            8.0
        } else {
            4.0
        };
        let ps_id = interner.intern_para(
            doc,
            alignment,
            heading_kind,
            heading_level,
            0.0,
            space_after,
            margin_left,
        );

        let mut runs: Vec<Run> = Vec::new();
        for (idx, line) in group.iter().enumerate() {
            let line_runs = line_to_runs(line, doc, interner);
            if idx > 0 && !runs.is_empty() && !line_runs.is_empty() {
                if let Some(last) = runs.last_mut()
                    && last.control.is_none()
                    && last.text.ends_with('-')
                    && !last.text.ends_with(" -")
                {
                    last.text.pop();
                } else {
                    let needs_space = !runs.last().is_some_and(|r| r.text.ends_with(' '))
                        && !line_runs.first().is_some_and(|r| r.text.starts_with(' '));
                    if needs_space && let Some(last) = runs.last_mut() {
                        last.text.push(' ');
                    }
                }
            }
            for lr in line_runs {
                if let Some(last) = runs.last_mut()
                    && last.char_shape_id == lr.char_shape_id
                    && last.control.is_none()
                    && lr.control.is_none()
                {
                    last.text.push_str(&lr.text);
                } else {
                    runs.push(lr);
                }
            }
        }

        let last_width = (last_line.x_max - last_line.x_min).max(0.0);
        let ends_near_right = heading_kind == HeadingKind::None
            && last_width >= max_line_width * 0.75
            && max_line_width >= region_width_pt * 0.55;

        out.push((
            start_y,
            Paragraph {
                para_shape_id: ps_id,
                runs,
                ..Paragraph::default()
            },
            ends_near_right,
        ));
        group.clear();
    };

    for line in lines {
        let line_text = line.plain_text();
        if line_text.is_empty() {
            continue;
        }
        let is_heading = detect_heading(line, body_font_size, &line_text).0 != HeadingKind::None;

        let Some(&prev) = cur_lines.last() else {
            cur_y = line.y_top;
            cur_lines.push(line);
            if is_heading {
                flush_group(&mut cur_lines, cur_y, doc, interner, &mut result);
            }
            continue;
        };
        let dy = (line.y_top - prev.y_top).abs();
        let ref_fs = prev.max_font_size.max(line.max_font_size);
        let prev_width = prev.x_max - prev.x_min;
        let same_left = (line.x_min - prev.x_min).abs() <= 14.0;
        let same_size = (line.max_font_size - prev.max_font_size).abs() <= 1.5;
        let looks_like_list_item = starts_with_list_marker(&line_text);
        let prev_wide_enough = prev_width >= max_line_width * 0.55;

        if !is_heading
            && !looks_like_list_item
            && same_left
            && same_size
            && dy <= ref_fs * 1.65
            && prev_wide_enough
        {
            cur_lines.push(line);
        } else {
            flush_group(&mut cur_lines, cur_y, doc, interner, &mut result);
            cur_y = line.y_top;
            cur_lines.push(line);
            if is_heading {
                flush_group(&mut cur_lines, cur_y, doc, interner, &mut result);
            }
        }
    }

    flush_group(&mut cur_lines, cur_y, doc, interner, &mut result);
    result
}

fn build_fidelity_blocks(
    lines: &[TextLine],
    page_width_pt: f64,
    doc: &mut Document,
    interner: &mut StyleInterner,
) -> Vec<(f64, Paragraph)> {
    if lines.is_empty() {
        return Vec::new();
    }

    let mut blocks: Vec<Vec<&TextLine>> = Vec::new();
    for line in lines {
        if line.plain_text().is_empty() {
            continue;
        }
        if let Some(last_block) = blocks.last_mut()
            && let Some(prev) = last_block.last()
            && {
                let dy = (line.y_top - prev.y_top).abs();
                let ref_fs = prev.max_font_size.max(line.max_font_size);
                let same_rot = (line.rotation_deg - prev.rotation_deg).abs() <= 5.0;
                same_rot && dy <= ref_fs * 1.6 && (line.x_min - prev.x_min).abs() <= 12.0
            }
        {
            last_block.push(line);
        } else {
            blocks.push(vec![line]);
        }
    }

    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        let y_top = block[0].y_top;
        let x_min = block.iter().map(|l| l.x_min).fold(f64::INFINITY, f64::min);
        let x_max = block
            .iter()
            .map(|l| l.x_max)
            .fold(f64::NEG_INFINITY, f64::max);
        let y_bottom = block
            .last()
            .map(|l| l.y_top + l.max_font_size * 0.35)
            .unwrap_or(y_top + 12.0);
        let block_w = (x_max - x_min).clamp(24.0, page_width_pt);
        let block_h = ((y_bottom - (y_top - block[0].max_font_size)).abs()).max(14.0);

        let mut inner_paras = Vec::with_capacity(block.len());
        for line in &block {
            let align = detect_line_alignment(line, page_width_pt, 0.0, false);
            let ps_id = interner.intern_para(doc, align, HeadingKind::None, 0, 0.0, 2.0, 0.0);
            let runs = line_to_runs(line, doc, interner);
            inner_paras.push(Paragraph {
                para_shape_id: ps_id,
                runs,
                ..Paragraph::default()
            });
        }

        let tb = TextBoxObject {
            width: HwpUnit::from_pt(block_w),
            height: HwpUnit::from_pt(block_h),
            border_fill_id: 0,
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            paragraphs: inner_paras,
        };
        out.push((
            y_top,
            Paragraph {
                runs: vec![Run::control(0, InlineControl::TextBox(Box::new(tb)))],
                ..Paragraph::default()
            },
        ));
    }

    out
}

fn detect_heading(line: &TextLine, body_size: f64, text: &str) -> (HeadingKind, u8) {
    let char_count = text.chars().count();
    if char_count == 0 || char_count > 120 {
        return (HeadingKind::None, 0);
    }
    if line.max_font_size >= body_size * 1.5 {
        (HeadingKind::Outline, 1)
    } else if line.max_font_size >= body_size * 1.25 {
        (HeadingKind::Outline, 2)
    } else if line.all_bold && line.max_font_size >= body_size * 1.12 && char_count <= 80 {
        (HeadingKind::Outline, 3)
    } else {
        (HeadingKind::None, 0)
    }
}

fn detect_line_alignment(
    line: &TextLine,
    region_width_pt: f64,
    region_left_pt: f64,
    is_multiline: bool,
) -> Alignment {
    let width = line.x_max - line.x_min;
    if is_multiline {
        return Alignment::Justify;
    }
    if width < region_width_pt * 0.72 {
        let line_center = (line.x_min + line.x_max) * 0.5;
        let region_center = region_left_pt + region_width_pt * 0.5;
        let rel_left = line.x_min - region_left_pt;
        if (line_center - region_center).abs() <= 14.0 && rel_left > region_width_pt * 0.18 {
            return Alignment::Center;
        }
        if rel_left > region_width_pt * 0.52
            && (region_left_pt + region_width_pt - line.x_max) < 95.0
        {
            return Alignment::Right;
        }
    }
    Alignment::Left
}

fn starts_with_list_marker(text: &str) -> bool {
    let t = text.trim_start();
    if t.starts_with("• ")
        || t.starts_with("- ")
        || t.starts_with("* ")
        || t.starts_with("▪ ")
        || t.starts_with("○ ")
        || t.starts_with("● ")
        || t.starts_with("※ ")
    {
        return true;
    }
    let bytes = t.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_digit() && (bytes[1] == b'.' || bytes[1] == b')')
}

fn build_table_from_grid(
    grid: &DetectedGrid,
    text_runs: &[PdfTextRun],
    consumed_run: &mut [bool],
    doc: &mut Document,
    interner: &mut StyleInterner,
) -> Option<Table> {
    let row_count = grid.row_count() as u16;
    let col_count = grid.col_count() as u16;
    if row_count == 0 || col_count == 0 || grid.cells.is_empty() {
        return None;
    }

    let mut cell_run_indices: Vec<Vec<usize>> = vec![Vec::new(); grid.cells.len()];
    let mut matched_runs = 0usize;

    for (idx, run) in text_runs.iter().enumerate() {
        if consumed_run[idx] {
            continue;
        }
        let x_probe = run.x + (run.width * 0.15).min(6.0);
        let y_probe = run.y_top - run.font_size * 0.30;
        if x_probe < grid.min_x() - 2.0
            || x_probe > grid.max_x() + 2.0
            || y_probe < grid.min_y() - 2.0
            || y_probe > grid.max_y() + 2.0
        {
            continue;
        }
        let col = find_interval(&grid.xs, x_probe, 2.0);
        let row = find_interval(&grid.ys, y_probe, 2.0);
        if let (Some(r), Some(c)) = (row, col)
            && let Some(&owner_cell_idx) = grid.owner.get(r).and_then(|rw| rw.get(c))
        {
            cell_run_indices[owner_cell_idx].push(idx);
            matched_runs += 1;
        }
    }

    // Ignore empty decorative 2-cell graphics with no text unless it's a real multi-row grid (>= 4 cells).
    if matched_runs == 0 && (usize::from(row_count) * usize::from(col_count)) < 4 {
        return None;
    }

    for idxs in &cell_run_indices {
        for &idx in idxs {
            consumed_run[idx] = true;
        }
    }

    let total_width = HwpUnit::from_pt((grid.max_x() - grid.min_x()).max(24.0));
    let total_height = HwpUnit::from_pt((grid.max_y() - grid.min_y()).max(12.0));
    let mut rows: Vec<TableRow> = (0..row_count as usize)
        .map(|_| TableRow { cells: Vec::new() })
        .collect();

    let default_edge = BorderEdge {
        kind: BorderLineKind::Solid,
        width: HwpUnit::from_mm(0.12),
        color: ColorRef::BLACK,
    };

    for (cell_idx, spec) in grid.cells.iter().enumerate() {
        let left_edge = spec
            .left
            .map(|e| e.to_border_edge())
            .unwrap_or_else(|| BorderEdge {
                kind: BorderLineKind::None,
                ..default_edge
            });
        let right_edge = spec
            .right
            .map(|e| e.to_border_edge())
            .unwrap_or_else(|| BorderEdge {
                kind: BorderLineKind::None,
                ..default_edge
            });
        let top_edge = spec
            .top
            .map(|e| e.to_border_edge())
            .unwrap_or_else(|| BorderEdge {
                kind: BorderLineKind::None,
                ..default_edge
            });
        let bottom_edge = spec
            .bottom
            .map(|e| e.to_border_edge())
            .unwrap_or_else(|| BorderEdge {
                kind: BorderLineKind::None,
                ..default_edge
            });

        let border_fill_id = interner.intern_cell_border_edges(
            doc,
            left_edge,
            right_edge,
            top_edge,
            bottom_edge,
            spec.bg_color,
        );

        let cell_runs: Vec<PdfTextRun> = cell_run_indices[cell_idx]
            .iter()
            .map(|&idx| text_runs[idx].clone())
            .collect();
        let cell_lines = cluster_runs_into_lines(&cell_runs);
        let mut paragraphs = Vec::new();
        for line in &cell_lines {
            let runs = line_to_runs(line, doc, interner);
            if !runs.is_empty() {
                paragraphs.push(Paragraph {
                    runs,
                    ..Paragraph::default()
                });
            }
        }
        if paragraphs.is_empty() {
            paragraphs.push(Paragraph::default());
        }

        let cell_w = HwpUnit::from_pt((spec.x1 - spec.x0).max(8.0));
        let cell_h = HwpUnit::from_pt((spec.y1 - spec.y0).max(8.0));

        rows[spec.row].cells.push(TableCell {
            col: spec.col as u16,
            row: spec.row as u16,
            col_span: spec.col_span as u16,
            row_span: spec.row_span as u16,
            width: cell_w,
            height: cell_h,
            border_fill_id,
            margin: Margins {
                left: HwpUnit::from_mm(1.8),
                right: HwpUnit::from_mm(1.8),
                top: HwpUnit::from_mm(1.0),
                bottom: HwpUnit::from_mm(1.0),
            },
            vertical_align: VerticalAlign::Center,
            is_header: spec.row == 0 && spec.bg_color.is_some(),
            formula: None,
            paragraphs,
        });
    }

    Some(Table {
        id: interner.alloc_table_id(),
        row_count,
        col_count,
        width: total_width,
        height: total_height,
        cell_spacing: HwpUnit::ZERO,
        page_break: TablePageBreak::Cell,
        repeat_header: true,
        treat_as_char: true,
        wrap_mode: TextWrapMode::TopAndBottom,
        outer_margin: Margins {
            left: HwpUnit::ZERO,
            right: HwpUnit::ZERO,
            top: HwpUnit::from_mm(1.5),
            bottom: HwpUnit::from_mm(1.5),
        },
        border_fill_id: 1,
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fidelity_page_def_preserves_margins_above_90pt_and_filters_glyph_sized_rects() {
        let page = PdfPageContent {
            page_width_pt: 595.28,
            page_height_pt: 841.89,
            text_runs: vec![PdfTextRun {
                text: "Sample body text".to_string(),
                x: 85.0,
                y_top: 112.0,
                width: 120.0,
                font_size: 10.0,
                font_name: "Helvetica".to_string(),
                bold: false,
                italic: false,
                rise_pt: 0.0,
                color: ColorRef::BLACK,
                rotation_deg: 0.0,
                rendering_mode: 0,
            }],
            line_segments: Vec::new(),
            filled_rects: vec![
                // Tiny 8x8pt glyph-box rect must be ignored
                PdfFilledRect {
                    x: 86.0,
                    y_top: 100.0,
                    width: 8.0,
                    height: 8.0,
                    color: ColorRef::BLACK,
                },
                // Real callout banner rect must be preserved
                PdfFilledRect {
                    x: 85.0,
                    y_top: 200.0,
                    width: 240.0,
                    height: 36.0,
                    color: ColorRef::rgb(220, 235, 250),
                },
            ],
            images: Vec::new(),
        };

        let pd = build_page_def(&page, ImportProfile::Fidelity);
        // 112.0 - 10.0 * 0.85 - 7.5 (TextBox top pad compensation) = 96.0pt (> 90pt previous clamp)
        assert!(
            pd.margins.top.to_pt() > 93.0 && pd.margins.top.to_pt() < 99.0,
            "expected Fidelity top margin ~96.0pt, got {}",
            pd.margins.top.to_pt()
        );

        let mut out = Vec::new();
        emit_fidelity_vector_shapes(
            &page.line_segments,
            &page.filled_rects,
            &[],
            page.page_width_pt,
            page.page_height_pt,
            &mut out,
        );
        assert_eq!(
            out.len(),
            1,
            "tiny glyph-sized rect must be filtered while real callout banner is preserved"
        );
    }
}
