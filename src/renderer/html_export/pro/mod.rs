//! Wave 16 Pro Web & Accessibility Exporters (`src/renderer/html_export/pro/`).
//!
//! Modularized into:
//! - [`svg_a11y`]: Accessible ARIA SVG 1.1/2.0 exporter with `role="document"`, `<title>`,
//!   `<desc>`, `aria-labelledby`, semantic `<g role="heading" aria-level="N">`,
//!   `<g role="table">`, `<g role="figure">`, logical reading-order text groups, and
//!   high-contrast focus outlines.
//! - [`paged_css`]: CSS Paged Media Level 3 generator (`@page`, `:left`, `:right`, `:first`,
//!   `position: running(header/footer)`, `counter(page) " / " counter(pages)`, `@footnote`,
//!   CSS Grid/Subgrid responsive table reflow, and automatic `prefers-color-scheme: dark`).
//! - [`responsive`]: Responsive mobile-friendly semantic HTML5 renderer powered by CSS Paged
//!   Media, `data-label` table reflow, dark-mode theming, and strict XSS escaping.
//! - [`viewer_bundle`]: Zero-CDN, self-contained single-file interactive HTML5 Document Viewer
//!   bundling rendered pages, live interactive sidebar TOC, client-side instant text search &
//!   highlight, zoom controls (`FitWidth`/`FitPage`/`50%–200%`), dark mode toggle, and print.

pub mod paged_css;
pub mod responsive;
pub mod svg_a11y;
pub mod viewer_bundle;

#[cfg(test)]
mod tests;

pub use paged_css::{
    PageCounterFormat, PagedMediaOptions, build_document_paged_css, build_paged_media_css,
};
pub use responsive::{
    ResponsiveHtmlOptions, render_document_lossless_to_responsive_html,
    render_document_to_responsive_html,
};
pub use svg_a11y::{
    AccessibleSvgOptions, SvgA11yVersion, SvgSemanticHint, SvgSemanticKind, render_accessible_svg,
    render_accessible_svg_with_hints, render_document_accessible_svgs,
    render_paint_document_accessible_svgs, render_paint_page_accessible_svg,
};
pub use viewer_bundle::{
    StandaloneViewerOptions, ViewerTheme, ZoomMode,
    render_paint_document_to_standalone_viewer_html, render_standalone_viewer_html,
};

use std::fmt::Write as _;

pub(crate) const PX_TO_MM: f64 = 25.4 / 96.0;

/// Strip an optional leading `<?xml ... ?>` declaration for clean inline HTML5 embedding.
pub(crate) fn strip_xml_prolog(svg: &str) -> &str {
    if let Some(rest) = svg.strip_prefix("<?xml")
        && let Some(end) = rest.find("?>")
    {
        return rest[end + 2..].trim_start_matches(['\r', '\n']);
    }
    svg
}

/// Write a JSON string literal safely escaped for inline `<script type="application/json">`
/// embedding in HTML5.
///
/// Escapes `<`, `>`, `&`, U+2028, and U+2029 as Unicode escapes so malicious text such as
/// `</script><script>alert(1)</script>` or `<!--` can never break out of a `<script>` element.
pub(crate) fn write_json_escaped_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
