//! Zero-CDN Interactive HTML5 Print-Preview & Book Reader Shell.
//!
//! Wraps compiled semantic or fixed-layout HTML5 documents inside a self-contained,
//! accessible, offline-ready HTML5+CSS3+vanilla-JS reader application featuring:
//! - Collapsible Table-of-Contents sidebar (`role="doc-toc"`) with live filter & scrollspy
//! - Print-correspondence Page-Jump bar (`Prev` / numeric page jump / `Next`)
//! - Full-text `Ctrl+F` / `Cmd+F` search using safe DOM `TreeWalker` + `<mark>` highlighting
//! - Light / Sepia / Dark theme switcher synced with WCAG AA CSS custom properties
//! - Zoom controls (`50%`–`200%`, `Fit`, `Reset 100%`)
//! - Print-Ready Layout toggle (`Reflowable Book` vs `Print Sheet Preview`) + `window.print()`
//! - Korean typography defaults (`word-break: keep-all`, `line-break: strict`,
//!   `hanging-punctuation: allow-end last`) + Serif/Sans toggle
//! - Footnote preview popover (`role="doc-noteref"`) & reading progress bar
//! - Strictly zero external CDN URLs and XSS-hardened JSON metadata island.

use super::{
    PageListEntry, ReaderTheme, TocEntry, WebPublishMode, escape_attr, escape_html,
    escape_script_json,
};
use crate::renderer::fast_fmt::write_f2;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Configuration options for the interactive zero-CDN HTML5 print-preview & book reader shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrintShellConfig {
    pub initial_theme: ReaderTheme,
    /// Initial zoom percentage clamped to `50..=200`.
    pub initial_zoom_percent: u16,
    /// Start in print-sheet preview mode instead of reflowable book mode.
    pub initial_print_sheet_layout: bool,
    pub show_toc_sidebar: bool,
    pub enable_search: bool,
    pub enable_page_jump: bool,
    pub enable_theme_switcher: bool,
    pub enable_zoom_controls: bool,
    pub enable_print_toggle: bool,
    pub enable_korean_typography: bool,
    pub enable_footnote_popover: bool,
    pub enable_progress_bar: bool,
    pub class_prefix: String,
    pub brand_label: String,
}

impl Default for PrintShellConfig {
    fn default() -> Self {
        Self {
            initial_theme: ReaderTheme::System,
            initial_zoom_percent: 100,
            initial_print_sheet_layout: false,
            show_toc_sidebar: true,
            enable_search: true,
            enable_page_jump: true,
            enable_theme_switcher: true,
            enable_zoom_controls: true,
            enable_print_toggle: true,
            enable_korean_typography: true,
            enable_footnote_popover: true,
            enable_progress_bar: true,
            class_prefix: "hwp".to_string(),
            brand_label: "hwp2x Reader".to_string(),
        }
    }
}

/// Document payload supplied to [`build_print_reader_shell`].
#[derive(Debug, Clone)]
pub struct ReaderDocumentPayload {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
    pub lang: String,
    pub mode: WebPublishMode,
    pub compiled_css: String,
    pub body_html: String,
    pub toc_entries: Vec<TocEntry>,
    pub page_entries: Vec<PageListEntry>,
    pub page_width_mm: f64,
    pub page_height_mm: f64,
    pub word_count: usize,
    pub footnote_count: usize,
}

/// Build a complete, zero-CDN, standalone interactive HTML5 Print-Preview & Book Reader document.
pub fn build_print_reader_shell(
    payload: &ReaderDocumentPayload,
    config: &PrintShellConfig,
) -> String {
    let title = if payload.title.trim().is_empty() {
        "Document"
    } else {
        payload.title.trim()
    };
    let lang = if payload.lang.trim().is_empty() {
        "ko"
    } else {
        payload.lang.trim()
    };
    let zoom = config.initial_zoom_percent.clamp(50, 200);
    let initial_layout = if config.initial_print_sheet_layout
        || matches!(payload.mode, WebPublishMode::FixedLayoutPrint)
    {
        "print-sheet"
    } else {
        "reflow"
    };
    let theme_attr = match config.initial_theme {
        ReaderTheme::Light => " data-theme=\"light\"",
        ReaderTheme::Dark => " data-theme=\"dark\"",
        ReaderTheme::Sepia => " data-theme=\"sepia\"",
        ReaderTheme::System => "",
    };
    let total_pages = payload.page_entries.len().max(1);
    let has_toc = config.show_toc_sidebar && !payload.toc_entries.is_empty();
    let page_w_mm = payload.page_width_mm.clamp(60.0, 500.0);
    let page_h_mm = payload.page_height_mm.clamp(60.0, 700.0);

    let mut out =
        String::with_capacity(24_576 + payload.compiled_css.len() + payload.body_html.len());

    // DOCTYPE & <html>
    out.push_str("<!DOCTYPE html>\n<html lang=\"");
    out.push_str(&escape_attr(lang));
    out.push('"');
    out.push_str(theme_attr);
    let _ = write!(
        out,
        " data-layout=\"{initial_layout}\" data-font-mode=\"serif\" style=\"--reader-zoom:{};--sheet-width-mm:",
        f64::from(zoom) / 100.0
    );
    write_f2(&mut out, page_w_mm);
    out.push_str("mm;--sheet-height-mm:");
    write_f2(&mut out, page_h_mm);
    out.push_str("mm;\">\n<head>\n  <meta charset=\"UTF-8\">\n");
    out.push_str("  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n");
    out.push_str("  <meta name=\"generator\" content=\"hwp2x WebPublisherPro\">\n");
    if !payload.author.trim().is_empty() {
        let _ = writeln!(
            out,
            "  <meta name=\"author\" content=\"{}\">",
            escape_attr(payload.author.trim())
        );
    }
    if !payload.subject.trim().is_empty() {
        let _ = writeln!(
            out,
            "  <meta name=\"description\" content=\"{}\">",
            escape_attr(payload.subject.trim())
        );
    }
    if !payload.keywords.trim().is_empty() {
        let _ = writeln!(
            out,
            "  <meta name=\"keywords\" content=\"{}\">",
            escape_attr(payload.keywords.trim())
        );
    }
    let _ = writeln!(out, "  <title>{}</title>", escape_html(title));

    // Inline compiled CSS + reader shell CSS (zero external stylesheets)
    out.push_str("  <style id=\"hwp-compiled-css\">\n");
    out.push_str(&payload.compiled_css);
    out.push_str("\n  </style>\n");

    out.push_str("  <style id=\"hwp-reader-shell-css\">\n");
    append_reader_shell_css(&mut out, config);
    out.push_str("  </style>\n</head>\n<body>\n");

    // Skip navigation links for WCAG 2.1 Level A bypass blocks
    out.push_str("<nav class=\"pub-skip-links\" aria-label=\"Skip navigation\">\n");
    out.push_str("  <a class=\"pub-skip-link\" href=\"#main-content\">Skip to main content</a>\n");
    if has_toc {
        out.push_str(
            "  <a class=\"pub-skip-link\" href=\"#toc-nav\">Skip to table of contents</a>\n",
        );
    }
    out.push_str("</nav>\n");

    // Thin top reading progress bar
    if config.enable_progress_bar {
        out.push_str("<div id=\"pub-progress-bar\" class=\"pub-progress-bar\" role=\"progressbar\" aria-label=\"Reading progress\" aria-valuemin=\"0\" aria-valuemax=\"100\" aria-valuenow=\"0\"></div>\n");
    }

    // Interactive Top Toolbar
    append_toolbar_html(
        &mut out,
        payload,
        config,
        title,
        zoom,
        total_pages,
        has_toc,
        initial_layout,
    );

    // Search bar drawer (hidden until Ctrl+F or search button clicked)
    if config.enable_search {
        append_search_bar_html(&mut out);
    }

    // Main workspace (TOC Sidebar + Reading Stage)
    let sidebar_class = if has_toc {
        "pub-workspace has-toc"
    } else {
        "pub-workspace toc-collapsed"
    };
    let _ = writeln!(out, "<div id=\"pub-workspace\" class=\"{sidebar_class}\">");

    // Collapsible TOC sidebar
    append_toc_sidebar_html(&mut out, &payload.toc_entries, has_toc);

    // Main Reading Stage
    out.push_str(
        "  <main id=\"main-content\" class=\"pub-stage\" role=\"main\" tabindex=\"-1\">\n",
    );
    out.push_str("    <div id=\"pub-zoom-frame\" class=\"pub-zoom-frame\">\n");
    out.push_str(
        "      <article id=\"hwp-doc-body\" class=\"pub-paper\" role=\"document\" aria-label=\"",
    );
    out.push_str(&escape_attr(title));
    out.push_str("\">\n");
    out.push_str(&payload.body_html);
    out.push_str("\n      </article>\n");
    out.push_str("    </div>\n");
    out.push_str("  </main>\n");
    out.push_str("</div>\n");

    // Footnote preview popover
    if config.enable_footnote_popover {
        out.push_str(
            "<aside id=\"pub-fn-popover\" class=\"pub-fn-popover\" role=\"dialog\" aria-label=\"Footnote preview\" hidden>\n\
               <div class=\"pub-fn-popover-head\">\n\
                 <strong id=\"pub-fn-popover-title\">Footnote</strong>\n\
                 <div class=\"pub-fn-popover-actions\">\n\
                   <a id=\"pub-fn-popover-jump\" href=\"#doc-footnotes\" class=\"pub-btn pub-btn-sm\">Jump</a>\n\
                   <button type=\"button\" id=\"pub-fn-popover-close\" class=\"pub-btn pub-btn-sm\" aria-label=\"Close footnote preview\">&#10005;</button>\n\
                 </div>\n\
               </div>\n\
               <div id=\"pub-fn-popover-body\" class=\"pub-fn-popover-body\"></div>\n\
             </aside>\n",
        );
    }

    // Live region for screen-reader status announcements (search matches, zoom, page jump, theme)
    out.push_str("<div id=\"pub-live-status\" class=\"pub-sr-only\" aria-live=\"polite\" aria-atomic=\"true\"></div>\n");

    // Safe JSON metadata island (XSS-hardened against </script> breakout)
    append_json_metadata_island(&mut out, payload, config, zoom, total_pages, initial_layout);

    // Zero-CDN vanilla JS interactive controller
    out.push_str("<script id=\"hwp-reader-controller\">\n");
    out.push_str(READER_CONTROLLER_JS);
    out.push_str("\n</script>\n");

    out.push_str("</body>\n</html>\n");
    out
}

#[allow(clippy::too_many_arguments)]
fn append_toolbar_html(
    out: &mut String,
    payload: &ReaderDocumentPayload,
    config: &PrintShellConfig,
    title: &str,
    zoom: u16,
    total_pages: usize,
    has_toc: bool,
    initial_layout: &str,
) {
    out.push_str("<header id=\"pub-toolbar\" class=\"pub-toolbar\" role=\"banner\">\n");
    out.push_str("  <div class=\"pub-toolbar-group pub-toolbar-left\">\n");
    if config.show_toc_sidebar {
        let expanded = if has_toc { "true" } else { "false" };
        let _ = writeln!(
            out,
            "    <button type=\"button\" id=\"btn-toc-toggle\" class=\"pub-btn\" aria-expanded=\"{expanded}\" aria-controls=\"pub-sidebar\" title=\"Toggle Table of Contents (T)\">&#9776; TOC</button>"
        );
    }
    let _ = writeln!(
        out,
        "    <span class=\"pub-brand\" title=\"{}\">{}</span>",
        escape_attr(&config.brand_label),
        escape_html(title)
    );
    if payload.word_count > 0 {
        let est_min = (payload.word_count / 220).max(1);
        let _ = writeln!(
            out,
            "    <span class=\"pub-meta-pill\" title=\"Estimated reading time\">~{est_min} min</span>"
        );
    }
    out.push_str("  </div>\n");

    out.push_str("  <div class=\"pub-toolbar-group pub-toolbar-center\" role=\"toolbar\" aria-label=\"Navigation and Reading Controls\">\n");

    // Page-jump control
    if config.enable_page_jump {
        let _ = writeln!(
            out,
            "    <div class=\"pub-control-cluster\" aria-label=\"Page navigation\">\n\
                   <button type=\"button\" id=\"btn-page-prev\" class=\"pub-btn\" title=\"Previous Page\">&#8249;</button>\n\
                   <label class=\"pub-sr-only\" for=\"input-page-jump\">Page number</label>\n\
                   <input type=\"number\" id=\"input-page-jump\" class=\"pub-page-input\" min=\"1\" max=\"{total_pages}\" value=\"1\" aria-label=\"Jump to page\">\n\
                   <span class=\"pub-page-total\">/ {total_pages}</span>\n\
                   <button type=\"button\" id=\"btn-page-next\" class=\"pub-btn\" title=\"Next Page\">&#8250;</button>\n\
                 </div>"
        );
    }

    // Zoom controls
    if config.enable_zoom_controls {
        let _ = writeln!(
            out,
            "    <div class=\"pub-control-cluster\" aria-label=\"Zoom controls\">\n\
                   <button type=\"button\" id=\"btn-zoom-out\" class=\"pub-btn\" title=\"Zoom Out (Ctrl+-)\">&#8722;</button>\n\
                   <button type=\"button\" id=\"btn-zoom-reset\" class=\"pub-btn pub-zoom-readout\" title=\"Reset Zoom to 100% (Ctrl+0)\">{zoom}%</button>\n\
                   <button type=\"button\" id=\"btn-zoom-in\" class=\"pub-btn\" title=\"Zoom In (Ctrl++)\">+</button>\n\
                 </div>"
        );
    }

    // Theme switcher (Light / Sepia / Dark)
    if config.enable_theme_switcher {
        out.push_str(
            "    <div class=\"pub-control-cluster pub-theme-group\" role=\"group\" aria-label=\"Color theme\">\n\
                   <button type=\"button\" class=\"pub-btn pub-theme-btn\" data-set-theme=\"light\" title=\"Light Theme\">Light</button>\n\
                   <button type=\"button\" class=\"pub-btn pub-theme-btn\" data-set-theme=\"sepia\" title=\"Sepia Theme\">Sepia</button>\n\
                   <button type=\"button\" class=\"pub-btn pub-theme-btn\" data-set-theme=\"dark\" title=\"Dark Theme\">Dark</button>\n\
                 </div>\n",
        );
    }

    out.push_str("  </div>\n");

    out.push_str("  <div class=\"pub-toolbar-group pub-toolbar-right\">\n");
    if config.enable_korean_typography {
        out.push_str(
            "    <button type=\"button\" id=\"btn-font-toggle\" class=\"pub-btn\" title=\"Toggle Serif / Sans-Serif Korean Font\">바탕/돋움</button>\n",
        );
    }
    if config.enable_search {
        out.push_str(
            "    <button type=\"button\" id=\"btn-search-toggle\" class=\"pub-btn\" aria-expanded=\"false\" aria-controls=\"pub-search-bar\" title=\"Search Document (Ctrl+F)\">Search</button>\n",
        );
    }
    if config.enable_print_toggle {
        let pressed = if initial_layout == "print-sheet" {
            "true"
        } else {
            "false"
        };
        let _ = writeln!(
            out,
            "    <button type=\"button\" id=\"btn-layout-toggle\" class=\"pub-btn\" aria-pressed=\"{pressed}\" title=\"Toggle Print-Sheet vs Reflowable Layout\">Print View</button>"
        );
        out.push_str(
            "    <button type=\"button\" id=\"btn-print-now\" class=\"pub-btn pub-btn-primary\" title=\"Print Document (Ctrl+P)\">Print</button>\n",
        );
    }
    out.push_str("  </div>\n</header>\n");
}

fn append_search_bar_html(out: &mut String) {
    out.push_str(
        "<div id=\"pub-search-bar\" class=\"pub-search-bar\" role=\"search\" aria-label=\"Full-text document search\" hidden>\n\
           <label class=\"pub-sr-only\" for=\"input-search-query\">Search text</label>\n\
           <input type=\"search\" id=\"input-search-query\" class=\"pub-search-input\" placeholder=\"Search document (Enter: next, Shift+Enter: prev, Esc: close)...\" autocomplete=\"off\">\n\
           <label class=\"pub-search-case\"><input type=\"checkbox\" id=\"input-search-case\"> Aa</label>\n\
           <span id=\"pub-search-count\" class=\"pub-search-count\" aria-live=\"polite\">0 / 0</span>\n\
           <button type=\"button\" id=\"btn-search-prev\" class=\"pub-btn pub-btn-sm\" title=\"Previous Match\">&#8593;</button>\n\
           <button type=\"button\" id=\"btn-search-next\" class=\"pub-btn pub-btn-sm\" title=\"Next Match\">&#8595;</button>\n\
           <button type=\"button\" id=\"btn-search-clear\" class=\"pub-btn pub-btn-sm\" title=\"Close Search (Esc)\">&#10005;</button>\n\
         </div>\n",
    );
}

fn append_toc_sidebar_html(out: &mut String, toc_entries: &[TocEntry], visible: bool) {
    let hidden_attr = if visible { "" } else { " hidden" };
    let _ = writeln!(
        out,
        "  <aside id=\"pub-sidebar\" class=\"pub-sidebar\" aria-label=\"Table of Contents\"{hidden_attr}>"
    );
    out.push_str("    <div class=\"pub-sidebar-head\">\n");
    out.push_str("      <h2 class=\"pub-sidebar-title\">Contents</h2>\n");
    out.push_str("      <label class=\"pub-sr-only\" for=\"input-toc-filter\">Filter table of contents</label>\n");
    out.push_str("      <input type=\"search\" id=\"input-toc-filter\" class=\"pub-toc-filter\" placeholder=\"Filter headings...\">\n");
    out.push_str("    </div>\n");
    out.push_str("    <nav id=\"toc-nav\" class=\"pub-toc-nav\" role=\"doc-toc\" aria-label=\"Document outline\">\n");
    if toc_entries.is_empty() {
        out.push_str("      <p class=\"pub-toc-empty\">No headings in document.</p>\n");
    } else {
        out.push_str("      <ol class=\"pub-toc-list\">\n");
        for entry in toc_entries {
            let lvl = entry.level.clamp(1, 6);
            let _ = writeln!(
                out,
                "        <li class=\"pub-toc-item pub-toc-lvl-{lvl}\" data-level=\"{lvl}\"><a href=\"#{}\" data-toc-target=\"{}\">{}</a></li>",
                escape_attr(&entry.id),
                escape_attr(&entry.id),
                escape_html(&entry.title)
            );
        }
        out.push_str("      </ol>\n");
    }
    out.push_str("    </nav>\n  </aside>\n");
}

fn append_json_metadata_island(
    out: &mut String,
    payload: &ReaderDocumentPayload,
    config: &PrintShellConfig,
    zoom: u16,
    total_pages: usize,
    initial_layout: &str,
) {
    out.push_str("<script id=\"hwp-reader-meta\" type=\"application/json\">\n{");
    out.push_str("\"title\":");
    escape_script_json(out, &payload.title);
    out.push_str(",\"author\":");
    escape_script_json(out, &payload.author);
    out.push_str(",\"lang\":");
    escape_script_json(out, &payload.lang);
    let _ = write!(
        out,
        ",\"initialZoom\":{zoom},\"totalPages\":{total_pages},\"wordCount\":{},\"footnoteCount\":{},\"layout\":",
        payload.word_count, payload.footnote_count
    );
    escape_script_json(out, initial_layout);
    out.push_str(",\"theme\":");
    escape_script_json(out, config.initial_theme.as_str());
    out.push_str(",\"pages\":[");
    for (idx, p) in payload.page_entries.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        escape_script_json(out, &p.anchor_id);
        out.push_str(",\"label\":");
        escape_script_json(out, &p.label);
        out.push('}');
    }
    out.push_str("]}\n</script>\n");
}

fn append_reader_shell_css(css: &mut String, config: &PrintShellConfig) {
    css.push_str(
        r#":root {
  --shell-bar-h: 48px;
  --shell-sidebar-w: 272px;
  --reader-zoom: 1;
}
.pub-sr-only {
  position: absolute;
  width: 1px;
  height: 1px;
  padding: 0;
  margin: -1px;
  overflow: hidden;
  clip: rect(0, 0, 0, 0);
  white-space: nowrap;
  border: 0;
}
.pub-skip-links {
  position: fixed;
  top: 0;
  left: 0;
  z-index: 1000;
}
.pub-skip-link {
  position: absolute;
  left: -9999px;
  background: var(--pub-accent);
  color: #ffffff;
  padding: 0.5rem 0.9rem;
  font-family: var(--pub-font-sans);
  font-size: 0.875rem;
  font-weight: 600;
  text-decoration: none;
  border-radius: 0 0 6px 0;
}
.pub-skip-link:focus {
  left: 0;
  top: 0;
}
.pub-progress-bar {
  position: fixed;
  top: 0;
  left: 0;
  height: 3px;
  width: 0%;
  background: var(--pub-accent);
  z-index: 950;
  transition: width 0.12s ease-out;
}
.pub-toolbar {
  position: sticky;
  top: 0;
  z-index: 900;
  min-height: var(--shell-bar-h);
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  padding: 0.35rem 0.85rem;
  background: var(--pub-surface);
  color: var(--pub-ink);
  border-bottom: 1px solid var(--pub-border);
  font-family: var(--pub-font-sans);
  font-size: 0.85rem;
  box-shadow: 0 1px 4px rgba(0, 0, 0, 0.06);
}
.pub-toolbar-group {
  display: flex;
  align-items: center;
  gap: 0.4rem;
  flex-wrap: wrap;
}
.pub-brand {
  font-weight: 700;
  max-width: 24ch;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.pub-meta-pill {
  font-size: 0.75rem;
  color: var(--pub-muted);
  background: var(--pub-surface-alt);
  border: 1px solid var(--pub-border);
  border-radius: 999px;
  padding: 0.1rem 0.5rem;
}
.pub-control-cluster {
  display: inline-flex;
  align-items: center;
  gap: 0.2rem;
  padding: 0.12rem 0.25rem;
  border: 1px solid var(--pub-border);
  border-radius: 6px;
  background: var(--pub-surface-alt);
}
.pub-btn {
  appearance: none;
  border: 1px solid var(--pub-border);
  background: var(--pub-surface);
  color: var(--pub-ink);
  font-family: var(--pub-font-sans);
  font-size: 0.8rem;
  font-weight: 500;
  padding: 0.28rem 0.55rem;
  border-radius: 5px;
  cursor: pointer;
  line-height: 1.25;
  text-decoration: none;
}
.pub-btn:hover {
  background: var(--pub-accent-soft);
  border-color: var(--pub-accent);
}
.pub-btn[aria-pressed="true"],
.pub-btn.is-active {
  background: var(--pub-accent);
  color: #ffffff;
  border-color: var(--pub-accent);
}
.pub-btn-primary {
  background: var(--pub-accent);
  color: #ffffff;
  border-color: var(--pub-accent);
  font-weight: 600;
}
.pub-btn-sm {
  padding: 0.18rem 0.45rem;
  font-size: 0.76rem;
}
.pub-page-input {
  width: 3.4rem;
  padding: 0.2rem 0.3rem;
  border: 1px solid var(--pub-border);
  border-radius: 4px;
  background: var(--pub-surface);
  color: var(--pub-ink);
  font-variant-numeric: tabular-nums;
  text-align: center;
  font-size: 0.8rem;
}
.pub-page-total {
  color: var(--pub-muted);
  font-variant-numeric: tabular-nums;
  font-size: 0.8rem;
  padding: 0 0.2rem;
}
.pub-zoom-readout {
  min-width: 3.3rem;
  font-variant-numeric: tabular-nums;
}
.pub-search-bar {
  position: sticky;
  top: var(--shell-bar-h);
  z-index: 880;
  display: flex;
  align-items: center;
  gap: 0.45rem;
  padding: 0.45rem 0.85rem;
  background: var(--pub-surface-alt);
  border-bottom: 1px solid var(--pub-border);
  font-family: var(--pub-font-sans);
  font-size: 0.84rem;
}
.pub-search-bar[hidden] { display: none; }
.pub-search-input {
  flex: 1 1 240px;
  max-width: 440px;
  padding: 0.32rem 0.6rem;
  border: 1px solid var(--pub-border);
  border-radius: 5px;
  background: var(--pub-surface);
  color: var(--pub-ink);
  font-size: 0.85rem;
}
.pub-search-case {
  display: inline-flex;
  align-items: center;
  gap: 0.25rem;
  color: var(--pub-muted);
  font-size: 0.8rem;
  cursor: pointer;
}
.pub-search-count {
  min-width: 4.5rem;
  text-align: center;
  color: var(--pub-muted);
  font-variant-numeric: tabular-nums;
}
.pub-workspace {
  display: grid;
  grid-template-columns: var(--shell-sidebar-w) minmax(0, 1fr);
  min-height: calc(100vh - var(--shell-bar-h));
}
.pub-workspace.toc-collapsed {
  grid-template-columns: minmax(0, 1fr);
}
.pub-sidebar {
  position: sticky;
  top: var(--shell-bar-h);
  height: calc(100vh - var(--shell-bar-h));
  overflow-y: auto;
  background: var(--pub-surface);
  border-right: 1px solid var(--pub-border);
  padding: 0.85rem 0.75rem;
  font-family: var(--pub-font-sans);
}
.pub-sidebar[hidden] { display: none; }
.pub-sidebar-head {
  margin-bottom: 0.75rem;
}
.pub-sidebar-title {
  margin: 0 0 0.45rem;
  font-size: 0.85rem;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--pub-muted);
}
.pub-toc-filter {
  width: 100%;
  padding: 0.32rem 0.5rem;
  border: 1px solid var(--pub-border);
  border-radius: 5px;
  background: var(--pub-surface-alt);
  color: var(--pub-ink);
  font-size: 0.82rem;
}
.pub-toc-list {
  list-style: none;
  margin: 0;
  padding: 0;
}
.pub-toc-item a {
  display: block;
  padding: 0.28rem 0.45rem;
  border-radius: 4px;
  color: var(--pub-ink);
  text-decoration: none;
  font-size: 0.84rem;
  line-height: 1.38;
}
.pub-toc-item a:hover,
.pub-toc-item a.is-active {
  background: var(--pub-accent-soft);
  color: var(--pub-accent);
  font-weight: 600;
}
.pub-toc-lvl-2 { padding-left: 0.85rem; }
.pub-toc-lvl-3 { padding-left: 1.6rem; }
.pub-toc-lvl-4 { padding-left: 2.3rem; }
.pub-toc-lvl-5, .pub-toc-lvl-6 { padding-left: 2.9rem; }
.pub-toc-empty { color: var(--pub-muted); font-size: 0.82rem; }
.pub-stage {
  padding: clamp(1rem, 3vw, 2.25rem);
  overflow-x: auto;
}
.pub-zoom-frame {
  transform: scale(var(--reader-zoom));
  transform-origin: top center;
  transition: transform 0.12s ease-out;
}
.pub-paper {
  max-width: var(--pub-measure, 68ch);
  margin: 0 auto;
  padding: clamp(1.5rem, 4vw, 3rem);
  background: var(--pub-surface);
  color: var(--pub-ink);
  border-radius: 6px;
  box-shadow: var(--pub-shadow);
}
:root[data-font-mode="sans"] .pub-paper {
  font-family: var(--pub-font-sans);
}
:root[data-font-mode="serif"] .pub-paper {
  font-family: var(--pub-font-serif);
}
:root[data-layout="print-sheet"] .pub-paper {
  max-width: var(--sheet-width-mm, 210mm);
  min-height: var(--sheet-height-mm, 297mm);
  padding: 20mm 25mm;
  border-radius: 2px;
  border: 1px solid var(--pub-border);
}
mark.hwp-search-hit {
  background: var(--pub-mark-bg);
  color: var(--pub-mark-ink);
  padding: 0 0.08em;
  border-radius: 2px;
}
mark.hwp-search-hit.is-current {
  outline: 2px solid var(--pub-accent);
  font-weight: 700;
}
.pub-fn-popover {
  position: fixed;
  right: 1.25rem;
  bottom: 1.25rem;
  z-index: 960;
  max-width: min(440px, calc(100vw - 2.5rem));
  background: var(--pub-surface);
  color: var(--pub-ink);
  border: 1px solid var(--pub-border);
  border-radius: 8px;
  box-shadow: 0 10px 30px rgba(0, 0, 0, 0.25);
  padding: 0.75rem 0.9rem;
  font-family: var(--pub-font-sans);
  font-size: 0.86rem;
}
.pub-fn-popover[hidden] { display: none; }
.pub-fn-popover-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  margin-bottom: 0.4rem;
  padding-bottom: 0.35rem;
  border-bottom: 1px solid var(--pub-border);
}
.pub-fn-popover-actions { display: flex; gap: 0.35rem; }
.pub-fn-popover-body { line-height: 1.55; }
@media (max-width: 900px) {
  .pub-workspace { grid-template-columns: minmax(0, 1fr); }
  .pub-sidebar {
    position: fixed;
    left: 0;
    width: min(82vw, 300px);
    z-index: 890;
    box-shadow: 4px 0 20px rgba(0, 0, 0, 0.2);
  }
}
@media print {
  .pub-toolbar,
  .pub-search-bar,
  .pub-sidebar,
  .pub-progress-bar,
  .pub-skip-links,
  .pub-fn-popover { display: none !important; }
  .pub-workspace { display: block !important; }
  .pub-stage { padding: 0 !important; overflow: visible !important; }
  .pub-zoom-frame { transform: none !important; }
  .pub-paper {
    max-width: none !important;
    min-height: 0 !important;
    padding: 0 !important;
    margin: 0 !important;
    border: none !important;
    box-shadow: none !important;
    border-radius: 0 !important;
  }
}
"#,
    );

    if config.enable_korean_typography {
        css.push_str(
            ".pub-paper {\n\
               word-break: keep-all;\n\
               line-break: strict;\n\
               hanging-punctuation: allow-end last;\n\
             }\n",
        );
    }
}

/// Self-contained vanilla JS controller (zero external dependencies, strict safe DOM APIs).
const READER_CONTROLLER_JS: &str = r##"(function () {
  "use strict";
  const root = document.documentElement;
  const metaEl = document.getElementById("hwp-reader-meta");
  const meta = metaEl ? JSON.parse(metaEl.textContent || "{}") : {};
  const docBody = document.getElementById("hwp-doc-body");
  const liveStatus = document.getElementById("pub-live-status");

  function announce(msg) {
    if (liveStatus) liveStatus.textContent = msg;
  }

  // ---- Theme Switcher (Light / Sepia / Dark) ----
  const themeBtns = document.querySelectorAll("[data-set-theme]");
  function applyTheme(theme, persist) {
    if (theme === "light" || theme === "sepia" || theme === "dark") {
      root.setAttribute("data-theme", theme);
    } else {
      root.removeAttribute("data-theme");
    }
    themeBtns.forEach(function (btn) {
      const active = btn.getAttribute("data-set-theme") === theme;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", active ? "true" : "false");
    });
    if (persist) {
      try { window.localStorage.setItem("hwp2x-reader-theme", theme); } catch (_) {}
    }
    announce("Theme changed to " + theme);
  }
  try {
    const savedTheme = window.localStorage.getItem("hwp2x-reader-theme");
    if (savedTheme && (!meta.theme || meta.theme === "system")) {
      applyTheme(savedTheme, false);
    }
  } catch (_) {}
  themeBtns.forEach(function (btn) {
    btn.addEventListener("click", function () {
      applyTheme(btn.getAttribute("data-set-theme") || "light", true);
    });
  });

  // ---- Zoom Controls (50% - 200%) ----
  let zoomPct = Number(meta.initialZoom) || 100;
  const zoomReadout = document.getElementById("btn-zoom-reset");
  function setZoom(next) {
    zoomPct = Math.max(50, Math.min(200, Math.round(next / 10) * 10));
    root.style.setProperty("--reader-zoom", String(zoomPct / 100));
    if (zoomReadout) zoomReadout.textContent = zoomPct + "%";
    announce("Zoom " + zoomPct + " percent");
  }
  const btnZoomIn = document.getElementById("btn-zoom-in");
  const btnZoomOut = document.getElementById("btn-zoom-out");
  if (btnZoomIn) btnZoomIn.addEventListener("click", function () { setZoom(zoomPct + 10); });
  if (btnZoomOut) btnZoomOut.addEventListener("click", function () { setZoom(zoomPct - 10); });
  if (zoomReadout) zoomReadout.addEventListener("click", function () { setZoom(100); });

  // ---- Print-Sheet Layout Toggle & Print ----
  const btnLayout = document.getElementById("btn-layout-toggle");
  if (btnLayout) {
    btnLayout.addEventListener("click", function () {
      const next = root.getAttribute("data-layout") === "print-sheet" ? "reflow" : "print-sheet";
      root.setAttribute("data-layout", next);
      btnLayout.setAttribute("aria-pressed", next === "print-sheet" ? "true" : "false");
      announce(next === "print-sheet" ? "Print sheet preview enabled" : "Reflowable book layout enabled");
    });
  }
  const btnPrint = document.getElementById("btn-print-now");
  if (btnPrint) btnPrint.addEventListener("click", function () { window.print(); });

  // ---- Korean Serif / Sans Font Switcher ----
  const btnFont = document.getElementById("btn-font-toggle");
  if (btnFont) {
    btnFont.addEventListener("click", function () {
      const next = root.getAttribute("data-font-mode") === "sans" ? "serif" : "sans";
      root.setAttribute("data-font-mode", next);
      announce("Font switched to " + next);
    });
  }

  // ---- TOC Sidebar Toggle & Filter ----
  const btnToc = document.getElementById("btn-toc-toggle");
  const sidebar = document.getElementById("pub-sidebar");
  const workspace = document.getElementById("pub-workspace");
  function toggleToc() {
    if (!sidebar || !workspace) return;
    const willShow = sidebar.hasAttribute("hidden");
    if (willShow) {
      sidebar.removeAttribute("hidden");
      workspace.classList.remove("toc-collapsed");
      workspace.classList.add("has-toc");
    } else {
      sidebar.setAttribute("hidden", "");
      workspace.classList.add("toc-collapsed");
      workspace.classList.remove("has-toc");
    }
    if (btnToc) btnToc.setAttribute("aria-expanded", willShow ? "true" : "false");
  }
  if (btnToc) btnToc.addEventListener("click", toggleToc);

  const tocFilter = document.getElementById("input-toc-filter");
  if (tocFilter && sidebar) {
    tocFilter.addEventListener("input", function () {
      const q = tocFilter.value.trim().toLowerCase();
      sidebar.querySelectorAll(".pub-toc-item").forEach(function (li) {
        const txt = (li.textContent || "").toLowerCase();
        li.style.display = (!q || txt.indexOf(q) !== -1) ? "" : "none";
      });
    });
  }

  // ---- Page-Jump Navigation ----
  const pageInput = document.getElementById("input-page-jump");
  const btnPagePrev = document.getElementById("btn-page-prev");
  const btnPageNext = document.getElementById("btn-page-next");
  const pageMarkers = Array.prototype.slice.call(document.querySelectorAll("[data-page]"));
  const maxPages = Math.max(1, pageMarkers.length, Number(meta.totalPages) || 1);
  let currentPage = 1;
  function jumpToPage(num) {
    const clamped = Math.max(1, Math.min(maxPages, Number(num) || 1));
    currentPage = clamped;
    if (pageInput) pageInput.value = String(clamped);
    const target = document.getElementById("page-" + clamped) || pageMarkers[clamped - 1];
    if (target && target.scrollIntoView) {
      target.scrollIntoView({ behavior: "smooth", block: "start" });
    } else if (clamped === 1) {
      window.scrollTo({ top: 0, behavior: "smooth" });
    }
    announce("Page " + clamped + " of " + maxPages);
  }
  if (pageInput) {
    pageInput.addEventListener("change", function () { jumpToPage(pageInput.value); });
  }
  if (btnPagePrev) btnPagePrev.addEventListener("click", function () { jumpToPage(currentPage - 1); });
  if (btnPageNext) btnPageNext.addEventListener("click", function () { jumpToPage(currentPage + 1); });

  // ---- Full-Text Ctrl+F Search via Safe DOM TreeWalker ----
  const searchBar = document.getElementById("pub-search-bar");
  const searchInput = document.getElementById("input-search-query");
  const searchCase = document.getElementById("input-search-case");
  const searchCount = document.getElementById("pub-search-count");
  const btnSearchToggle = document.getElementById("btn-search-toggle");
  const btnSearchNext = document.getElementById("btn-search-next");
  const btnSearchPrev = document.getElementById("btn-search-prev");
  const btnSearchClear = document.getElementById("btn-search-clear");
  let hits = [];
  let hitIndex = -1;

  function clearSearchHighlights() {
    if (!docBody) return;
    const marks = docBody.querySelectorAll("mark.hwp-search-hit");
    marks.forEach(function (m) {
      const parent = m.parentNode;
      if (!parent) return;
      parent.replaceChild(document.createTextNode(m.textContent || ""), m);
      parent.normalize();
    });
    hits = [];
    hitIndex = -1;
    if (searchCount) searchCount.textContent = "0 / 0";
  }

  function runSearch() {
    clearSearchHighlights();
    if (!docBody || !searchInput) return;
    const query = searchInput.value;
    if (!query || query.length < 1) return;
    const caseSensitive = Boolean(searchCase && searchCase.checked);
    const needle = caseSensitive ? query : query.toLowerCase();

    const walker = document.createTreeWalker(docBody, NodeFilter.SHOW_TEXT, null);
    const textNodes = [];
    let node = walker.nextNode();
    while (node) {
      if (node.nodeValue && node.nodeValue.trim().length > 0) {
        const parentTag = node.parentElement ? node.parentElement.tagName : "";
        if (parentTag !== "SCRIPT" && parentTag !== "STYLE") {
          textNodes.push(node);
        }
      }
      node = walker.nextNode();
    }

    textNodes.forEach(function (tn) {
      const val = tn.nodeValue || "";
      const hay = caseSensitive ? val : val.toLowerCase();
      let start = 0;
      let idx = hay.indexOf(needle, start);
      if (idx === -1) return;
      const frag = document.createDocumentFragment();
      while (idx !== -1) {
        if (idx > start) frag.appendChild(document.createTextNode(val.slice(start, idx)));
        const mark = document.createElement("mark");
        mark.className = "hwp-search-hit";
        mark.textContent = val.slice(idx, idx + query.length);
        frag.appendChild(mark);
        hits.push(mark);
        start = idx + query.length;
        idx = hay.indexOf(needle, start);
      }
      if (start < val.length) frag.appendChild(document.createTextNode(val.slice(start)));
      if (tn.parentNode) tn.parentNode.replaceChild(frag, tn);
    });

    if (hits.length > 0) {
      focusHit(0);
    } else if (searchCount) {
      searchCount.textContent = "0 / 0";
      announce("No matches found");
    }
  }

  function focusHit(nextIdx) {
    if (hits.length === 0) return;
    if (hitIndex >= 0 && hits[hitIndex]) hits[hitIndex].classList.remove("is-current");
    hitIndex = ((nextIdx % hits.length) + hits.length) % hits.length;
    const cur = hits[hitIndex];
    cur.classList.add("is-current");
    cur.scrollIntoView({ behavior: "smooth", block: "center" });
    if (searchCount) searchCount.textContent = (hitIndex + 1) + " / " + hits.length;
    announce("Match " + (hitIndex + 1) + " of " + hits.length);
  }

  function openSearch() {
    if (!searchBar) return;
    searchBar.removeAttribute("hidden");
    if (btnSearchToggle) btnSearchToggle.setAttribute("aria-expanded", "true");
    if (searchInput) {
      searchInput.focus();
      searchInput.select();
    }
  }
  function closeSearch() {
    clearSearchHighlights();
    if (searchBar) searchBar.setAttribute("hidden", "");
    if (btnSearchToggle) btnSearchToggle.setAttribute("aria-expanded", "false");
  }
  if (btnSearchToggle) {
    btnSearchToggle.addEventListener("click", function () {
      if (searchBar && searchBar.hasAttribute("hidden")) openSearch(); else closeSearch();
    });
  }
  if (searchInput) {
    searchInput.addEventListener("input", runSearch);
    searchInput.addEventListener("keydown", function (ev) {
      if (ev.key === "Enter") {
        ev.preventDefault();
        focusHit(ev.shiftKey ? hitIndex - 1 : hitIndex + 1);
      } else if (ev.key === "Escape") {
        ev.preventDefault();
        closeSearch();
      }
    });
  }
  if (searchCase) searchCase.addEventListener("change", runSearch);
  if (btnSearchNext) btnSearchNext.addEventListener("click", function () { focusHit(hitIndex + 1); });
  if (btnSearchPrev) btnSearchPrev.addEventListener("click", function () { focusHit(hitIndex - 1); });
  if (btnSearchClear) btnSearchClear.addEventListener("click", closeSearch);

  // ---- Footnote Preview Popover ----
  const popover = document.getElementById("pub-fn-popover");
  const popTitle = document.getElementById("pub-fn-popover-title");
  const popBody = document.getElementById("pub-fn-popover-body");
  const popJump = document.getElementById("pub-fn-popover-jump");
  const popClose = document.getElementById("pub-fn-popover-close");
  if (popover && popBody && docBody) {
    docBody.addEventListener("click", function (ev) {
      const link = ev.target && ev.target.closest ? ev.target.closest("a[role='doc-noteref']") : null;
      if (!link) return;
      const href = link.getAttribute("href") || "";
      if (!href.startsWith("#")) return;
      const target = document.getElementById(href.slice(1));
      if (!target) return;
      ev.preventDefault();
      if (popTitle) popTitle.textContent = link.getAttribute("aria-label") || "Footnote";
      popBody.textContent = (target.textContent || "").replace(/\u21A9/g, "").trim();
      if (popJump) popJump.setAttribute("href", href);
      popover.removeAttribute("hidden");
    });
    if (popClose) popClose.addEventListener("click", function () { popover.setAttribute("hidden", ""); });
    if (popJump) popJump.addEventListener("click", function () { popover.setAttribute("hidden", ""); });
  }

  // ---- Reading Progress Bar ----
  const progressBar = document.getElementById("pub-progress-bar");
  if (progressBar) {
    window.addEventListener("scroll", function () {
      const docH = document.documentElement.scrollHeight - window.innerHeight;
      const pct = docH > 0 ? Math.max(0, Math.min(100, (window.scrollY / docH) * 100)) : 100;
      progressBar.style.width = pct.toFixed(1) + "%";
      progressBar.setAttribute("aria-valuenow", String(Math.round(pct)));
    }, { passive: true });
  }

  // ---- Keyboard Shortcuts (Ctrl+F, Ctrl+/-/0, Escape) ----
  document.addEventListener("keydown", function (ev) {
    const mod = ev.ctrlKey || ev.metaKey;
    if (mod && ev.key.toLowerCase() === "f") {
      ev.preventDefault();
      openSearch();
    } else if (mod && (ev.key === "=" || ev.key === "+")) {
      ev.preventDefault();
      setZoom(zoomPct + 10);
    } else if (mod && ev.key === "-") {
      ev.preventDefault();
      setZoom(zoomPct - 10);
    } else if (mod && ev.key === "0") {
      ev.preventDefault();
      setZoom(100);
    } else if (ev.key === "Escape") {
      if (searchBar && !searchBar.hasAttribute("hidden")) closeSearch();
      if (popover && !popover.hasAttribute("hidden")) popover.setAttribute("hidden", "");
    }
  });
})();"##;
