//! Fixed-layout & semantic HTML5 renderer backend (Wave 7A).
//!
//! Modularized into:
//! - [`fixed`]: Standalone, print-ready fixed-layout HTML5 (`@page`, responsive mm page frames,
//!   inline layered SVG artwork, transparent selectable `TextSourceTable` overlay, clickable
//!   annotations, and interactive TOC sidebar from `bookmarks`).
//! - [`semantic`]: Clean, accessible semantic HTML5 (`<article>`, `<h1>..<h6>`, `<table>` with
//!   `<thead>`/`colspan`/`rowspan`, `<figure>`/`<figcaption>`, `<ruby>`/`<rt>` for Dutmal,
//!   `<aside role="doc-footnote">`, inline SVG equations/charts, and data-URI images).

pub mod epub_pro;
pub mod fixed;
pub mod pro;
pub mod semantic;

#[cfg(test)]
mod tests;

use crate::paint::BackendCapabilities;

pub use fixed::{
    FixedHtmlOptions, render_document_to_fixed_html, render_layout_pages_to_fixed_html,
    render_paint_document_to_fixed_html,
};
pub use semantic::{
    SemanticHtmlOptions, render_document_lossless_to_semantic_html,
    render_document_to_semantic_html,
};

/// Declare the canonical [`BackendCapabilities`] of the HTML5 export backend.
pub fn html5_capabilities() -> BackendCapabilities {
    BackendCapabilities::html5()
}
