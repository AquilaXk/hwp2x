//! Zero-CDN, self-contained single-file interactive HTML5 Document Viewer (`viewer_bundle.rs`).
//!
//! Bundles into a single offline-ready HTML5 file with **zero** external JS/CSS/font CDN links:
//! - Rendered pages (inline accessible SVG + transparent selectable/searchable text overlay + safe links)
//! - Embedded JSON manifest (`#hwp-viewer-data`) with TOC, page geometry, and full-text search index
//! - Live interactive sidebar Table of Contents with active-page sync & mobile drawer toggle
//! - Client-side instant text search + DOM-safe `<mark>` highlighting & next/prev match navigation
//! - Zoom controls (`FitWidth`, `FitPage`, `50%–200%` presets + zoom in/out buttons)
//! - Dark mode toggle (`Auto` / `Light` / `Dark` + `prefers-color-scheme: dark`)
//! - Print button (`window.print()`) with clean `@page` / `@media print` output

use crate::model::{Document, HeadingKind};
use crate::paint::{
    BookmarkNode, LinkAnnotation, LinkTarget, LogicalPos, PaintDocument, PaintOp, PaintPage,
    RenderProfile, TextSourceTable, VisualGlyphBox, build_page_layer_tree,
};
use crate::renderer::fast_fmt::write_f2;
use crate::renderer::html_export::pro::svg_a11y::{
    AccessibleSvgOptions, render_paint_page_accessible_svg,
};
use crate::renderer::html_export::pro::{PX_TO_MM, strip_xml_prolog, write_json_escaped_string};
use crate::renderer::pagination::paginate_document;
use crate::renderer::svg::{SvgRenderOptions, render_scene_tree_to_svg_with_options};
use crate::serializer::hwpx::xml_esc;
use std::fmt::Write as _;

/// Initial zoom mode for the standalone HTML5 document viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ZoomMode {
    #[default]
    FitWidth,
    FitPage,
    /// Fixed zoom percentage clamped to `50..=200`.
    Percent(u16),
}

impl ZoomMode {
    /// Canonical string identifier consumed by the inline viewer script and `<select>`.
    pub fn as_viewer_value(self) -> String {
        match self {
            Self::FitWidth => "fit-width".to_string(),
            Self::FitPage => "fit-page".to_string(),
            Self::Percent(p) => p.clamp(50, 200).to_string(),
        }
    }
}

/// Initial color theme for the standalone HTML5 document viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewerTheme {
    #[default]
    Auto,
    Light,
    Dark,
}

impl ViewerTheme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// Configuration options for [`render_standalone_viewer_html`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandaloneViewerOptions {
    pub title: Option<String>,
    pub lang: String,
    pub default_zoom: ZoomMode,
    pub default_theme: ViewerTheme,
    pub show_toc_sidebar: bool,
    pub include_search: bool,
    pub include_print_button: bool,
    pub accessible_svg: bool,
    pub text_as_paths_svg: bool,
}

impl Default for StandaloneViewerOptions {
    fn default() -> Self {
        Self {
            title: None,
            lang: "ko".to_string(),
            default_zoom: ZoomMode::FitWidth,
            default_theme: ViewerTheme::Auto,
            show_toc_sidebar: true,
            include_search: true,
            include_print_button: true,
            accessible_svg: true,
            text_as_paths_svg: false,
        }
    }
}

struct FlatTocItem {
    id: String,
    title: String,
    level: u8,
    page: usize,
    y: f64,
}

/// Paginate a [`Document`] and render a zero-CDN, single-file interactive HTML5 Document Viewer.
pub fn render_standalone_viewer_html(doc: &Document, options: &StandaloneViewerOptions) -> String {
    let pages = paginate_document(doc);
    let mut paint_doc = PaintDocument::new(1, RenderProfile::Screen);
    let mut text_table = TextSourceTable::new();

    for (p_idx, lp) in pages.iter().enumerate() {
        let v1 = build_page_layer_tree(lp, 1);
        let mut char_off = 0usize;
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
                    _ => {}
                }
            }
        }
        paint_doc.add_page(PaintPage::from_v1(&v1));
    }
    paint_doc.text_sources = text_table;

    // Extract hierarchical outline bookmarks matching each heading's paginated page when possible.
    for sec in &doc.sections {
        for para in &sec.paragraphs {
            let ps = doc.doc_info.para_shape(para.para_shape_id);
            if ps.heading_kind == HeadingKind::Outline {
                let text = para.plain_text();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    let target_page = find_heading_page(&paint_doc, trimmed).unwrap_or(0);
                    let mut node = BookmarkNode::new(trimmed, target_page, 0.0);
                    // Preserve outline depth in children nesting if desired; keep flat top-level
                    // bookmark with level metadata inferred during TOC flattening.
                    if ps.heading_level > 1
                        && let Some(parent) = paint_doc.bookmarks.last_mut()
                    {
                        parent.children.push(node);
                    } else {
                        node.page = target_page;
                        paint_doc.bookmarks.push(node);
                    }
                }
            }
        }
    }

    let mut effective_opts = options.clone();
    if effective_opts.title.is_none() && !doc.summary.title.is_empty() {
        effective_opts.title = Some(doc.summary.title.clone());
    }
    render_paint_document_to_standalone_viewer_html(&paint_doc, &effective_opts)
}

/// Render a Paint IR v2 [`PaintDocument`] into a zero-CDN, single-file interactive HTML5 Document Viewer.
pub fn render_paint_document_to_standalone_viewer_html(
    doc: &PaintDocument,
    options: &StandaloneViewerOptions,
) -> String {
    let title = options
        .title
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("Document Viewer");
    let page_count = doc.pages.len();
    let zoom_val = options.default_zoom.as_viewer_value();
    let theme_attr = match options.default_theme {
        ViewerTheme::Auto => "",
        ViewerTheme::Light => " data-theme=\"light\"",
        ViewerTheme::Dark => " data-theme=\"dark\"",
    };

    let mut flat_toc = Vec::new();
    flatten_bookmarks(&doc.bookmarks, 1, &mut flat_toc);

    // Collect plain searchable text per page from TextSourceTable (or fallback to DrawText scan).
    let page_texts: Vec<String> = doc
        .pages
        .iter()
        .map(|page| extract_page_plain_text(doc, page))
        .collect();

    let mut out = String::with_capacity(16384 + page_count * 6144);
    out.push_str("<!DOCTYPE html>\n<html lang=\"");
    out.push_str(&xml_esc(&options.lang));
    out.push('"');
    out.push_str(theme_attr);
    out.push_str(">\n<head>\n  <meta charset=\"UTF-8\">\n");
    out.push_str("  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n");
    out.push_str("  <meta name=\"color-scheme\" content=\"light dark\">\n");
    out.push_str("  <title>");
    out.push_str(&xml_esc(title));
    out.push_str("</title>\n  <style>\n");
    out.push_str(VIEWER_CSS);
    if let Some(first) = doc.pages.first() {
        let w_mm = first.width_px.max(1.0) * PX_TO_MM;
        let h_mm = first.height_px.max(1.0) * PX_TO_MM;
        out.push_str("@page { size: ");
        write_f2(&mut out, w_mm);
        out.push_str("mm ");
        write_f2(&mut out, h_mm);
        out.push_str("mm; margin: 0; }\n");
    }
    out.push_str("  </style>\n</head>\n<body>\n");

    // Top Interactive Toolbar
    out.push_str(
        "<header class=\"hwp-toolbar\" role=\"toolbar\" aria-label=\"Document Viewer Controls\">\n",
    );
    out.push_str("  <div class=\"hwp-toolbar-group hwp-toolbar-left\">\n");
    if options.show_toc_sidebar {
        out.push_str("    <button type=\"button\" id=\"hwp-toc-toggle\" class=\"hwp-btn\" aria-expanded=\"true\" aria-controls=\"hwp-sidebar\" title=\"Toggle Table of Contents\">&#9776; TOC</button>\n");
    }
    out.push_str("    <span class=\"hwp-doc-title\" title=\"");
    out.push_str(&xml_esc(title));
    out.push_str("\">");
    out.push_str(&xml_esc(title));
    out.push_str("</span>\n");
    out.push_str("  </div>\n");

    // Center Search & Page Navigation
    out.push_str("  <div class=\"hwp-toolbar-group hwp-toolbar-center\">\n");
    if options.include_search {
        out.push_str("    <div class=\"hwp-search-box\" role=\"search\">\n");
        out.push_str("      <input type=\"search\" id=\"hwp-search-input\" class=\"hwp-search-input\" placeholder=\"Search document...\" aria-label=\"Search document text\" autocomplete=\"off\">\n");
        out.push_str("      <span id=\"hwp-search-count\" class=\"hwp-search-count\" aria-live=\"polite\">0 / 0</span>\n");
        out.push_str("      <button type=\"button\" id=\"hwp-search-prev\" class=\"hwp-btn hwp-btn-sm\" aria-label=\"Previous match\" title=\"Previous match\">&#9650;</button>\n");
        out.push_str("      <button type=\"button\" id=\"hwp-search-next\" class=\"hwp-btn hwp-btn-sm\" aria-label=\"Next match\" title=\"Next match\">&#9660;</button>\n");
        out.push_str("    </div>\n");
    }
    let _ = writeln!(
        out,
        "    <div class=\"hwp-page-nav\" aria-label=\"Page Navigation\">"
    );
    out.push_str("      <button type=\"button\" id=\"hwp-page-prev\" class=\"hwp-btn hwp-btn-sm\" aria-label=\"Previous page\">&#8249;</button>\n");
    let _ = writeln!(
        out,
        "      <span id=\"hwp-page-indicator\" class=\"hwp-page-indicator\" aria-live=\"polite\">1 / {}</span>",
        page_count.max(1)
    );
    out.push_str("      <button type=\"button\" id=\"hwp-page-next\" class=\"hwp-btn hwp-btn-sm\" aria-label=\"Next page\">&#8250;</button>\n");
    out.push_str("    </div>\n");
    out.push_str("  </div>\n");

    // Right Zoom, Theme & Print Controls
    out.push_str("  <div class=\"hwp-toolbar-group hwp-toolbar-right\">\n");
    out.push_str("    <div class=\"hwp-zoom-controls\" aria-label=\"Zoom Controls\">\n");
    out.push_str("      <button type=\"button\" id=\"hwp-zoom-out\" class=\"hwp-btn hwp-btn-sm\" aria-label=\"Zoom out\" title=\"Zoom out\">&minus;</button>\n");
    out.push_str(
        "      <select id=\"hwp-zoom-select\" class=\"hwp-select\" aria-label=\"Zoom level\">\n",
    );
    for (val, label) in [
        ("fit-width", "FitWidth"),
        ("fit-page", "FitPage"),
        ("50", "50%"),
        ("75", "75%"),
        ("100", "100%"),
        ("125", "125%"),
        ("150", "150%"),
        ("175", "175%"),
        ("200", "200%"),
    ] {
        let selected = if zoom_val == val { " selected" } else { "" };
        let _ = writeln!(
            out,
            "        <option value=\"{val}\"{selected}>{label}</option>"
        );
    }
    out.push_str("      </select>\n");
    out.push_str("      <button type=\"button\" id=\"hwp-zoom-in\" class=\"hwp-btn hwp-btn-sm\" aria-label=\"Zoom in\" title=\"Zoom in\">+</button>\n");
    out.push_str("    </div>\n");

    let dark_pressed = if options.default_theme == ViewerTheme::Dark {
        "true"
    } else {
        "false"
    };
    let _ = writeln!(
        out,
        "    <button type=\"button\" id=\"hwp-theme-toggle\" class=\"hwp-btn\" aria-pressed=\"{dark_pressed}\" title=\"Toggle dark mode\">Theme</button>"
    );
    if options.include_print_button {
        out.push_str("    <button type=\"button\" id=\"hwp-print-btn\" class=\"hwp-btn hwp-btn-primary\" title=\"Print document\">Print</button>\n");
    }
    out.push_str("  </div>\n</header>\n");

    // Viewer Workspace Shell (Sidebar TOC + Pages Stage)
    out.push_str("<div class=\"hwp-viewer-body\">\n");
    if options.show_toc_sidebar {
        out.push_str(
            "  <aside id=\"hwp-sidebar\" class=\"hwp-sidebar\" aria-label=\"Table of Contents\">\n",
        );
        out.push_str("    <div class=\"hwp-sidebar-head\">Contents</div>\n");
        out.push_str("    <nav id=\"hwp-toc-nav\" class=\"hwp-toc-nav\">\n");
        if flat_toc.is_empty() {
            out.push_str("      <ol class=\"hwp-toc-list\">\n");
            for page in &doc.pages {
                let pnum = page.page_index + 1;
                let _ = writeln!(
                    out,
                    "        <li class=\"hwp-toc-item hwp-toc-l1\"><a href=\"#page-{pnum}\" data-page=\"{}\">Page {pnum}</a></li>",
                    page.page_index
                );
            }
            out.push_str("      </ol>\n");
        } else {
            out.push_str("      <ol class=\"hwp-toc-list\">\n");
            for item in &flat_toc {
                let target_page = item.page + 1;
                let _ = writeln!(
                    out,
                    "        <li class=\"hwp-toc-item hwp-toc-l{}\"><a id=\"{}\" href=\"#page-{target_page}\" data-page=\"{}\">{}</a></li>",
                    item.level.clamp(1, 6),
                    xml_esc(&item.id),
                    item.page,
                    xml_esc(&item.title)
                );
            }
            out.push_str("      </ol>\n");
        }
        out.push_str("    </nav>\n  </aside>\n");
    }

    // Main Pages Stage
    out.push_str("  <main id=\"hwp-stage\" class=\"hwp-stage\" role=\"main\" tabindex=\"0\">\n");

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
            "    <div class=\"hwp-page-slot\" data-page-index=\"{}\">\n      <section id=\"page-{page_num}\" class=\"hwp-viewer-page\" data-page-index=\"{}\" data-width-px=\"",
            page.page_index, page.page_index
        );
        write_f2(&mut out, w_px);
        out.push_str("\" data-height-px=\"");
        write_f2(&mut out, h_px);
        let _ = write!(out, "\" aria-label=\"Page {page_num}\" style=\"width:");
        write_f2(&mut out, w_px);
        out.push_str("px;height:");
        write_f2(&mut out, h_px);
        out.push_str("px;--page-w-mm:");
        write_f2(&mut out, w_mm);
        out.push_str("mm;--page-h-mm:");
        write_f2(&mut out, h_mm);
        out.push_str("mm;\">\n");

        let text_entries = doc.text_sources.entries_on_page(page.page_index);
        let has_overlay = !text_entries.is_empty();

        out.push_str("        <div class=\"hwp-svg-layer\" aria-hidden=\"");
        out.push_str(if has_overlay { "true" } else { "false" });
        out.push_str("\">\n");

        let raw_svg = if options.accessible_svg {
            let a11y_opts = AccessibleSvgOptions {
                title: Some(format!("{title} - Page {page_num}")),
                lang: options.lang.clone(),
                include_xml_prolog: false,
                include_focus_styles: false,
                include_reading_order_layer: !has_overlay,
                text_as_paths: options.text_as_paths_svg,
                ..AccessibleSvgOptions::default()
            };
            render_paint_page_accessible_svg(
                page,
                &doc.resources,
                Some(&doc.text_sources),
                &a11y_opts,
            )
        } else {
            render_scene_tree_to_svg_with_options(&page.tree, &doc.resources, &[], &svg_opts)
        };
        out.push_str(strip_xml_prolog(&raw_svg));
        out.push_str("        </div>\n");

        if has_overlay {
            emit_viewer_text_layer(&mut out, page.page_index, &text_entries, w_px, h_px);
        }

        let mut merged_links = page.links.clone();
        if merged_links.is_empty() && !page.tree.links.is_empty() {
            merged_links.extend(page.tree.links.iter().cloned());
        }
        if !merged_links.is_empty() {
            emit_viewer_link_layer(&mut out, &merged_links, w_px, h_px);
        }

        out.push_str("      </section>\n    </div>\n");
    }

    out.push_str("  </main>\n</div>\n");

    // Embedded JSON manifest (strictly script-safe escaped; zero external fetches)
    out.push_str("<script id=\"hwp-viewer-data\" type=\"application/json\">");
    emit_viewer_data_json(&mut out, title, doc, options, &flat_toc, &page_texts);
    out.push_str("</script>\n");

    // Self-contained zero-CDN vanilla JavaScript engine
    out.push_str("<script>\n");
    out.push_str(VIEWER_JS);
    out.push_str("\n</script>\n</body>\n</html>\n");
    out
}

fn find_heading_page(doc: &PaintDocument, heading: &str) -> Option<usize> {
    let needle = heading.trim();
    if needle.is_empty() {
        return None;
    }
    for page in &doc.pages {
        let entries = doc.text_sources.entries_on_page(page.page_index);
        let mut combined = String::new();
        for e in entries {
            if !combined.is_empty() {
                combined.push(' ');
            }
            combined.push_str(e.text.trim());
        }
        if combined.contains(needle) {
            return Some(page.page_index);
        }
    }
    None
}

fn flatten_bookmarks(nodes: &[BookmarkNode], level: u8, out: &mut Vec<FlatTocItem>) {
    for node in nodes {
        let id = format!("toc-{}", out.len() + 1);
        out.push(FlatTocItem {
            id,
            title: node.title.clone(),
            level: level.clamp(1, 6),
            page: node.page,
            y: node.y,
        });
        if !node.children.is_empty() {
            flatten_bookmarks(&node.children, level.saturating_add(1), out);
        }
    }
}

fn extract_page_plain_text(doc: &PaintDocument, page: &PaintPage) -> String {
    let entries = doc.text_sources.entries_on_page(page.page_index);
    if !entries.is_empty() {
        let mut out = String::new();
        for e in entries {
            let t = e.text.trim();
            if t.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(t);
        }
        return out;
    }
    let mut out = String::new();
    for cmd in page.tree.flatten_to_commands() {
        if let crate::paint::PaintCommand::DrawText { text, .. } = cmd {
            let t = text.trim();
            if !t.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(t);
            }
        }
    }
    out
}

fn emit_viewer_text_layer(
    out: &mut String,
    page_index: usize,
    entries: &[&VisualGlyphBox],
    page_w: f64,
    page_h: f64,
) {
    out.push_str(
        "        <div class=\"hwp-text-layer\" aria-label=\"Selectable document text\">\n",
    );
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
            "          <span class=\"hwp-text-run\" data-page=\"{page_index}\" data-source-id=\"{}\" style=\"left:",
            entry.id.0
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
    out.push_str("        </div>\n");
}

fn emit_viewer_link_layer(out: &mut String, links: &[LinkAnnotation], page_w: f64, page_h: f64) {
    let safe_links: Vec<&LinkAnnotation> = links.iter().filter(|l| l.is_safe_target()).collect();
    if safe_links.is_empty() {
        return;
    }
    out.push_str("        <div class=\"hwp-link-layer\">\n");
    for link in safe_links {
        let left_pct = (link.rect.x / page_w * 100.0).clamp(0.0, 100.0);
        let top_pct = (link.rect.y / page_h * 100.0).clamp(0.0, 100.0);
        let width_pct = (link.rect.width / page_w * 100.0).clamp(0.0, 100.0);
        let height_pct = (link.rect.height / page_h * 100.0).clamp(0.0, 100.0);

        out.push_str("          <a class=\"hwp-link-hotspot\" href=\"");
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
            out.push_str("\" aria-label=\"");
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
    out.push_str("        </div>\n");
}

fn emit_viewer_data_json(
    out: &mut String,
    title: &str,
    doc: &PaintDocument,
    options: &StandaloneViewerOptions,
    flat_toc: &[FlatTocItem],
    page_texts: &[String],
) {
    out.push_str("{\"title\":");
    write_json_escaped_string(out, title);
    let _ = write!(out, ",\"pageCount\":{},\"defaultZoom\":", doc.pages.len());
    write_json_escaped_string(out, &options.default_zoom.as_viewer_value());
    out.push_str(",\"defaultTheme\":");
    write_json_escaped_string(out, options.default_theme.as_str());

    out.push_str(",\"toc\":[");
    for (idx, item) in flat_toc.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        write_json_escaped_string(out, &item.id);
        out.push_str(",\"title\":");
        write_json_escaped_string(out, &item.title);
        let _ = write!(
            out,
            ",\"level\":{},\"page\":{},\"y\":",
            item.level, item.page
        );
        write_f2(out, if item.y.is_finite() { item.y } else { 0.0 });
        out.push('}');
    }
    out.push_str("],\"pages\":[");
    for (idx, page) in doc.pages.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let w_px = page.width_px.max(1.0);
        let h_px = page.height_px.max(1.0);
        let _ = write!(out, "{{\"index\":{},\"widthPx\":", page.page_index);
        write_f2(out, w_px);
        out.push_str(",\"heightPx\":");
        write_f2(out, h_px);
        out.push_str(",\"widthMm\":");
        write_f2(out, w_px * PX_TO_MM);
        out.push_str(",\"heightMm\":");
        write_f2(out, h_px * PX_TO_MM);
        out.push_str(",\"text\":");
        let text = page_texts.get(idx).map(String::as_str).unwrap_or("");
        write_json_escaped_string(out, text);
        out.push('}');
    }
    out.push_str("]}");
}

const VIEWER_CSS: &str = r#":root {
  color-scheme: light dark;
  --v-bg: #e5e7eb;
  --v-chrome: #ffffff;
  --v-chrome-alt: #f3f4f6;
  --v-border: #d1d5db;
  --v-text: #111827;
  --v-muted: #4b5563;
  --v-accent: #1d4ed8;
  --v-accent-text: #ffffff;
  --v-hit: rgba(250, 204, 21, 0.55);
  --v-hit-active: rgba(249, 115, 22, 0.72);
  --v-shadow: 0 3px 16px rgba(15, 23, 42, 0.16);
}
@media (prefers-color-scheme: dark) {
  :root:not([data-theme="light"]) {
    --v-bg: #0f172a;
    --v-chrome: #1e293b;
    --v-chrome-alt: #273549;
    --v-border: #334155;
    --v-text: #f1f5f9;
    --v-muted: #94a3b8;
    --v-accent: #3b82f6;
    --v-accent-text: #ffffff;
    --v-hit: rgba(250, 204, 21, 0.45);
    --v-hit-active: rgba(251, 146, 60, 0.75);
    --v-shadow: 0 4px 20px rgba(0, 0, 0, 0.55);
  }
}
[data-theme="dark"] {
  --v-bg: #0f172a;
  --v-chrome: #1e293b;
  --v-chrome-alt: #273549;
  --v-border: #334155;
  --v-text: #f1f5f9;
  --v-muted: #94a3b8;
  --v-accent: #3b82f6;
  --v-accent-text: #ffffff;
  --v-hit: rgba(250, 204, 21, 0.45);
  --v-hit-active: rgba(251, 146, 60, 0.75);
  --v-shadow: 0 4px 20px rgba(0, 0, 0, 0.55);
}
*, *::before, *::after { box-sizing: border-box; }
html, body {
  margin: 0;
  padding: 0;
  height: 100%;
  background: var(--v-bg);
  color: var(--v-text);
  font-family: "Noto Sans KR", "Malgun Gothic", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
}
body { display: flex; flex-direction: column; overflow: hidden; }
.hwp-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px;
  padding: 8px 14px;
  background: var(--v-chrome);
  border-bottom: 1px solid var(--v-border);
  z-index: 20;
  flex-shrink: 0;
}
.hwp-toolbar-group { display: flex; align-items: center; gap: 6px; min-width: 0; }
.hwp-doc-title {
  font-weight: 700;
  font-size: 14px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  max-width: 240px;
}
.hwp-btn, .hwp-select, .hwp-search-input {
  height: 30px;
  border-radius: 6px;
  border: 1px solid var(--v-border);
  background: var(--v-chrome-alt);
  color: var(--v-text);
  font-size: 13px;
  padding: 0 10px;
}
.hwp-btn { cursor: pointer; font-weight: 500; }
.hwp-btn:hover { border-color: var(--v-accent); }
.hwp-btn:focus-visible, .hwp-select:focus-visible, .hwp-search-input:focus-visible {
  outline: 2px solid var(--v-accent);
  outline-offset: 2px;
}
.hwp-btn-sm { padding: 0 8px; min-width: 28px; }
.hwp-btn-primary { background: var(--v-accent); color: var(--v-accent-text); border-color: var(--v-accent); }
.hwp-search-box { display: flex; align-items: center; gap: 4px; }
.hwp-search-input { width: 180px; background: var(--v-chrome); }
.hwp-search-count, .hwp-page-indicator {
  font-size: 12px;
  color: var(--v-muted);
  min-width: 48px;
  text-align: center;
  font-variant-numeric: tabular-nums;
}
.hwp-page-nav, .hwp-zoom-controls { display: flex; align-items: center; gap: 4px; }
.hwp-viewer-body { display: flex; flex: 1; min-height: 0; overflow: hidden; }
.hwp-sidebar {
  width: 260px;
  flex-shrink: 0;
  background: var(--v-chrome);
  border-right: 1px solid var(--v-border);
  display: flex;
  flex-direction: column;
  overflow: hidden;
}
.hwp-sidebar.is-collapsed { display: none; }
.hwp-sidebar-head {
  padding: 12px 14px;
  font-size: 12px;
  font-weight: 700;
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--v-muted);
  border-bottom: 1px solid var(--v-border);
}
.hwp-toc-nav { flex: 1; overflow-y: auto; padding: 8px; }
.hwp-toc-list { list-style: none; margin: 0; padding: 0; }
.hwp-toc-item a {
  display: block;
  padding: 5px 8px;
  border-radius: 5px;
  color: var(--v-text);
  text-decoration: none;
  font-size: 13px;
  line-height: 1.35;
}
.hwp-toc-item a:hover { background: var(--v-chrome-alt); }
.hwp-toc-item a[aria-current="location"] {
  background: var(--v-accent);
  color: var(--v-accent-text);
  font-weight: 600;
}
.hwp-toc-l2 a { padding-left: 18px; }
.hwp-toc-l3 a { padding-left: 28px; }
.hwp-toc-l4 a { padding-left: 38px; }
.hwp-toc-l5 a { padding-left: 48px; }
.hwp-toc-l6 a { padding-left: 58px; }
.hwp-stage {
  flex: 1;
  overflow: auto;
  padding: 24px 16px;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 20px;
}
.hwp-page-slot {
  display: flex;
  justify-content: center;
  flex-shrink: 0;
}
.hwp-viewer-page {
  position: relative;
  background: #ffffff;
  box-shadow: var(--v-shadow);
  transform-origin: top left;
  overflow: hidden;
  flex-shrink: 0;
}
[data-theme="dark"] .hwp-viewer-page { filter: brightness(0.94); }
.hwp-svg-layer { position: absolute; inset: 0; width: 100%; height: 100%; }
.hwp-svg-layer svg { width: 100%; height: 100%; display: block; }
.hwp-text-layer { position: absolute; inset: 0; z-index: 2; pointer-events: auto; }
.hwp-text-run {
  position: absolute;
  color: transparent;
  white-space: pre;
  line-height: 1;
  user-select: text;
  -webkit-user-select: text;
}
.hwp-text-run::selection { background: rgba(37, 99, 235, 0.28); color: transparent; }
.hwp-search-hit { background: var(--v-hit); color: transparent; border-radius: 2px; }
.hwp-search-hit-active { background: var(--v-hit-active); outline: 2px solid #ea580c; }
.hwp-link-layer { position: absolute; inset: 0; z-index: 3; pointer-events: none; }
.hwp-link-hotspot { position: absolute; display: block; pointer-events: auto; border-radius: 2px; }
.hwp-link-hotspot:hover { background: rgba(37, 99, 235, 0.12); outline: 1px solid rgba(37, 99, 235, 0.45); }
@media (max-width: 820px) {
  .hwp-sidebar {
    position: fixed;
    top: 48px;
    bottom: 0;
    left: 0;
    z-index: 30;
    box-shadow: var(--v-shadow);
  }
  .hwp-search-input { width: 120px; }
}
@media print {
  html, body { height: auto; overflow: visible; background: #ffffff; }
  .hwp-toolbar, .hwp-sidebar { display: none !important; }
  .hwp-viewer-body { display: block; overflow: visible; }
  .hwp-stage { display: block; overflow: visible; padding: 0; gap: 0; }
  .hwp-page-slot { width: auto !important; height: auto !important; display: block; }
  .hwp-viewer-page {
    transform: none !important;
    width: var(--page-w-mm) !important;
    height: var(--page-h-mm) !important;
    box-shadow: none;
    filter: none !important;
    margin: 0;
    page-break-after: always;
    break-after: page;
  }
  .hwp-viewer-page:last-child { page-break-after: auto; break-after: auto; }
}
"#;

const VIEWER_JS: &str = r#"(function () {
  'use strict';
  var dataEl = document.getElementById('hwp-viewer-data');
  if (!dataEl) return;
  var manifest;
  try { manifest = JSON.parse(dataEl.textContent || '{}'); } catch (_) { manifest = { pages: [], toc: [] }; }

  var stage = document.getElementById('hwp-stage');
  var sidebar = document.getElementById('hwp-sidebar');
  var tocToggle = document.getElementById('hwp-toc-toggle');
  var zoomSelect = document.getElementById('hwp-zoom-select');
  var zoomInBtn = document.getElementById('hwp-zoom-in');
  var zoomOutBtn = document.getElementById('hwp-zoom-out');
  var themeToggle = document.getElementById('hwp-theme-toggle');
  var printBtn = document.getElementById('hwp-print-btn');
  var pagePrev = document.getElementById('hwp-page-prev');
  var pageNext = document.getElementById('hwp-page-next');
  var pageIndicator = document.getElementById('hwp-page-indicator');
  var searchInput = document.getElementById('hwp-search-input');
  var searchCount = document.getElementById('hwp-search-count');
  var searchPrev = document.getElementById('hwp-search-prev');
  var searchNext = document.getElementById('hwp-search-next');

  var pages = Array.prototype.slice.call(document.querySelectorAll('.hwp-viewer-page'));
  var slots = Array.prototype.slice.call(document.querySelectorAll('.hwp-page-slot'));
  var tocLinks = Array.prototype.slice.call(document.querySelectorAll('.hwp-toc-nav a[data-page]'));
  var textRuns = Array.prototype.slice.call(document.querySelectorAll('.hwp-text-run'));
  var originalRunTexts = textRuns.map(function (el) { return el.textContent || ''; });

  var currentPage = 0;
  var zoomMode = (zoomSelect && zoomSelect.value) || manifest.defaultZoom || 'fit-width';
  var numericZoom = 100;
  var searchHits = [];
  var activeHitIdx = -1;

  function clampZoom(z) { return Math.max(50, Math.min(200, Math.round(z))); }

  function applyZoom() {
    if (!stage || pages.length === 0) return;
    var availW = Math.max(240, stage.clientWidth - 40);
    var availH = Math.max(240, stage.clientHeight - 40);
    pages.forEach(function (pageEl, i) {
      var w = parseFloat(pageEl.dataset.widthPx || '794');
      var h = parseFloat(pageEl.dataset.heightPx || '1123');
      var scale = 1.0;
      if (zoomMode === 'fit-width') {
        scale = Math.max(0.25, Math.min(2.0, availW / w));
      } else if (zoomMode === 'fit-page') {
        scale = Math.max(0.25, Math.min(2.0, Math.min(availW / w, availH / h)));
      } else {
        scale = clampZoom(parseFloat(zoomMode) || numericZoom) / 100;
      }
      numericZoom = clampZoom(scale * 100);
      pageEl.style.transform = 'scale(' + scale.toFixed(4) + ')';
      var slot = slots[i];
      if (slot) {
        slot.style.width = Math.round(w * scale) + 'px';
        slot.style.height = Math.round(h * scale) + 'px';
      }
    });
  }

  function setActivePage(idx) {
    if (pages.length === 0) return;
    currentPage = Math.max(0, Math.min(pages.length - 1, idx));
    if (pageIndicator) pageIndicator.textContent = (currentPage + 1) + ' / ' + pages.length;
    tocLinks.forEach(function (a) {
      if (parseInt(a.dataset.page || '-1', 10) === currentPage) {
        a.setAttribute('aria-current', 'location');
      } else {
        a.removeAttribute('aria-current');
      }
    });
  }

  function jumpToPage(idx) {
    if (idx < 0 || idx >= pages.length) return;
    setActivePage(idx);
    var slot = slots[idx] || pages[idx];
    if (slot && slot.scrollIntoView) slot.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }

  function clearSearchHighlights() {
    textRuns.forEach(function (el, idx) {
      el.textContent = originalRunTexts[idx];
    });
    searchHits = [];
    activeHitIdx = -1;
    if (searchCount) searchCount.textContent = '0 / 0';
  }

  function runSearch(query) {
    clearSearchHighlights();
    var q = (query || '').trim();
    if (!q) return;
    var qLower = q.toLowerCase();
    textRuns.forEach(function (el, idx) {
      var raw = originalRunTexts[idx];
      var lower = raw.toLowerCase();
      var pos = lower.indexOf(qLower);
      if (pos === -1) return;
      var frag = document.createDocumentFragment();
      var cursor = 0;
      while (pos !== -1) {
        if (pos > cursor) frag.appendChild(document.createTextNode(raw.slice(cursor, pos)));
        var mark = document.createElement('mark');
        mark.className = 'hwp-search-hit';
        mark.textContent = raw.slice(pos, pos + q.length);
        frag.appendChild(mark);
        searchHits.push(mark);
        cursor = pos + q.length;
        pos = lower.indexOf(qLower, cursor);
      }
      if (cursor < raw.length) frag.appendChild(document.createTextNode(raw.slice(cursor)));
      el.textContent = '';
      el.appendChild(frag);
    });
    if (searchHits.length > 0) {
      focusSearchHit(0);
    } else if (searchCount) {
      searchCount.textContent = '0 / 0';
    }
  }

  function focusSearchHit(idx) {
    if (searchHits.length === 0) return;
    if (activeHitIdx >= 0 && searchHits[activeHitIdx]) {
      searchHits[activeHitIdx].classList.remove('hwp-search-hit-active');
    }
    activeHitIdx = (idx + searchHits.length) % searchHits.length;
    var hit = searchHits[activeHitIdx];
    hit.classList.add('hwp-search-hit-active');
    if (searchCount) searchCount.textContent = (activeHitIdx + 1) + ' / ' + searchHits.length;
    if (hit.scrollIntoView) hit.scrollIntoView({ behavior: 'smooth', block: 'center' });
  }

  function syncThemeButton() {
    if (!themeToggle) return;
    var cur = document.documentElement.dataset.theme;
    var isDark = cur === 'dark' || (!cur && window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches);
    themeToggle.setAttribute('aria-pressed', isDark ? 'true' : 'false');
    themeToggle.textContent = isDark ? 'Light' : 'Dark';
  }

  if (tocToggle && sidebar) {
    tocToggle.addEventListener('click', function () {
      var collapsed = sidebar.classList.toggle('is-collapsed');
      tocToggle.setAttribute('aria-expanded', collapsed ? 'false' : 'true');
      applyZoom();
    });
  }
  tocLinks.forEach(function (a) {
    a.addEventListener('click', function (ev) {
      ev.preventDefault();
      jumpToPage(parseInt(a.dataset.page || '0', 10));
    });
  });
  if (zoomSelect) {
    zoomSelect.addEventListener('change', function () {
      zoomMode = zoomSelect.value;
      applyZoom();
    });
  }
  if (zoomInBtn) {
    zoomInBtn.addEventListener('click', function () {
      numericZoom = clampZoom(numericZoom + 25);
      zoomMode = String(numericZoom);
      if (zoomSelect) zoomSelect.value = zoomMode;
      applyZoom();
    });
  }
  if (zoomOutBtn) {
    zoomOutBtn.addEventListener('click', function () {
      numericZoom = clampZoom(numericZoom - 25);
      zoomMode = String(numericZoom);
      if (zoomSelect) zoomSelect.value = zoomMode;
      applyZoom();
    });
  }
  if (themeToggle) {
    themeToggle.addEventListener('click', function () {
      var cur = document.documentElement.dataset.theme;
      var prefersDark = window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches;
      var nextDark = cur ? cur !== 'dark' : !prefersDark;
      document.documentElement.dataset.theme = nextDark ? 'dark' : 'light';
      syncThemeButton();
    });
  }
  if (printBtn) {
    printBtn.addEventListener('click', function () { window.print(); });
  }
  if (pagePrev) pagePrev.addEventListener('click', function () { jumpToPage(currentPage - 1); });
  if (pageNext) pageNext.addEventListener('click', function () { jumpToPage(currentPage + 1); });
  if (searchInput) {
    searchInput.addEventListener('input', function () { runSearch(searchInput.value); });
    searchInput.addEventListener('keydown', function (ev) {
      if (ev.key === 'Enter') {
        ev.preventDefault();
        focusSearchHit(activeHitIdx + (ev.shiftKey ? -1 : 1));
      } else if (ev.key === 'Escape') {
        searchInput.value = '';
        clearSearchHighlights();
      }
    });
  }
  if (searchPrev) searchPrev.addEventListener('click', function () { focusSearchHit(activeHitIdx - 1); });
  if (searchNext) searchNext.addEventListener('click', function () { focusSearchHit(activeHitIdx + 1); });

  if ('IntersectionObserver' in window && stage && slots.length > 0) {
    var io = new IntersectionObserver(function (entries) {
      var best = null;
      entries.forEach(function (e) {
        if (e.isIntersecting && (!best || e.intersectionRatio > best.intersectionRatio)) best = e;
      });
      if (best) setActivePage(parseInt(best.target.dataset.pageIndex || '0', 10));
    }, { root: stage, threshold: [0.25, 0.5, 0.75] });
    slots.forEach(function (s) { io.observe(s); });
  }

  window.addEventListener('resize', applyZoom);
  syncThemeButton();
  setActivePage(0);
  applyZoom();
})();"#;
