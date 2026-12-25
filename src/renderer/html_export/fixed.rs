//! Print-ready fixed-layout HTML5 renderer from Paint IR v2 [`PaintDocument`] or [`LayoutPage`]s.
//!
//! Combines:
//! - `@page` print CSS and responsive mm page frames preserving per-page orientation/dimensions
//! - Inline layered Paint IR v2 SVG artwork per page
//! - Transparent selectable [`TextSourceTable`] text overlay scaled to each page frame
//! - Clickable hyperlink annotation layer (external safe URIs + internal `#page-N` jumps)
//! - Interactive hierarchical Table-of-Contents sidebar built from `PaintDocument.bookmarks`

use crate::model::{Document, HeadingKind};
use crate::paint::{
    BookmarkNode, LinkAnnotation, LinkTarget, LogicalPos, PaintDocument, PaintOp, PaintPage,
    RenderProfile, TextSourceTable, build_page_layer_tree,
};
use crate::renderer::fast_fmt::write_f2;
use crate::renderer::pagination::{LayoutPage, paginate_document};
use crate::renderer::svg::{SvgRenderOptions, render_scene_tree_to_svg_with_options};
use crate::serializer::hwpx::xml_esc;
use std::fmt::Write as _;

const PX_TO_MM: f64 = 25.4 / 96.0;

/// Configuration options for fixed-layout HTML5 export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedHtmlOptions {
    pub title: Option<String>,
    pub lang: String,
    pub include_toc_sidebar: bool,
    pub include_text_overlay: bool,
    pub text_as_paths_svg: bool,
    pub embed_styles: bool,
}

impl Default for FixedHtmlOptions {
    fn default() -> Self {
        Self {
            title: None,
            lang: "ko".to_string(),
            include_toc_sidebar: true,
            include_text_overlay: true,
            text_as_paths_svg: false,
            embed_styles: true,
        }
    }
}

/// Render a Paint IR v2 [`PaintDocument`] into a standalone, print-ready fixed-layout HTML5 document.
pub fn render_paint_document_to_fixed_html(
    doc: &PaintDocument,
    options: &FixedHtmlOptions,
) -> String {
    let title = options
        .title
        .as_deref()
        .filter(|t| !t.is_empty())
        .unwrap_or("Document");
    let show_toc = options.include_toc_sidebar && !doc.bookmarks.is_empty();

    let mut out = String::with_capacity(8192 + doc.pages.len() * 4096);
    out.push_str("<!DOCTYPE html>\n<html lang=\"");
    out.push_str(&xml_esc(&options.lang));
    out.push_str("\">\n<head>\n  <meta charset=\"UTF-8\">\n");
    out.push_str("  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n");
    out.push_str("  <title>");
    out.push_str(&xml_esc(title));
    out.push_str("</title>\n");

    if options.embed_styles {
        out.push_str("  <style>\n");
        out.push_str(FIXED_HTML_CSS);
        if let Some(first) = doc.pages.first() {
            let w_mm = first.width_px * PX_TO_MM;
            let h_mm = first.height_px * PX_TO_MM;
            out.push_str("@page { size: ");
            write_f2(&mut out, w_mm);
            out.push_str("mm ");
            write_f2(&mut out, h_mm);
            out.push_str("mm; margin: 0; }\n");
        }
        out.push_str("  </style>\n");
    }

    out.push_str("</head>\n<body>\n");
    out.push_str("<div class=\"hwp-viewer-shell\">\n");

    if show_toc {
        out.push_str("  <aside class=\"hwp-toc-sidebar\" aria-label=\"Table of Contents\">\n");
        out.push_str("    <h2 class=\"hwp-toc-heading\">Contents</h2>\n");
        out.push_str("    <nav class=\"hwp-toc-nav\">\n");
        emit_bookmark_list(&mut out, &doc.bookmarks, 6);
        out.push_str("    </nav>\n");
        out.push_str("  </aside>\n");
    }

    out.push_str("  <main class=\"hwp-pages-stage\" role=\"main\">\n");

    let svg_opts = SvgRenderOptions {
        text_as_paths: options.text_as_paths_svg,
        embed_fonts: true,
        include_debug: false,
        ..SvgRenderOptions::default()
    };

    for page in &doc.pages {
        let page_num = page.page_index + 1;
        let w_px = page.width_px.max(1.0);
        let h_px = page.height_px.max(1.0);
        let w_mm = w_px * PX_TO_MM;
        let h_mm = h_px * PX_TO_MM;

        let _ = write!(
            out,
            "    <section id=\"page-{page_num}\" class=\"hwp-page-frame\" data-page-index=\"{}\" aria-label=\"Page {page_num}\" style=\"width:",
            page.page_index
        );
        write_f2(&mut out, w_mm);
        out.push_str("mm;height:");
        write_f2(&mut out, h_mm);
        out.push_str("mm;aspect-ratio:");
        write_f2(&mut out, w_px);
        out.push('/');
        write_f2(&mut out, h_px);
        out.push_str(";\">\n");

        // 1. Inline layered SVG artwork (omit XML prolog for clean HTML5 embedding).
        out.push_str("      <div class=\"hwp-svg-layer\" aria-hidden=\"");
        let text_entries = doc.text_sources.entries_on_page(page.page_index);
        let has_overlay = options.include_text_overlay && !text_entries.is_empty();
        out.push_str(if has_overlay { "true" } else { "false" });
        out.push_str("\">\n");

        let mut merged_links = page.links.clone();
        if merged_links.is_empty() && !page.tree.links.is_empty() {
            merged_links.extend(page.tree.links.iter().cloned());
        }
        // Render SVG without duplicate link overlays when we emit the dedicated HTML link layer.
        let raw_svg =
            render_scene_tree_to_svg_with_options(&page.tree, &doc.resources, &[], &svg_opts);
        let inline_svg = strip_xml_prolog(&raw_svg);
        out.push_str(inline_svg);
        out.push_str("      </div>\n");

        // 2. Transparent selectable TextSourceTable overlay.
        if has_overlay {
            emit_text_overlay(&mut out, &text_entries, w_px, h_px);
        }

        // 3. Clickable HTML5 annotation links layer.
        if !merged_links.is_empty() {
            emit_html_link_layer(&mut out, &merged_links, w_px, h_px);
        }

        out.push_str("    </section>\n");
    }

    out.push_str("  </main>\n");
    out.push_str("</div>\n</body>\n</html>\n");
    out
}

/// Render legacy paginated [`LayoutPage`] slices into standalone print-ready fixed-layout HTML5.
pub fn render_layout_pages_to_fixed_html(
    pages: &[LayoutPage],
    options: &FixedHtmlOptions,
) -> String {
    let mut paint_doc = PaintDocument::new(1, RenderProfile::Screen);
    let mut text_table = TextSourceTable::new();

    for (p_idx, lp) in pages.iter().enumerate() {
        let v1 = build_page_layer_tree(lp, 1);
        let mut run_idx = 0usize;
        for layer in &v1.layers {
            for op in &layer.ops {
                match op {
                    PaintOp::TextRun {
                        x,
                        y,
                        text,
                        font_size_px,
                        width_px,
                        ..
                    }
                    | PaintOp::RotatedTextRun {
                        x,
                        y,
                        text,
                        font_size_px,
                        width_px,
                        ..
                    } if !text.is_empty() => {
                        let h = (*font_size_px * 1.15).max(8.0);
                        let top_y = (*y - *font_size_px * 0.85).max(0.0);
                        text_table.insert_run(
                            LogicalPos::new(0, p_idx, run_idx),
                            lp.page_index,
                            *x,
                            top_y,
                            width_px.max(1.0),
                            h,
                            *y,
                            text.clone(),
                        );
                        run_idx += text.chars().count();
                    }
                    _ => {}
                }
            }
        }
        paint_doc.add_page(PaintPage::from_v1(&v1));
    }
    paint_doc.text_sources = text_table;
    render_paint_document_to_fixed_html(&paint_doc, options)
}

/// Paginate a [`Document`] and render it to print-ready fixed-layout HTML5 with auto-extracted bookmarks.
pub fn render_document_to_fixed_html(doc: &Document, options: &FixedHtmlOptions) -> String {
    let pages = paginate_document(doc);
    let mut paint_doc = PaintDocument::new(1, RenderProfile::Screen);
    let mut text_table = TextSourceTable::new();

    for (p_idx, lp) in pages.iter().enumerate() {
        let v1 = build_page_layer_tree(lp, 1);
        let mut char_off = 0usize;
        for layer in &v1.layers {
            for op in &layer.ops {
                if let PaintOp::TextRun {
                    x,
                    y,
                    text,
                    font_size_px,
                    width_px,
                    ..
                } = op
                    && !text.is_empty()
                {
                    let h = (*font_size_px * 1.15).max(8.0);
                    let top_y = (*y - *font_size_px * 0.85).max(0.0);
                    text_table.insert_run(
                        LogicalPos::new(0, p_idx, char_off),
                        lp.page_index,
                        *x,
                        top_y,
                        width_px.max(1.0),
                        h,
                        *y,
                        text.clone(),
                    );
                    char_off += text.chars().count();
                }
            }
        }
        paint_doc.add_page(PaintPage::from_v1(&v1));
    }
    paint_doc.text_sources = text_table;

    // Populate top-level outline bookmarks from Document outline headings.
    for sec in &doc.sections {
        for para in &sec.paragraphs {
            let ps = doc.doc_info.para_shape(para.para_shape_id);
            if ps.heading_kind == HeadingKind::Outline {
                let text = para.plain_text();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    paint_doc.bookmarks.push(BookmarkNode::new(trimmed, 0, 0.0));
                }
            }
        }
    }

    let mut effective_opts = options.clone();
    if effective_opts.title.is_none() && !doc.summary.title.is_empty() {
        effective_opts.title = Some(doc.summary.title.clone());
    }
    render_paint_document_to_fixed_html(&paint_doc, &effective_opts)
}

fn strip_xml_prolog(svg: &str) -> &str {
    if let Some(rest) = svg.strip_prefix("<?xml")
        && let Some(end) = rest.find("?>")
    {
        return rest[end + 2..].trim_start_matches(['\r', '\n']);
    }
    svg
}

fn emit_bookmark_list(out: &mut String, nodes: &[BookmarkNode], indent: usize) {
    if nodes.is_empty() {
        return;
    }
    let pad = " ".repeat(indent);
    out.push_str(&pad);
    out.push_str("<ol class=\"hwp-toc-list\">\n");
    for node in nodes {
        let target_page = node.page + 1;
        out.push_str(&pad);
        let _ = write!(
            out,
            "  <li><a href=\"#page-{target_page}\" data-page=\"{}\" data-y=\"",
            node.page
        );
        write_f2(out, node.y);
        out.push_str("\">");
        out.push_str(&xml_esc(&node.title));
        out.push_str("</a>");
        if !node.children.is_empty() {
            out.push('\n');
            emit_bookmark_list(out, &node.children, indent + 4);
            out.push_str(&pad);
            out.push_str("  </li>\n");
        } else {
            out.push_str("</li>\n");
        }
    }
    out.push_str(&pad);
    out.push_str("</ol>\n");
}

fn emit_text_overlay(
    out: &mut String,
    entries: &[&crate::paint::VisualGlyphBox],
    page_w: f64,
    page_h: f64,
) {
    out.push_str("      <div class=\"hwp-text-layer\" aria-label=\"Selectable document text\">\n");
    for entry in entries {
        if entry.text.is_empty() {
            continue;
        }
        let left_pct = (entry.x / page_w * 100.0).clamp(0.0, 100.0);
        let top_pct = (entry.y / page_h * 100.0).clamp(0.0, 100.0);
        let width_pct = (entry.width / page_w * 100.0).clamp(0.0, 100.0);
        let height_pct = (entry.height / page_h * 100.0).clamp(0.0, 100.0);
        let fs_px = (entry.height * 0.82).clamp(6.0, 144.0);

        let _ = write!(
            out,
            "        <span class=\"hwp-text-run\" data-source-id=\"{}\" data-section=\"{}\" data-para=\"{}\" data-char-offset=\"{}\" style=\"left:",
            entry.id.0,
            entry.logical_start.section_idx,
            entry.logical_start.para_idx,
            entry.logical_start.char_offset
        );
        write_f2(out, left_pct);
        out.push_str("%;top:");
        write_f2(out, top_pct);
        out.push_str("%;width:");
        write_f2(out, width_pct);
        out.push_str("%;height:");
        write_f2(out, height_pct);
        out.push_str("%;font-size:");
        write_f2(out, fs_px);
        out.push_str("px;\"");
        if entry.is_rtl {
            out.push_str(" dir=\"rtl\"");
        }
        out.push('>');
        out.push_str(&xml_esc(&entry.text));
        out.push_str("</span>\n");
    }
    out.push_str("      </div>\n");
}

fn emit_html_link_layer(out: &mut String, links: &[LinkAnnotation], page_w: f64, page_h: f64) {
    let safe_links: Vec<&LinkAnnotation> = links.iter().filter(|l| l.is_safe_target()).collect();
    if safe_links.is_empty() {
        return;
    }
    out.push_str("      <div class=\"hwp-link-layer\">\n");
    for link in safe_links {
        let left_pct = (link.rect.x / page_w * 100.0).clamp(0.0, 100.0);
        let top_pct = (link.rect.y / page_h * 100.0).clamp(0.0, 100.0);
        let width_pct = (link.rect.width / page_w * 100.0).clamp(0.0, 100.0);
        let height_pct = (link.rect.height / page_h * 100.0).clamp(0.0, 100.0);

        out.push_str("        <a class=\"hwp-link-hotspot\" href=\"");
        match &link.target {
            LinkTarget::Uri(url) => {
                out.push_str(&xml_esc(url));
                out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer\"");
            }
            LinkTarget::InternalDest { page, .. } => {
                let _ = write!(out, "#page-{}\"", page + 1);
            }
        }
        if let Some(title) = &link.title {
            out.push_str(" title=\"");
            out.push_str(&xml_esc(title));
            out.push('"');
            out.push_str(" aria-label=\"");
            out.push_str(&xml_esc(title));
            out.push('"');
        }
        out.push_str(" style=\"left:");
        write_f2(out, left_pct);
        out.push_str("%;top:");
        write_f2(out, top_pct);
        out.push_str("%;width:");
        write_f2(out, width_pct);
        out.push_str("%;height:");
        write_f2(out, height_pct);
        out.push_str("%;\"></a>\n");
    }
    out.push_str("      </div>\n");
}

const FIXED_HTML_CSS: &str = r#"*, *::before, *::after { box-sizing: border-box; }
html, body { margin: 0; padding: 0; background: #e5e7eb; color: #111827; font-family: "Noto Sans KR", "Malgun Gothic", sans-serif; }
.hwp-viewer-shell { display: flex; min-height: 100vh; }
.hwp-toc-sidebar { width: 260px; flex-shrink: 0; position: sticky; top: 0; height: 100vh; overflow-y: auto; background: #ffffff; border-right: 1px solid #d1d5db; padding: 16px; }
.hwp-toc-heading { margin: 0 0 12px; font-size: 14px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.04em; color: #374151; }
.hwp-toc-list { list-style: none; margin: 0; padding-left: 12px; }
.hwp-toc-nav > .hwp-toc-list { padding-left: 0; }
.hwp-toc-list li { margin: 4px 0; }
.hwp-toc-list a { color: #1f2937; text-decoration: none; font-size: 13px; display: block; padding: 3px 6px; border-radius: 4px; }
.hwp-toc-list a:hover { background: #f3f4f6; color: #1d4ed8; }
.hwp-pages-stage { flex: 1; display: flex; flex-direction: column; align-items: center; gap: 20px; padding: 24px 16px; }
.hwp-page-frame { position: relative; background: #ffffff; box-shadow: 0 2px 12px rgba(0,0,0,0.14); max-width: 100%; overflow: hidden; }
.hwp-svg-layer { position: absolute; inset: 0; width: 100%; height: 100%; }
.hwp-svg-layer svg { width: 100%; height: 100%; display: block; }
.hwp-text-layer { position: absolute; inset: 0; z-index: 2; pointer-events: auto; }
.hwp-text-run { position: absolute; color: transparent; white-space: pre; line-height: 1; user-select: text; -webkit-user-select: text; }
.hwp-text-run::selection { background: rgba(37, 99, 235, 0.28); color: transparent; }
.hwp-link-layer { position: absolute; inset: 0; z-index: 3; pointer-events: none; }
.hwp-link-hotspot { position: absolute; display: block; pointer-events: auto; border-radius: 2px; }
.hwp-link-hotspot:hover { background: rgba(37, 99, 235, 0.10); outline: 1px solid rgba(37, 99, 235, 0.35); }
@media (max-width: 900px) {
  .hwp-viewer-shell { flex-direction: column; }
  .hwp-toc-sidebar { position: static; width: 100%; height: auto; border-right: none; border-bottom: 1px solid #d1d5db; }
}
@media print {
  html, body { background: #ffffff; }
  .hwp-toc-sidebar { display: none !important; }
  .hwp-pages-stage { padding: 0; gap: 0; display: block; }
  .hwp-page-frame { box-shadow: none; margin: 0; page-break-after: always; break-after: page; }
  .hwp-page-frame:last-child { page-break-after: auto; break-after: auto; }
}
"#;
