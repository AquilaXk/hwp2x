//! CSS Paged Media Level 3, responsive CSS Grid/Subgrid tables, and automatic dark-mode theming.
//!
//! Generates standards-compliant CSS targeting print/paged engines and modern browsers:
//! - `@page`, `@page :first`, `@page :left`, `@page :right`, and named per-section `@page` rules
//! - Running headers & footers via `position: running(header)` / `position: running(footer)`
//! - Page numbering margin boxes `@bottom-center { content: counter(page) " / " counter(pages); }`
//! - Footnote area `@footnote` and `float: footnote` rules
//! - Responsive CSS Grid / Subgrid tables with `td[data-label]::before` mobile reflow
//! - Automatic `prefers-color-scheme: dark` theming with light-paper `@media print` reset

use crate::model::{Document, PageDef};
use crate::renderer::fast_fmt::write_f2;
use std::fmt::Write as _;

/// Page counter formatting template for `@page` bottom margin boxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageCounterFormat {
    /// `"1 / 12"` — `counter(page) " / " counter(pages)`.
    #[default]
    PageOfPages,
    /// `"1"` — `counter(page)`.
    PageOnly,
    /// `"- 1 -"` — `"- " counter(page) " -"`.
    DashPageDash,
}

impl PageCounterFormat {
    pub const fn css_content(self) -> &'static str {
        match self {
            Self::PageOfPages => r#"counter(page) " / " counter(pages)"#,
            Self::PageOnly => "counter(page)",
            Self::DashPageDash => r#""- " counter(page) " -""#,
        }
    }
}

/// Configuration options for CSS Paged Media & responsive stylesheet generation.
#[derive(Debug, Clone, PartialEq)]
pub struct PagedMediaOptions {
    pub page_width_mm: f64,
    pub page_height_mm: f64,
    pub margin_top_mm: f64,
    pub margin_right_mm: f64,
    pub margin_bottom_mm: f64,
    pub margin_left_mm: f64,
    pub gutter_mm: f64,
    pub suppress_first_page_header: bool,
    pub page_counter_format: PageCounterFormat,
    pub include_dark_mode: bool,
    pub include_responsive_tables: bool,
    pub mobile_breakpoint_px: u32,
}

impl Default for PagedMediaOptions {
    fn default() -> Self {
        Self {
            page_width_mm: 210.0,
            page_height_mm: 297.0,
            margin_top_mm: 20.0,
            margin_right_mm: 25.0,
            margin_bottom_mm: 20.0,
            margin_left_mm: 25.0,
            gutter_mm: 5.0,
            suppress_first_page_header: true,
            page_counter_format: PageCounterFormat::PageOfPages,
            include_dark_mode: true,
            include_responsive_tables: true,
            mobile_breakpoint_px: 768,
        }
    }
}

impl PagedMediaOptions {
    /// Populate page geometry and margins from a Hancom [`PageDef`].
    pub fn from_page_def(page_def: &PageDef) -> Self {
        Self {
            page_width_mm: page_def.effective_width().to_mm().max(40.0),
            page_height_mm: page_def.effective_height().to_mm().max(40.0),
            margin_top_mm: (page_def.margins.top.to_mm() + page_def.header_margin.to_mm())
                .clamp(5.0, 80.0),
            margin_right_mm: page_def.margins.right.to_mm().clamp(5.0, 80.0),
            margin_bottom_mm: (page_def.margins.bottom.to_mm() + page_def.footer_margin.to_mm())
                .clamp(5.0, 80.0),
            margin_left_mm: page_def.margins.left.to_mm().clamp(5.0, 80.0),
            gutter_mm: page_def.gutter.to_mm().clamp(0.0, 40.0),
            ..Self::default()
        }
    }
}

/// Generate a complete CSS Paged Media + responsive HTML5 + dark-mode stylesheet.
pub fn build_paged_media_css(options: &PagedMediaOptions) -> String {
    let mut css = String::with_capacity(6144);
    append_theme_tokens(&mut css, options.include_dark_mode);
    append_base_responsive_layout(&mut css);
    append_paged_rules(&mut css, options);
    if options.include_responsive_tables {
        append_responsive_table_css(&mut css, options.mobile_breakpoint_px);
    }
    append_print_media_overrides(&mut css);
    css
}

/// Generate a CSS Paged Media stylesheet calibrated to every [`crate::model::Section`] in `doc`,
/// emitting named `@page section-N` rules when sections have distinct geometry or orientation.
pub fn build_document_paged_css(doc: &Document, options: &PagedMediaOptions) -> String {
    let mut base_opts = options.clone();
    if let Some(first_sec) = doc.sections.first() {
        let from_doc = PagedMediaOptions::from_page_def(&first_sec.page_def);
        base_opts.page_width_mm = from_doc.page_width_mm;
        base_opts.page_height_mm = from_doc.page_height_mm;
        base_opts.margin_top_mm = from_doc.margin_top_mm;
        base_opts.margin_right_mm = from_doc.margin_right_mm;
        base_opts.margin_bottom_mm = from_doc.margin_bottom_mm;
        base_opts.margin_left_mm = from_doc.margin_left_mm;
        if from_doc.gutter_mm > 0.0 {
            base_opts.gutter_mm = from_doc.gutter_mm;
        }
    }

    let mut css = build_paged_media_css(&base_opts);

    if doc.sections.len() > 1 {
        css.push_str("\n/* Per-section named @page rules */\n");
        for (idx, sec) in doc.sections.iter().enumerate() {
            let sp = PagedMediaOptions::from_page_def(&sec.page_def);
            let _ = write!(css, "@page section-{idx} {{\n  size: ");
            write_f2(&mut css, sp.page_width_mm);
            css.push_str("mm ");
            write_f2(&mut css, sp.page_height_mm);
            css.push_str("mm;\n  margin: ");
            write_f2(&mut css, sp.margin_top_mm);
            css.push_str("mm ");
            write_f2(&mut css, sp.margin_right_mm);
            css.push_str("mm ");
            write_f2(&mut css, sp.margin_bottom_mm);
            css.push_str("mm ");
            write_f2(&mut css, sp.margin_left_mm);
            css.push_str("mm;\n}\n");
            let _ = writeln!(
                css,
                ".hwp-section-{idx} {{ page: section-{idx}; break-before: page; }}"
            );
        }
        css.push_str(".hwp-section-0 { break-before: auto; }\n");
    }

    css
}

fn append_theme_tokens(css: &mut String, include_dark_mode: bool) {
    css.push_str(
        r#":root {
  color-scheme: light dark;
  --hwp-bg: #f3f4f6;
  --hwp-surface: #ffffff;
  --hwp-surface-alt: #f9fafb;
  --hwp-text: #111827;
  --hwp-muted: #4b5563;
  --hwp-border: #d1d5db;
  --hwp-accent: #1d4ed8;
  --hwp-accent-soft: #eff6ff;
  --hwp-table-header: #f3f4f6;
  --hwp-focus: #1d4ed8;
  --hwp-shadow: 0 2px 10px rgba(15, 23, 42, 0.08);
}
"#,
    );

    if include_dark_mode {
        css.push_str(
            r#"@media (prefers-color-scheme: dark) {
  :root:not([data-theme="light"]) {
    --hwp-bg: #0f172a;
    --hwp-surface: #1e293b;
    --hwp-surface-alt: #162033;
    --hwp-text: #f1f5f9;
    --hwp-muted: #94a3b8;
    --hwp-border: #334155;
    --hwp-accent: #60a5fa;
    --hwp-accent-soft: #1e3a5f;
    --hwp-table-header: #273549;
    --hwp-focus: #93c5fd;
    --hwp-shadow: 0 2px 14px rgba(0, 0, 0, 0.45);
  }
}
[data-theme="dark"] {
  --hwp-bg: #0f172a;
  --hwp-surface: #1e293b;
  --hwp-surface-alt: #162033;
  --hwp-text: #f1f5f9;
  --hwp-muted: #94a3b8;
  --hwp-border: #334155;
  --hwp-accent: #60a5fa;
  --hwp-accent-soft: #1e3a5f;
  --hwp-table-header: #273549;
  --hwp-focus: #93c5fd;
  --hwp-shadow: 0 2px 14px rgba(0, 0, 0, 0.45);
}
"#,
        );
    }
}

fn append_base_responsive_layout(css: &mut String) {
    css.push_str(
        r#"*, *::before, *::after { box-sizing: border-box; }
html { font-size: 16px; scroll-behavior: smooth; }
body {
  margin: 0;
  padding: clamp(12px, 3vw, 28px);
  background: var(--hwp-bg);
  color: var(--hwp-text);
  font-family: "Noto Sans KR", "Malgun Gothic", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  line-height: 1.68;
  -webkit-font-smoothing: antialiased;
}
.hwp-skip-link {
  position: absolute;
  left: -9999px;
  top: 8px;
  z-index: 1000;
  background: var(--hwp-accent);
  color: #ffffff;
  padding: 8px 14px;
  border-radius: 6px;
  font-weight: 600;
  text-decoration: none;
}
.hwp-skip-link:focus { left: 12px; outline: 3px solid var(--hwp-focus); outline-offset: 2px; }
:focus-visible { outline: 3px solid var(--hwp-focus); outline-offset: 2px; }
.hwp-responsive-doc {
  max-width: min(860px, 100%);
  margin: 0 auto;
  background: var(--hwp-surface);
  color: var(--hwp-text);
  padding: clamp(18px, 4vw, 48px);
  border-radius: 10px;
  box-shadow: var(--hwp-shadow);
  border: 1px solid var(--hwp-border);
}
.hwp-responsive-doc h1,
.hwp-responsive-doc h2,
.hwp-responsive-doc h3,
.hwp-responsive-doc h4,
.hwp-responsive-doc h5,
.hwp-responsive-doc h6 {
  line-height: 1.3;
  margin-top: 1.4em;
  margin-bottom: 0.5em;
  break-after: avoid;
  page-break-after: avoid;
}
.hwp-responsive-doc a { color: var(--hwp-accent); text-underline-offset: 2px; }
.hwp-responsive-doc img,
.hwp-responsive-doc svg { max-width: 100%; height: auto; }
.hwp-toc {
  background: var(--hwp-surface-alt);
  border: 1px solid var(--hwp-border);
  padding: 14px 18px;
  border-radius: 8px;
  margin-bottom: 24px;
}
.hwp-toc h2 { margin: 0 0 8px; font-size: 1rem; }
.hwp-toc ol { margin: 0; padding-left: 20px; }
.hwp-toc li { margin: 4px 0; }
.hwp-figure { margin: 18px 0; text-align: center; break-inside: avoid; }
.hwp-figure figcaption { font-size: 0.88rem; color: var(--hwp-muted); margin-top: 6px; }
.hwp-footnotes {
  margin-top: 32px;
  padding-top: 12px;
  border-top: 1px solid var(--hwp-border);
  font-size: 0.9rem;
  color: var(--hwp-muted);
}
.hwp-footnote-item { margin: 6px 0; }
.hwp-fn-back { text-decoration: none; margin-left: 6px; }
.hwp-header, .hwp-footer {
  font-size: 0.85rem;
  color: var(--hwp-muted);
  border-bottom: 1px solid var(--hwp-border);
  padding-bottom: 8px;
  margin-bottom: 16px;
}
.hwp-footer { border-bottom: none; border-top: 1px solid var(--hwp-border); padding-top: 8px; margin-top: 24px; margin-bottom: 0; }
ruby rt { font-size: 0.62em; color: var(--hwp-muted); }
"#,
    );
}

fn append_paged_rules(css: &mut String, options: &PagedMediaOptions) {
    let counter_expr = options.page_counter_format.css_content();
    let left_margin_verso = options.margin_left_mm;
    let right_margin_verso = options.margin_right_mm + options.gutter_mm;
    let left_margin_recto = options.margin_left_mm + options.gutter_mm;
    let right_margin_recto = options.margin_right_mm;

    css.push_str("\n/* CSS Paged Media Level 3 */\n@page {\n  size: ");
    write_f2(css, options.page_width_mm);
    css.push_str("mm ");
    write_f2(css, options.page_height_mm);
    css.push_str("mm;\n  margin: ");
    write_f2(css, options.margin_top_mm);
    css.push_str("mm ");
    write_f2(css, options.margin_right_mm);
    css.push_str("mm ");
    write_f2(css, options.margin_bottom_mm);
    css.push_str("mm ");
    write_f2(css, options.margin_left_mm);
    css.push_str("mm;\n");
    css.push_str("  @top-center { content: element(header); font-size: 8.5pt; color: #4b5563; }\n");
    let _ = writeln!(
        css,
        "  @bottom-center {{ content: {counter_expr}; font-size: 8.5pt; color: #4b5563; }}"
    );
    css.push_str(
        "  @bottom-right { content: element(footer); font-size: 8.5pt; color: #4b5563; }\n",
    );
    css.push_str("  @footnote {\n    border-top: 0.5pt solid #9ca3af;\n    padding-top: 4pt;\n    margin-top: 8pt;\n  }\n}\n");

    // @page :left (verso / even pages)
    css.push_str("@page :left {\n  margin-left: ");
    write_f2(css, left_margin_verso);
    css.push_str("mm;\n  margin-right: ");
    write_f2(css, right_margin_verso);
    css.push_str("mm;\n");
    css.push_str(
        "  @top-left { content: element(header-left); font-size: 8.5pt; color: #4b5563; }\n",
    );
    css.push_str("  @bottom-left { content: counter(page); font-size: 8.5pt; color: #4b5563; }\n");
    let _ = writeln!(
        css,
        "  @bottom-center {{ content: {counter_expr}; font-size: 8.5pt; color: #4b5563; }}"
    );
    css.push_str("}\n");

    // @page :right (recto / odd pages)
    css.push_str("@page :right {\n  margin-left: ");
    write_f2(css, left_margin_recto);
    css.push_str("mm;\n  margin-right: ");
    write_f2(css, right_margin_recto);
    css.push_str("mm;\n");
    css.push_str(
        "  @top-right { content: element(header-right); font-size: 8.5pt; color: #4b5563; }\n",
    );
    css.push_str("  @bottom-right { content: counter(page); font-size: 8.5pt; color: #4b5563; }\n");
    let _ = writeln!(
        css,
        "  @bottom-center {{ content: {counter_expr}; font-size: 8.5pt; color: #4b5563; }}"
    );
    css.push_str("}\n");

    // @page :first (cover / opening page)
    css.push_str("@page :first {\n");
    if options.suppress_first_page_header {
        css.push_str("  @top-left { content: none; }\n");
        css.push_str("  @top-center { content: none; }\n");
        css.push_str("  @top-right { content: none; }\n");
    }
    let _ = writeln!(
        css,
        "  @bottom-center {{ content: {counter_expr}; font-size: 8.5pt; color: #4b5563; }}"
    );
    css.push_str("}\n");

    // Running header/footer elements & paged footnotes
    css.push_str(
        r#".hwp-running-header { position: running(header); }
.hwp-running-header-left { position: running(header-left); }
.hwp-running-header-right { position: running(header-right); }
.hwp-running-footer { position: running(footer); }
.hwp-paged-footnote { display: none; }
@media print {
  .hwp-paged-footnote {
    display: inline;
    float: footnote;
    font-size: 8.5pt;
    line-height: 1.4;
  }
  ::footnote-call {
    content: "[" counter(footnote) "]";
    font-size: 0.75em;
    vertical-align: super;
  }
  ::footnote-marker {
    content: counter(footnote) ". ";
    font-weight: 600;
  }
}
"#,
    );
}

fn append_responsive_table_css(css: &mut String, mobile_breakpoint_px: u32) {
    let bp = mobile_breakpoint_px.max(320);
    css.push_str(
        r#"/* Responsive CSS Grid / Subgrid tables with data-label mobile reflow */
.hwp-table-wrap {
  width: 100%;
  overflow-x: auto;
  margin: 16px 0;
  border-radius: 6px;
}
.hwp-responsive-table {
  width: 100%;
  border-collapse: collapse;
  border: 1px solid var(--hwp-border);
  background: var(--hwp-surface);
}
.hwp-responsive-table th,
.hwp-responsive-table td {
  border: 1px solid var(--hwp-border);
  padding: 8px 12px;
  text-align: left;
  vertical-align: top;
}
.hwp-responsive-table thead th {
  background: var(--hwp-table-header);
  font-weight: 700;
}
@supports (grid-template-columns: subgrid) {
  .hwp-responsive-table.hwp-grid-table {
    display: grid;
    grid-template-columns: repeat(var(--hwp-cols, 2), minmax(0, 1fr));
  }
  .hwp-responsive-table.hwp-grid-table thead,
  .hwp-responsive-table.hwp-grid-table tbody,
  .hwp-responsive-table.hwp-grid-table tr {
    display: grid;
    grid-column: 1 / -1;
    grid-template-columns: subgrid;
  }
}
"#,
    );
    let _ = writeln!(
        css,
        r#"@media screen and (max-width: {bp}px) {{
  .hwp-responsive-table,
  .hwp-responsive-table.hwp-grid-table {{
    display: block;
    border: 0;
  }}
  .hwp-responsive-table thead {{
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
    white-space: nowrap;
  }}
  .hwp-responsive-table tbody,
  .hwp-responsive-table tr {{
    display: block;
  }}
  .hwp-responsive-table tr {{
    margin-bottom: 12px;
    border: 1px solid var(--hwp-border);
    border-radius: 6px;
    background: var(--hwp-surface-alt);
    overflow: hidden;
  }}
  .hwp-responsive-table td,
  .hwp-responsive-table th {{
    display: grid;
    grid-template-columns: minmax(96px, 38%) 1fr;
    gap: 8px;
    border: 0;
    border-bottom: 1px solid var(--hwp-border);
    padding: 8px 10px;
  }}
  .hwp-responsive-table td:last-child,
  .hwp-responsive-table th:last-child {{
    border-bottom: 0;
  }}
  .hwp-responsive-table td[data-label]::before {{
    content: attr(data-label);
    font-weight: 700;
    color: var(--hwp-muted);
    word-break: break-word;
  }}
}}"#
    );
}

fn append_print_media_overrides(css: &mut String) {
    css.push_str(
        r#"@media print {
  :root, [data-theme="dark"] {
    --hwp-bg: #ffffff;
    --hwp-surface: #ffffff;
    --hwp-surface-alt: #ffffff;
    --hwp-text: #000000;
    --hwp-muted: #374151;
    --hwp-border: #9ca3af;
    --hwp-accent: #111827;
    --hwp-table-header: #f3f4f6;
  }
  body { background: #ffffff; color: #000000; padding: 0; }
  .hwp-skip-link { display: none !important; }
  .hwp-responsive-doc { max-width: none; padding: 0; border: 0; border-radius: 0; box-shadow: none; }
  .hwp-table-wrap { overflow: visible; }
  .hwp-responsive-table { page-break-inside: auto; }
  .hwp-responsive-table tr { break-inside: avoid; page-break-inside: avoid; }
}
"#,
    );
}
