//! Print-Faithful Semantic HTML5/CSS3, Fixed-Layout & Reflowable EPUB 3.3,
//! MathML 3.0 / Core & Accessible Web Publisher (`epub_pro`).
//!
//! Modular architecture:
//! - `mod.rs`: Public orchestration API ([`WebPublishMode`], [`WebPublishConfig`],
//!   [`PublishedBundle`], [`WebPublisherPro`]), document-to-chapter semantic renderer,
//!   media asset pipeline, and XSS-hardened escaping utilities.
//! - [`css_compiler`]: Deterministic CSS3 Style-Sheet Compiler & Deduplicator,
//!   CSS Paged Media Level 3 (`@page`, `:first`, `:left`, `:right`, margin boxes,
//!   per-section named `@page`), CSS Grid / Subgrid table layout, Korean typography,
//!   and automatic WCAG 2.1 AA (`>= 4.5:1`) dark-mode HSL luminance inversion.
//! - [`epub3_builder`]: Complete EPUB 3.3 OCF ZIP package builder (uncompressed `mimetype`
//!   at byte 0, `META-INF/container.xml`, `OEBPS/content.opf` with Dublin Core +
//!   `rendition:layout` + Schema.org `a11y`, `OEBPS/nav.xhtml` with `toc`/`page-list`/`landmarks`,
//!   chapter XHTML5, embedded BinData images & `@font-face` binaries) + OCF verifier.
//! - [`mathml_a11y`]: Semantic MathML 3.0 / Core serializer for Hancom equations +
//!   ARIA 1.2 / DPUB-ARIA 1.1 enrichment (`doc-footnote`, `doc-noteref`, `doc-backlink`,
//!   `doc-toc`, `doc-pagebreak`, `<figure>`/`<figcaption>`, `<th scope>` + `<td headers>`).
//! - [`print_shell`]: Zero-CDN interactive HTML5 print-preview & book reader shell with
//!   TOC sidebar, page-jump, full-text Ctrl+F search, dark/sepia/light themes, zoom,
//!   print-ready layout toggle, and Korean typography defaults.

pub mod css_compiler;
pub mod epub3_builder;
pub mod mathml_a11y;
pub mod print_shell;

#[cfg(test)]
mod tests;

pub use css_compiler::{
    CompiledStylesheet, CssColorHsl, CssCompiler, CssCompilerOptions, CssDeclaration,
    CssDeclarationBlock, CssDeduplicationStats, DARK_MODE_INK, DARK_MODE_SURFACE,
    DARK_MODE_SURFACE_ALT, DarkColorAuditEntry, LIGHT_MODE_SURFACE, SEPIA_MODE_INK,
    SEPIA_MODE_SURFACE, WCAG_AA_LARGE_CONTRAST, WCAG_AA_NORMAL_CONTRAST, WCAG_AAA_NORMAL_CONTRAST,
    adapt_border_for_dark_mode, adapt_surface_for_dark_mode, border_line_kind_to_css,
    format_border_edge, hsl_to_rgb, invert_luminance_for_dark_mode, meets_wcag_aa,
    meets_wcag_aa_large, meets_wcag_aaa, relative_luminance, rgb_to_hsl, sanitize_embedded_css,
    srgb_channel_to_linear, wcag_contrast_ratio,
};
pub use epub3_builder::{
    DEFAULT_EPUB_MODIFIED_UTC, EPUB_MIMETYPE, Epub3Builder, EpubBuildReport, EpubLayoutMode,
    EpubManifestItem, EpubMetadata, EpubOrientation, EpubPageProgression, EpubSpineItem,
    EpubSpreadMode, OcfVerificationReport, derive_deterministic_urn, verify_epub3_ocf,
};
pub use mathml_a11y::{
    AccessibleCellMeta, AccessibleTableAnalysis, AccessibleTableRenderOptions, DpubRole,
    FootnoteLinkAudit, FootnoteRegistry, HeaderScope, MathMlDisplay, MathMlOptions,
    MathMlValidationReport, analyze_accessible_table, equation_to_accessible_label,
    render_accessible_figure, render_accessible_table, render_pagebreak_marker, render_ruby_dutmal,
    render_skip_links, render_toc_nav, serialize_eq_node_to_mathml,
    serialize_hancom_equation_to_mathml, validate_mathml_balance, verify_footnote_roundtrip,
};
pub use print_shell::{PrintShellConfig, ReaderDocumentPayload, build_print_reader_shell};

use crate::error::{Hwp2xError, Result};
use crate::model::{
    BinDataItem, ChartKind, ChartObject, Document, DocumentLossless, EquationObject, FieldControl,
    FieldKind, HeadingKind, InlineControl, Paragraph, ParagraphExt, PictureObject,
    RichInlineControl, Section, ShapeKind, ShapeObject, Table, TableCell, TextBoxObject,
    VerticalTextMode,
};
use crate::paint::{is_safe_uri_str, sha256, sha256_hex};
use crate::renderer::fast_fmt::{write_f2, write_hex_color};
use crate::renderer::html_export::fixed::{FixedHtmlOptions, render_document_to_fixed_html};
use crate::units::ColorRef;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

// ============================================================================
// Core Configuration & Public Types
// ============================================================================

/// Target publication mode for [`WebPublisherPro`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WebPublishMode {
    /// Clean, accessible reflowable semantic HTML5 with CSS Paged Media & dark mode.
    #[default]
    ReflowableSemantic,
    /// Print-faithful fixed-layout HTML5 preserving exact page dimensions & SVG artwork.
    FixedLayoutPrint,
    /// Reflowable W3C EPUB 3.3 OCF ZIP package (`rendition:layout` = `reflowable`).
    Epub3Reflowable,
    /// Fixed-layout W3C EPUB 3.3 OCF ZIP package (`rendition:layout` = `pre-paginated`).
    Epub3FixedLayout,
    /// Self-contained single-file HTML5 archive with base64 data-URI images/fonts and zero-CDN reader shell.
    SingleFileArchive,
}

impl WebPublishMode {
    pub const fn is_epub(self) -> bool {
        matches!(self, Self::Epub3Reflowable | Self::Epub3FixedLayout)
    }

    pub const fn is_fixed_layout(self) -> bool {
        matches!(self, Self::FixedLayoutPrint | Self::Epub3FixedLayout)
    }

    pub const fn is_single_file(self) -> bool {
        matches!(self, Self::SingleFileArchive)
    }

    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Epub3Reflowable | Self::Epub3FixedLayout => "application/epub+zip",
            Self::ReflowableSemantic | Self::FixedLayoutPrint | Self::SingleFileArchive => {
                "text/html; charset=utf-8"
            }
        }
    }

    pub const fn default_extension(self) -> &'static str {
        match self {
            Self::Epub3Reflowable | Self::Epub3FixedLayout => "epub",
            Self::ReflowableSemantic | Self::FixedLayoutPrint | Self::SingleFileArchive => "html",
        }
    }
}

/// Interactive reader color theme preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ReaderTheme {
    #[default]
    System,
    Light,
    Dark,
    Sepia,
}

impl ReaderTheme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
            Self::Sepia => "sepia",
        }
    }
}

/// Curated typographic scale & rhythm profile for web/EPUB publishing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TypographyProfile {
    #[default]
    KoreanDefault,
    Academic,
    Novel,
    CompactReport,
    AccessibilityLarge,
}

/// Strategy for splitting a multi-section or multi-heading document into EPUB chapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ChapterSplitPolicy {
    /// Emit one chapter per Hancom [`Section`].
    #[default]
    PerSection,
    /// Split into a new chapter whenever an outline heading at `<= level` is encountered.
    HeadingLevel(u8),
    /// Combine the entire document into a single chapter XHTML file.
    SingleChapter,
    /// Split on explicit paragraph page breaks.
    PageBreak,
}

/// Page counter format emitted in CSS Paged Media `@page` margin boxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PageNumberFormat {
    /// `counter(page) " / " counter(pages)` -> `"1 / 12"`.
    #[default]
    PageOfPages,
    /// `counter(page)` -> `"1"`.
    PageOnly,
    /// `"- " counter(page) " -"` -> `"- 1 -"`.
    DashPageDash,
    /// `counter(page) " 쪽 / 총 " counter(pages) " 쪽"`.
    KoreanPage,
}

impl PageNumberFormat {
    pub const fn css_counter_expr(self) -> &'static str {
        match self {
            Self::PageOfPages => r#"counter(page) " / " counter(pages)"#,
            Self::PageOnly => "counter(page)",
            Self::DashPageDash => r#""- " counter(page) " -""#,
            Self::KoreanPage => r#"counter(page) " 쪽 / 총 " counter(pages) " 쪽""#,
        }
    }
}

/// Schema.org & EPUB Accessibility 1.1 (`a11y`) metadata specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpubAccessibilityMeta {
    pub access_modes: Vec<String>,
    pub access_modes_sufficient: Vec<String>,
    pub accessibility_features: Vec<String>,
    pub accessibility_hazards: Vec<String>,
    pub accessibility_summary: String,
    pub conforms_to: Option<String>,
    pub certified_by: Option<String>,
}

impl Default for EpubAccessibilityMeta {
    fn default() -> Self {
        Self {
            access_modes: vec!["textual".to_string()],
            access_modes_sufficient: vec!["textual".to_string()],
            accessibility_features: vec![
                "structuralNavigation".to_string(),
                "tableOfContents".to_string(),
                "readingOrder".to_string(),
                "displayTransformability".to_string(),
                "alternativeText".to_string(),
            ],
            accessibility_hazards: vec!["none".to_string()],
            accessibility_summary:
                "This publication conforms to WCAG 2.1 Level AA with semantic HTML5 landmarks, DPUB-ARIA notes, accessible tables, and MathML 3.0 equations."
                    .to_string(),
            conforms_to: Some(
                "http://www.idpf.org/epub/a11y/accessibility-20170105.html#wcag-aa".to_string(),
            ),
            certified_by: Some("hwp2x WebPublisherPro".to_string()),
        }
    }
}

/// Embedded font binary passed into [`WebPublishConfig`] for `@font-face` and EPUB packaging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedFontAsset {
    pub manifest_id: String,
    pub family_name: String,
    /// Relative path inside `OEBPS/` (e.g., `fonts/noto-serif-kr.woff2`).
    pub epub_href: String,
    /// URL emitted in CSS `@font-face` (`../fonts/...` for EPUB or `data:...;base64,...` for single-file).
    pub css_url: String,
    pub media_type: String,
    pub weight: String,
    pub style: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub bytes: Vec<u8>,
}

impl EmbeddedFontAsset {
    /// Create a font asset from raw WOFF2/WOFF/TTF/OTF bytes with automatic MIME detection.
    pub fn from_bytes(
        family_name: impl Into<String>,
        filename: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Self {
        let fname = filename.into();
        let media_type = detect_font_mime(&bytes, &fname).to_string();
        let safe_name = sanitize_asset_filename(&fname, "font.ttf");
        let manifest_id = format!("font-{}", sanitize_css_ident(&safe_name, "0"));
        let epub_href = format!("fonts/{safe_name}");
        let css_url = format!("../fonts/{safe_name}");
        Self {
            manifest_id,
            family_name: family_name.into(),
            epub_href,
            css_url,
            media_type,
            weight: "400".to_string(),
            style: "normal".to_string(),
            bytes,
        }
    }
}

/// Embedded image resource derived from [`crate::model::DocInfo::bin_data`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedImageAsset {
    pub bin_item_id: u16,
    pub manifest_id: String,
    /// Path relative to `OEBPS/` (e.g., `images/img-001.png`).
    pub epub_href: String,
    pub media_type: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub bytes: Vec<u8>,
    pub is_cover: bool,
}

/// Hierarchical TOC entry shared across HTML5 reader shell, `nav.xhtml`, and `toc.ncx`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocEntry {
    pub id: String,
    pub level: u8,
    pub title: String,
    pub chapter_href: Option<String>,
    pub page_number: Option<usize>,
}

/// Print-correspondence page marker entry for `page-list` and interactive page-jump.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageListEntry {
    pub page_number: usize,
    pub label: String,
    pub chapter_href: String,
    pub anchor_id: String,
}

/// EPUB 3.3 `landmarks` navigation item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandmarkEntry {
    pub epub_type: String,
    pub href: String,
    pub label: String,
}

/// Registered footnote/endnote record for bidirectional DPUB-ARIA linking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FootnoteRecord {
    pub sequence: usize,
    pub display_number: u16,
    pub is_endnote: bool,
    pub ref_id: String,
    pub note_id: String,
    pub body_html: String,
    pub plain_text: String,
}

/// Intermediate compiled chapter passed to [`Epub3Builder`] or combined for HTML5 output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChapterDocument {
    pub id: String,
    /// Relative path inside `OEBPS/` (e.g. `text/chapter-001.xhtml`).
    pub filename: String,
    pub title: String,
    pub body_html: String,
    pub has_mathml: bool,
    pub has_svg: bool,
    pub viewport_width_px: u32,
    pub viewport_height_px: u32,
    pub section_index: usize,
}

/// Complete configuration for [`WebPublisherPro`].
#[derive(Debug, Clone, PartialEq)]
pub struct WebPublishConfig {
    pub mode: WebPublishMode,
    pub title_override: Option<String>,
    pub author_override: Option<String>,
    pub publisher: String,
    pub lang: String,
    /// Deterministic ISO-8601 UTC timestamp for EPUB `dcterms:modified` (zero `std::time`).
    pub modified_utc: String,
    pub typography_profile: TypographyProfile,
    pub page_number_format: PageNumberFormat,
    pub chapter_split: ChapterSplitPolicy,
    /// Wrap HTML output inside the zero-CDN interactive print-preview & book reader shell.
    pub use_print_shell: bool,
    pub print_shell: PrintShellConfig,
    pub include_dark_mode: bool,
    pub include_sepia_mode: bool,
    pub include_paged_media: bool,
    pub include_grid_tables: bool,
    pub include_korean_typography: bool,
    pub include_mathml_semantics: bool,
    pub include_epub_legacy_ncx: bool,
    pub include_generated_cover: bool,
    pub minify_css: bool,
    pub dark_mode_min_contrast: f64,
    pub class_prefix: String,
    pub accessibility: EpubAccessibilityMeta,
    pub embedded_fonts: Vec<EmbeddedFontAsset>,
    pub custom_css: Option<String>,
}

impl Default for WebPublishConfig {
    fn default() -> Self {
        Self {
            mode: WebPublishMode::ReflowableSemantic,
            title_override: None,
            author_override: None,
            publisher: "hwp2x WebPublisherPro".to_string(),
            lang: "ko".to_string(),
            modified_utc: DEFAULT_EPUB_MODIFIED_UTC.to_string(),
            typography_profile: TypographyProfile::KoreanDefault,
            page_number_format: PageNumberFormat::PageOfPages,
            chapter_split: ChapterSplitPolicy::PerSection,
            use_print_shell: true,
            print_shell: PrintShellConfig::default(),
            include_dark_mode: true,
            include_sepia_mode: true,
            include_paged_media: true,
            include_grid_tables: true,
            include_korean_typography: true,
            include_mathml_semantics: true,
            include_epub_legacy_ncx: true,
            include_generated_cover: false,
            minify_css: false,
            dark_mode_min_contrast: WCAG_AA_NORMAL_CONTRAST,
            class_prefix: "hwp".to_string(),
            accessibility: EpubAccessibilityMeta::default(),
            embedded_fonts: Vec::new(),
            custom_css: None,
        }
    }
}

impl WebPublishConfig {
    /// Construct a configuration tuned for a specific [`WebPublishMode`].
    pub fn for_mode(mode: WebPublishMode) -> Self {
        let mut cfg = Self {
            mode,
            ..Self::default()
        };
        match mode {
            WebPublishMode::ReflowableSemantic => {
                cfg.use_print_shell = true;
            }
            WebPublishMode::FixedLayoutPrint => {
                cfg.use_print_shell = true;
                cfg.print_shell.initial_print_sheet_layout = true;
            }
            WebPublishMode::Epub3Reflowable => {
                cfg.use_print_shell = false;
                cfg.chapter_split = ChapterSplitPolicy::PerSection;
            }
            WebPublishMode::Epub3FixedLayout => {
                cfg.use_print_shell = false;
                cfg.chapter_split = ChapterSplitPolicy::PageBreak;
            }
            WebPublishMode::SingleFileArchive => {
                cfg.use_print_shell = true;
            }
        }
        cfg
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title_override = Some(title.into());
        self
    }

    pub fn with_author(mut self, author: impl Into<String>) -> Self {
        self.author_override = Some(author.into());
        self
    }

    pub fn with_lang(mut self, lang: impl Into<String>) -> Self {
        self.lang = lang.into();
        self
    }

    pub fn with_print_shell(mut self, enabled: bool) -> Self {
        self.use_print_shell = enabled;
        self
    }

    pub fn with_dark_mode(mut self, enabled: bool) -> Self {
        self.include_dark_mode = enabled;
        self
    }

    pub fn with_chapter_split(mut self, policy: ChapterSplitPolicy) -> Self {
        self.chapter_split = policy;
        self
    }

    pub fn with_custom_css(mut self, css: impl Into<String>) -> Self {
        self.custom_css = Some(css.into());
        self
    }

    pub fn with_embedded_font(mut self, font: EmbeddedFontAsset) -> Self {
        self.embedded_fonts.push(font);
        self
    }
}

/// Published auxiliary asset stored inside [`PublishedBundle::assets`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedAsset {
    pub path: String,
    pub media_type: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub bytes: Vec<u8>,
    pub sha256_hex: String,
    pub size_bytes: usize,
}

impl PublishedAsset {
    pub fn new(path: impl Into<String>, media_type: impl Into<String>, bytes: Vec<u8>) -> Self {
        let sha = sha256_hex(&sha256(&bytes));
        let size_bytes = bytes.len();
        Self {
            path: path.into(),
            media_type: media_type.into(),
            bytes,
            sha256_hex: sha,
            size_bytes,
        }
    }
}

/// Telemetry & quality audit statistics collected during publication.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PublishStats {
    pub section_count: usize,
    pub chapter_count: usize,
    pub paragraph_count: usize,
    pub table_count: usize,
    pub equation_count: usize,
    pub image_count: usize,
    pub font_count: usize,
    pub footnote_count: usize,
    pub word_count: usize,
    pub css_rules_emitted: usize,
    pub css_rules_eliminated: usize,
    pub css_bytes_saved_estimate: usize,
    pub dark_mode_min_contrast: f64,
    pub total_output_bytes: usize,
}

/// Complete output artifact bundle produced by [`WebPublisherPro::publish`].
#[derive(Debug, Clone)]
pub struct PublishedBundle {
    pub mode: WebPublishMode,
    /// Rendered HTML5 document for HTML modes (`ReflowableSemantic`, `FixedLayoutPrint`, `SingleFileArchive`).
    pub primary_html: Option<String>,
    /// Compiled EPUB 3.3 OCF ZIP bytes for EPUB modes (`Epub3Reflowable`, `Epub3FixedLayout`).
    pub epub_bytes: Option<Vec<u8>>,
    /// Standalone compiled & deduplicated CSS3 stylesheet.
    pub stylesheet_css: String,
    /// Compiled stylesheet metadata, class maps, and dark-mode contrast audit.
    pub compiled_stylesheet: CompiledStylesheet,
    /// EPUB build report when publishing to an EPUB mode.
    pub epub_report: Option<EpubBuildReport>,
    /// Auxiliary resources (CSS, images, fonts, chapters) keyed by relative path.
    pub assets: BTreeMap<String, PublishedAsset>,
    pub toc: Vec<TocEntry>,
    pub footnotes: Vec<FootnoteRecord>,
    pub page_list: Vec<PageListEntry>,
    pub warnings: Vec<String>,
    pub stats: PublishStats,
}

impl PublishedBundle {
    /// Returns the primary payload bytes (`epub_bytes` for EPUB modes, UTF-8 HTML bytes otherwise).
    pub fn primary_bytes(&self) -> &[u8] {
        if let Some(epub) = &self.epub_bytes {
            epub.as_slice()
        } else if let Some(html) = &self.primary_html {
            html.as_bytes()
        } else {
            &[]
        }
    }

    pub fn is_epub(&self) -> bool {
        self.mode.is_epub()
    }

    pub fn find_asset(&self, path: &str) -> Option<&PublishedAsset> {
        self.assets.get(path)
    }
}

// ============================================================================
// WebPublisherPro Orchestrator
// ============================================================================

/// High-fidelity Semantic HTML5/CSS3, Fixed-Layout Print, & EPUB 3.3 Publisher.
#[derive(Debug, Clone)]
pub struct WebPublisherPro {
    config: WebPublishConfig,
}

impl WebPublisherPro {
    pub fn new(config: WebPublishConfig) -> Self {
        Self { config }
    }

    pub fn with_defaults() -> Self {
        Self::new(WebPublishConfig::default())
    }

    pub fn config(&self) -> &WebPublishConfig {
        &self.config
    }

    /// Publish a [`Document`] according to [`WebPublishConfig::mode`].
    pub fn publish(&self, doc: &Document) -> Result<PublishedBundle> {
        self.publish_core(doc, None)
    }

    /// Publish a [`DocumentLossless`] envelope (preserving Dutmal `<ruby>`/`<rt>`,
    /// `CharOverlap`, rich border fills, and lossless metadata).
    pub fn publish_lossless(&self, lossless: &DocumentLossless) -> Result<PublishedBundle> {
        self.publish_core(&lossless.document, Some(lossless))
    }

    /// Convenience shortcut returning rendered HTML5 string directly.
    pub fn publish_html(&self, doc: &Document) -> Result<String> {
        let mut cfg = self.config.clone();
        if cfg.mode.is_epub() {
            cfg.mode = WebPublishMode::ReflowableSemantic;
        }
        let bundle = Self::new(cfg).publish(doc)?;
        bundle
            .primary_html
            .ok_or_else(|| Hwp2xError::InvalidFormat("No HTML output produced".to_string()))
    }

    /// Convenience shortcut returning compiled EPUB 3.3 ZIP bytes directly.
    pub fn publish_epub(&self, doc: &Document) -> Result<Vec<u8>> {
        let mut cfg = self.config.clone();
        if !cfg.mode.is_epub() {
            cfg.mode = WebPublishMode::Epub3Reflowable;
        }
        let bundle = Self::new(cfg).publish(doc)?;
        bundle
            .epub_bytes
            .ok_or_else(|| Hwp2xError::InvalidFormat("No EPUB output produced".to_string()))
    }

    /// Convenience shortcut returning a self-contained single-file HTML5 archive.
    pub fn publish_single_file_archive(&self, doc: &Document) -> Result<String> {
        let mut cfg = self.config.clone();
        cfg.mode = WebPublishMode::SingleFileArchive;
        cfg.use_print_shell = true;
        let bundle = Self::new(cfg).publish(doc)?;
        bundle
            .primary_html
            .ok_or_else(|| Hwp2xError::InvalidFormat("No single-file HTML produced".to_string()))
    }

    fn publish_core(
        &self,
        doc: &Document,
        lossless: Option<&DocumentLossless>,
    ) -> Result<PublishedBundle> {
        let effective_title = self
            .config
            .title_override
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| {
                if !doc.summary.title.trim().is_empty() {
                    Some(doc.summary.title.as_str())
                } else {
                    None
                }
            })
            .unwrap_or("Untitled Document")
            .to_string();

        let effective_author = self
            .config
            .author_override
            .as_deref()
            .filter(|a| !a.trim().is_empty())
            .or_else(|| {
                if !doc.summary.author.trim().is_empty() {
                    Some(doc.summary.author.as_str())
                } else {
                    None
                }
            })
            .unwrap_or("")
            .to_string();

        // 1. Prepare embedded fonts (inlining as data-URI for SingleFileArchive / HTML modes)
        let mut prepared_fonts: Vec<EmbeddedFontAsset> =
            Vec::with_capacity(self.config.embedded_fonts.len());
        for font in &self.config.embedded_fonts {
            let mut f = font.clone();
            if !self.config.mode.is_epub() && !f.bytes.is_empty() {
                let b64 = BASE64.encode(&f.bytes);
                f.css_url = format!("data:{};base64,{b64}", f.media_type);
            }
            prepared_fonts.push(f);
        }

        // 2. Compile deterministic deduplicated CSS3 stylesheet
        let css_opts = CssCompilerOptions {
            typography_profile: self.config.typography_profile,
            page_number_format: self.config.page_number_format,
            include_paged_media: self.config.include_paged_media,
            include_dark_mode: self.config.include_dark_mode,
            include_sepia_mode: self.config.include_sepia_mode,
            include_grid_tables: self.config.include_grid_tables,
            include_korean_typography: self.config.include_korean_typography,
            suppress_first_page_header: true,
            dark_mode_min_contrast: self.config.dark_mode_min_contrast,
            minify: self.config.minify_css,
            class_prefix: self.config.class_prefix.clone(),
            custom_css: self.config.custom_css.clone(),
            ..CssCompilerOptions::default()
        };
        let compiler = CssCompiler::new(css_opts);
        let compiled_css = if let Some(ll) = lossless {
            compiler.compile_lossless(ll, &prepared_fonts)
        } else {
            compiler.compile(doc, &prepared_fonts)
        };

        // 3. Extract & deduplicate embedded BinData images
        let (images, image_by_bin_id) = collect_embedded_images(&doc.doc_info.bin_data);

        // 4. Render document sections into semantic chapters + TOC + page list + footnotes
        let mut ctx = RenderContext {
            doc,
            lossless,
            config: &self.config,
            css: &compiled_css,
            image_by_bin_id: &image_by_bin_id,
            footnotes: FootnoteRegistry::new(),
            toc: Vec::new(),
            page_list: Vec::new(),
            warnings: Vec::new(),
            paragraph_count: 0,
            table_count: 0,
            equation_count: 0,
            word_count: 0,
            figure_seq: 0,
            heading_seq: 0,
            current_page: 1,
            xhtml_mode: self.config.mode.is_epub(),
            inline_data_uri_images: !self.config.mode.is_epub(),
        };

        let chapters = render_document_chapters(&mut ctx);

        let mut stats = PublishStats {
            section_count: doc.sections.len(),
            chapter_count: chapters.len(),
            paragraph_count: ctx.paragraph_count,
            table_count: ctx.table_count,
            equation_count: ctx.equation_count,
            image_count: images.len(),
            font_count: prepared_fonts.len(),
            footnote_count: ctx.footnotes.len(),
            word_count: ctx.word_count,
            css_rules_emitted: compiled_css.stats.total_rules_emitted,
            css_rules_eliminated: compiled_css.stats.rules_eliminated,
            css_bytes_saved_estimate: compiled_css.stats.bytes_saved_estimate,
            dark_mode_min_contrast: compiled_css.stats.min_dark_contrast_ratio,
            total_output_bytes: 0,
        };

        let mut assets: BTreeMap<String, PublishedAsset> = BTreeMap::new();
        assets.insert(
            "styles/stylesheet.css".to_string(),
            PublishedAsset::new(
                "styles/stylesheet.css",
                "text/css",
                compiled_css.css_text.as_bytes().to_vec(),
            ),
        );
        for img in &images {
            assets.insert(
                img.epub_href.clone(),
                PublishedAsset::new(&img.epub_href, &img.media_type, img.bytes.clone()),
            );
        }
        for font in &prepared_fonts {
            assets.insert(
                font.epub_href.clone(),
                PublishedAsset::new(&font.epub_href, &font.media_type, font.bytes.clone()),
            );
        }

        // 5. Branch on target WebPublishMode
        if self.config.mode.is_epub() {
            let layout_mode = match self.config.mode {
                WebPublishMode::Epub3FixedLayout => EpubLayoutMode::PrePaginated,
                _ => EpubLayoutMode::Reflowable,
            };
            let first_sec = doc.sections.first();
            let orientation = match first_sec {
                Some(s) if s.page_def.landscape => EpubOrientation::Landscape,
                Some(_) => EpubOrientation::Portrait,
                None => EpubOrientation::Auto,
            };
            let page_progression = match first_sec {
                Some(s)
                    if matches!(
                        s.vertical_mode,
                        VerticalTextMode::VerticalRotateLatin
                            | VerticalTextMode::VerticalUprightLatin
                    ) =>
                {
                    EpubPageProgression::Rtl
                }
                _ => EpubPageProgression::Ltr,
            };

            let creators = if effective_author.is_empty() {
                Vec::new()
            } else {
                vec![effective_author.clone()]
            };
            let subjects: Vec<String> = doc
                .summary
                .keywords
                .split([',', ';'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();

            let epub_meta = EpubMetadata {
                identifier: String::new(),
                title: effective_title,
                subtitle: None,
                creators,
                language: self.config.lang.clone(),
                description: if doc.summary.subject.trim().is_empty() {
                    None
                } else {
                    Some(doc.summary.subject.clone())
                },
                subjects,
                publisher: self.config.publisher.clone(),
                rights: None,
                modified_utc: self.config.modified_utc.clone(),
                layout: layout_mode,
                orientation,
                spread: if matches!(layout_mode, EpubLayoutMode::PrePaginated) {
                    EpubSpreadMode::Landscape
                } else {
                    EpubSpreadMode::Auto
                },
                page_progression,
                accessibility: self.config.accessibility.clone(),
                include_legacy_ncx: self.config.include_epub_legacy_ncx,
                include_generated_cover: self.config.include_generated_cover,
            };

            let mut builder = Epub3Builder::new(epub_meta);
            builder
                .set_stylesheet(compiled_css.css_text.clone())
                .add_chapters(chapters)
                .set_toc(ctx.toc.clone())
                .set_page_list(ctx.page_list.clone())
                .add_images(images)
                .add_fonts(prepared_fonts);

            let (epub_bytes, epub_report) = builder.build()?;
            stats.total_output_bytes = epub_bytes.len();

            let toc = ctx.toc;
            let footnotes = ctx.footnotes.records().to_vec();
            let page_list = ctx.page_list;
            let warnings = ctx.warnings;

            Ok(PublishedBundle {
                mode: self.config.mode,
                primary_html: None,
                epub_bytes: Some(epub_bytes),
                stylesheet_css: compiled_css.css_text.clone(),
                compiled_stylesheet: compiled_css,
                epub_report: Some(epub_report),
                assets,
                toc,
                footnotes,
                page_list,
                warnings,
                stats,
            })
        } else {
            // HTML5 output modes: ReflowableSemantic, FixedLayoutPrint, SingleFileArchive
            let combined_body = if matches!(self.config.mode, WebPublishMode::FixedLayoutPrint) {
                build_fixed_layout_body(doc, &effective_title, &self.config.lang, &chapters)
            } else {
                let mut body = String::with_capacity(8192);
                for ch in &chapters {
                    body.push_str(&ch.body_html);
                    body.push('\n');
                }
                let notes_html = ctx
                    .footnotes
                    .render_notes_section(&self.config.class_prefix, false);
                if !notes_html.is_empty() {
                    body.push_str(&notes_html);
                }
                body
            };

            let (page_w_mm, page_h_mm) = doc
                .sections
                .first()
                .map(|s| {
                    (
                        s.page_def.effective_width().to_mm().max(60.0),
                        s.page_def.effective_height().to_mm().max(60.0),
                    )
                })
                .unwrap_or((210.0, 297.0));

            let html = if self.config.use_print_shell
                || matches!(self.config.mode, WebPublishMode::SingleFileArchive)
            {
                let payload = ReaderDocumentPayload {
                    title: effective_title,
                    author: effective_author,
                    subject: doc.summary.subject.clone(),
                    keywords: doc.summary.keywords.clone(),
                    lang: self.config.lang.clone(),
                    mode: self.config.mode,
                    compiled_css: compiled_css.css_text.clone(),
                    body_html: combined_body,
                    toc_entries: ctx.toc.clone(),
                    page_entries: ctx.page_list.clone(),
                    page_width_mm: page_w_mm,
                    page_height_mm: page_h_mm,
                    word_count: ctx.word_count,
                    footnote_count: ctx.footnotes.len(),
                };
                build_print_reader_shell(&payload, &self.config.print_shell)
            } else {
                build_minimal_semantic_html(
                    &effective_title,
                    &effective_author,
                    doc,
                    &self.config,
                    &compiled_css.css_text,
                    &combined_body,
                    &ctx.toc,
                )
            };

            stats.total_output_bytes = html.len();

            let toc = ctx.toc;
            let footnotes = ctx.footnotes.records().to_vec();
            let page_list = ctx.page_list;
            let warnings = ctx.warnings;

            Ok(PublishedBundle {
                mode: self.config.mode,
                primary_html: Some(html),
                epub_bytes: None,
                stylesheet_css: compiled_css.css_text.clone(),
                compiled_stylesheet: compiled_css,
                epub_report: None,
                assets,
                toc,
                footnotes,
                page_list,
                warnings,
                stats,
            })
        }
    }
}

// ============================================================================
// Document-to-Chapters Semantic Rendering Engine
// ============================================================================

struct RenderContext<'a> {
    doc: &'a Document,
    lossless: Option<&'a DocumentLossless>,
    config: &'a WebPublishConfig,
    css: &'a CompiledStylesheet,
    image_by_bin_id: &'a BTreeMap<u16, EmbeddedImageAsset>,
    footnotes: FootnoteRegistry,
    toc: Vec<TocEntry>,
    page_list: Vec<PageListEntry>,
    warnings: Vec<String>,
    paragraph_count: usize,
    table_count: usize,
    equation_count: usize,
    word_count: usize,
    figure_seq: usize,
    heading_seq: usize,
    current_page: usize,
    xhtml_mode: bool,
    inline_data_uri_images: bool,
}

fn collect_embedded_images(
    bin_data: &[BinDataItem],
) -> (Vec<EmbeddedImageAsset>, BTreeMap<u16, EmbeddedImageAsset>) {
    let mut list = Vec::new();
    let mut by_id = BTreeMap::new();
    let mut hash_to_asset: BTreeMap<String, EmbeddedImageAsset> = BTreeMap::new();

    for item in bin_data {
        if item.data.is_empty() {
            continue;
        }
        let mime = detect_image_mime(&item.data, &item.ext);
        let ext = normalize_ext_for_mime(mime, &item.ext);
        let digest = sha256_hex(&sha256(&item.data));

        if let Some(existing) = hash_to_asset.get(&digest) {
            let mut alias = existing.clone();
            alias.bin_item_id = item.id;
            by_id.insert(item.id, alias);
            continue;
        }

        let seq = list.len() + 1;
        let asset = EmbeddedImageAsset {
            bin_item_id: item.id,
            manifest_id: format!("img-{seq:03}"),
            epub_href: format!("images/img-{seq:03}.{ext}"),
            media_type: mime.to_string(),
            bytes: item.data.clone(),
            is_cover: false,
        };
        hash_to_asset.insert(digest, asset.clone());
        by_id.insert(item.id, asset.clone());
        list.push(asset);
    }

    (list, by_id)
}

fn render_document_chapters(ctx: &mut RenderContext<'_>) -> Vec<ChapterDocument> {
    let mut chapters: Vec<ChapterDocument> = Vec::new();
    let pfx = sanitize_css_ident(&ctx.config.class_prefix, "hwp");

    for (sec_idx, sec) in ctx.doc.sections.iter().enumerate() {
        let ch_num = chapters.len() + 1;
        let filename = format!("text/chapter-{ch_num:03}.xhtml");
        let (vp_w, vp_h) = (
            sec.page_def.effective_width().to_px().round().max(320.0) as u32,
            sec.page_def.effective_height().to_px().round().max(320.0) as u32,
        );

        let mut chapter_body = String::with_capacity(4096);
        let mut chapter_has_mathml = false;
        let mut chapter_has_svg = false;
        let mut chapter_title = if sec_idx == 0 && !ctx.doc.summary.title.trim().is_empty() {
            ctx.doc.summary.title.clone()
        } else {
            format!("Section {}", sec_idx + 1)
        };
        let mut captured_chapter_title = false;

        let sec_role_attrs = DpubRole::DocChapter.format_attrs(ctx.xhtml_mode);
        let _ = writeln!(
            chapter_body,
            "<section id=\"section-{}\" class=\"{pfx}-sec-{sec_idx}\" {sec_role_attrs}>",
            sec_idx + 1
        );

        // Emit initial pagebreak marker for print correspondence
        let start_page = ctx.current_page;
        chapter_body.push_str(&render_pagebreak_marker(start_page, &pfx, ctx.xhtml_mode));
        chapter_body.push('\n');
        ctx.page_list.push(PageListEntry {
            page_number: start_page,
            label: start_page.to_string(),
            chapter_href: filename.clone(),
            anchor_id: format!("page-{start_page}"),
        });

        // Emit running header / footer hidden elements for CSS Paged Media
        emit_section_running_furniture(&mut chapter_body, sec, &pfx);

        // Track open list state (`Some((is_ordered, level))`)
        let mut open_list: Option<(bool, u8)> = None;
        let mut current_filename = filename;

        for (para_idx, para) in sec.paragraphs.iter().enumerate() {
            ctx.paragraph_count += 1;

            let ps = ctx.doc.doc_info.para_shape(para.para_shape_id);
            let plain = para.plain_text();
            let heading_lvl_peek =
                detect_heading_level(ctx.doc, para, &ps, sec_idx, para_idx, &plain);

            // Dynamic mid-section chapter split for HeadingLevel or PageBreak policies
            let split_on_heading = matches!(
                ctx.config.chapter_split,
                ChapterSplitPolicy::HeadingLevel(max_lvl)
                    if para_idx > 0
                        && heading_lvl_peek.is_some_and(|l| l <= max_lvl)
            );
            let split_on_page = matches!(ctx.config.chapter_split, ChapterSplitPolicy::PageBreak)
                && para.page_break
                && para_idx > 0;

            if (split_on_heading || split_on_page) && !chapter_body.is_empty() {
                close_open_list(&mut chapter_body, &mut open_list);
                chapter_body.push_str("</section>");
                let completed_num = chapters.len() + 1;
                chapters.push(ChapterDocument {
                    id: format!("chapter-{completed_num:03}"),
                    filename: current_filename,
                    title: chapter_title.clone(),
                    body_html: std::mem::take(&mut chapter_body),
                    has_mathml: chapter_has_mathml,
                    has_svg: chapter_has_svg,
                    viewport_width_px: vp_w,
                    viewport_height_px: vp_h,
                    section_index: sec_idx,
                });
                let next_num = chapters.len() + 1;
                current_filename = format!("text/chapter-{next_num:03}.xhtml");
                chapter_has_mathml = false;
                chapter_has_svg = false;
                captured_chapter_title = false;
                chapter_title = if !plain.trim().is_empty() {
                    plain.trim().to_string()
                } else {
                    format!("Chapter {next_num}")
                };
                let _ = writeln!(
                    chapter_body,
                    "<section id=\"section-{}-part-{next_num}\" class=\"{pfx}-sec-{sec_idx}\" {sec_role_attrs}>",
                    sec_idx + 1
                );
            }

            // Explicit paragraph page break
            if para.page_break && para_idx > 0 {
                close_open_list(&mut chapter_body, &mut open_list);
                ctx.current_page += 1;
                let pg = ctx.current_page;
                chapter_body.push_str(&render_pagebreak_marker(pg, &pfx, ctx.xhtml_mode));
                chapter_body.push('\n');
                ctx.page_list.push(PageListEntry {
                    page_number: pg,
                    label: pg.to_string(),
                    chapter_href: current_filename.clone(),
                    anchor_id: format!("page-{pg}"),
                });
            }

            let para_ext = ctx
                .lossless
                .and_then(|ll| ll.paragraph_exts.get(&(sec_idx, para_idx)));

            ctx.word_count += count_words(&plain);

            // Detect standalone block controls (Table, Equation, Chart, Shape, TextBox, Picture)
            if let Some(block_rendered) = try_render_standalone_block(
                ctx,
                para,
                &pfx,
                &mut chapter_has_mathml,
                &mut chapter_has_svg,
            ) {
                close_open_list(&mut chapter_body, &mut open_list);
                chapter_body.push_str(&block_rendered);
                continue;
            }

            // Detect heading level (explicit outline heading or prominent first title)
            let heading_lvl = heading_lvl_peek;

            if let Some(lvl) = heading_lvl {
                close_open_list(&mut chapter_body, &mut open_list);
                ctx.heading_seq += 1;
                let hid = format!("h-{}-{}", sec_idx + 1, ctx.heading_seq);
                let clean_title = plain.trim().to_string();
                if !clean_title.is_empty() {
                    if !captured_chapter_title {
                        chapter_title = clean_title.clone();
                        captured_chapter_title = true;
                    }
                    ctx.toc.push(TocEntry {
                        id: hid.clone(),
                        level: lvl,
                        title: clean_title,
                        chapter_href: Some(current_filename.clone()),
                        page_number: Some(ctx.current_page),
                    });
                }

                let cls_attr = build_paragraph_class_attr(ctx, para, &ps);
                let _ = write!(chapter_body, "  <h{lvl} id=\"{hid}\"{cls_attr}>");
                render_paragraph_inline_content(
                    &mut chapter_body,
                    ctx,
                    para,
                    para_ext,
                    &pfx,
                    &mut chapter_has_mathml,
                    &mut chapter_has_svg,
                );
                let _ = writeln!(chapter_body, "</h{lvl}>");
                continue;
            }

            // Lists (`HeadingKind::Number` / `HeadingKind::Bullet`)
            if matches!(ps.heading_kind, HeadingKind::Number | HeadingKind::Bullet) {
                let is_ordered = matches!(ps.heading_kind, HeadingKind::Number);
                let lvl = ps.heading_level.clamp(1, 6);
                match open_list {
                    Some((cur_ord, cur_lvl)) if cur_ord == is_ordered && cur_lvl == lvl => {}
                    _ => {
                        close_open_list(&mut chapter_body, &mut open_list);
                        let list_tag = if is_ordered { "ol" } else { "ul" };
                        let _ = writeln!(
                            chapter_body,
                            "  <{list_tag} class=\"{pfx}-list {pfx}-list-l{lvl}\">"
                        );
                        open_list = Some((is_ordered, lvl));
                    }
                }
                let cls_attr = build_paragraph_class_attr(ctx, para, &ps);
                let _ = write!(chapter_body, "    <li{cls_attr}>");
                render_paragraph_inline_content(
                    &mut chapter_body,
                    ctx,
                    para,
                    para_ext,
                    &pfx,
                    &mut chapter_has_mathml,
                    &mut chapter_has_svg,
                );
                chapter_body.push_str("</li>\n");
                continue;
            }

            // Regular paragraph
            close_open_list(&mut chapter_body, &mut open_list);
            let cls_attr = build_paragraph_class_attr(ctx, para, &ps);
            let _ = write!(chapter_body, "  <p{cls_attr}>");
            render_paragraph_inline_content(
                &mut chapter_body,
                ctx,
                para,
                para_ext,
                &pfx,
                &mut chapter_has_mathml,
                &mut chapter_has_svg,
            );
            chapter_body.push_str("</p>\n");
        }

        close_open_list(&mut chapter_body, &mut open_list);

        // In EPUB mode, append chapter footnotes inside the last chapter
        if ctx.xhtml_mode && sec_idx + 1 == ctx.doc.sections.len() && !ctx.footnotes.is_empty() {
            chapter_body.push_str(&ctx.footnotes.render_notes_section(&pfx, true));
        }

        chapter_body.push_str("</section>");

        let final_num = chapters.len() + 1;
        chapters.push(ChapterDocument {
            id: format!("chapter-{final_num:03}"),
            filename: current_filename,
            title: chapter_title,
            body_html: chapter_body,
            has_mathml: chapter_has_mathml,
            has_svg: chapter_has_svg,
            viewport_width_px: vp_w,
            viewport_height_px: vp_h,
            section_index: sec_idx,
        });

        ctx.current_page += 1;
    }

    // Merge all chapters into one when SingleChapter policy is explicitly requested
    if matches!(ctx.config.chapter_split, ChapterSplitPolicy::SingleChapter) && chapters.len() > 1 {
        let first_title = chapters[0].title.clone();
        let vp_w = chapters[0].viewport_width_px;
        let vp_h = chapters[0].viewport_height_px;
        let has_mathml = chapters.iter().any(|c| c.has_mathml);
        let has_svg = chapters.iter().any(|c| c.has_svg);
        let merged_body = chapters
            .iter()
            .map(|c| c.body_html.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for entry in &mut ctx.toc {
            entry.chapter_href = Some("text/chapter-001.xhtml".to_string());
        }
        for page in &mut ctx.page_list {
            page.chapter_href = "text/chapter-001.xhtml".to_string();
        }
        return vec![ChapterDocument {
            id: "chapter-001".to_string(),
            filename: "text/chapter-001.xhtml".to_string(),
            title: first_title,
            body_html: merged_body,
            has_mathml,
            has_svg,
            viewport_width_px: vp_w,
            viewport_height_px: vp_h,
            section_index: 0,
        }];
    }

    chapters
}

fn close_open_list(out: &mut String, open_list: &mut Option<(bool, u8)>) {
    if let Some((is_ordered, _)) = open_list.take() {
        let tag = if is_ordered { "ol" } else { "ul" };
        let _ = writeln!(out, "  </{tag}>");
    }
}

fn emit_section_running_furniture(out: &mut String, sec: &Section, pfx: &str) {
    for hdr in &sec.headers {
        let txt = hdr
            .paragraphs
            .iter()
            .map(Paragraph::plain_text)
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !txt.trim().is_empty() {
            let _ = writeln!(
                out,
                "  <header class=\"{pfx}-running-header\" aria-hidden=\"true\">{}</header>",
                escape_html(txt.trim())
            );
            break;
        }
    }
    for ftr in &sec.footers {
        let txt = ftr
            .paragraphs
            .iter()
            .map(Paragraph::plain_text)
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !txt.trim().is_empty() {
            let _ = writeln!(
                out,
                "  <footer class=\"{pfx}-running-footer\" aria-hidden=\"true\">{}</footer>",
                escape_html(txt.trim())
            );
            break;
        }
    }
}

fn detect_heading_level(
    doc: &Document,
    para: &Paragraph,
    ps: &crate::model::ParaShape,
    sec_idx: usize,
    para_idx: usize,
    plain: &str,
) -> Option<u8> {
    if plain.trim().is_empty() {
        return None;
    }
    if matches!(ps.heading_kind, HeadingKind::Outline) {
        return Some((ps.heading_level + 1).clamp(1, 6));
    }
    // Style name heuristic ("개요 1" / "Heading 1" / "제목")
    if let Some(st) = doc.doc_info.styles.iter().find(|s| s.id == para.style_id) {
        let en = st.english_name.to_ascii_lowercase();
        let ko = st.name.as_str();
        if en.starts_with("heading") || en.starts_with("outline") || ko.starts_with("개요") {
            let digit = en
                .chars()
                .chain(ko.chars())
                .find(|c| c.is_ascii_digit())
                .and_then(|c| c.to_digit(10))
                .map(|d| d as u8)
                .unwrap_or(1);
            return Some(digit.clamp(1, 6));
        }
        if en == "title" || ko == "제목" {
            return Some(1);
        }
    }
    // Prominent first-paragraph document title heuristic (bold and >= 15pt, short single line)
    if sec_idx == 0
        && para_idx == 0
        && plain.chars().count() <= 120
        && let Some(first_run) = para.runs.first()
    {
        let cs = doc.doc_info.char_shape(first_run.char_shape_id);
        if cs.bold && cs.base_size.to_pt() >= 15.0 {
            return Some(1);
        }
    }
    None
}

fn build_paragraph_class_attr(
    ctx: &RenderContext<'_>,
    para: &Paragraph,
    ps: &crate::model::ParaShape,
) -> String {
    let mut classes: Vec<&str> = Vec::new();
    if let Some(pcls) = ctx.css.para_class(para.para_shape_id) {
        classes.push(pcls);
    }
    if para.style_id != 0
        && let Some(scls) = ctx.css.style_class(para.style_id)
    {
        classes.push(scls);
    }
    if ps.border_fill_id != 0
        && let Some(bcls) = ctx.css.border_class(ps.border_fill_id)
    {
        classes.push(bcls);
    }
    if classes.is_empty() {
        String::new()
    } else {
        format!(" class=\"{}\"", escape_attr(&classes.join(" ")))
    }
}

fn try_render_standalone_block(
    ctx: &mut RenderContext<'_>,
    para: &Paragraph,
    pfx: &str,
    has_mathml: &mut bool,
    has_svg: &mut bool,
) -> Option<String> {
    if para.runs.len() != 1 || !para.runs[0].text.trim().is_empty() {
        return None;
    }
    let ctrl = para.runs[0].control.as_ref()?;
    match ctrl {
        InlineControl::Table(tbl) => {
            ctx.table_count += 1;
            let mut out = String::with_capacity(1024);
            render_table_control(&mut out, ctx, tbl, pfx, has_mathml, has_svg);
            Some(out)
        }
        InlineControl::Equation(eq) => {
            ctx.equation_count += 1;
            *has_mathml = true;
            let mathml = render_equation_control(eq, MathMlDisplay::Block, ctx);
            ctx.figure_seq += 1;
            let fig_id = format!("fig-eq-{}", ctx.figure_seq);
            Some(render_accessible_figure(&fig_id, &mathml, None, pfx))
        }
        InlineControl::Picture(pic) => {
            ctx.figure_seq += 1;
            let fig_id = format!("fig-pic-{}", ctx.figure_seq);
            let img_html = render_picture_control(pic, ctx);
            let cap = if pic.alt_text.trim().is_empty() {
                None
            } else {
                Some(pic.alt_text.as_str())
            };
            Some(render_accessible_figure(&fig_id, &img_html, cap, pfx))
        }
        InlineControl::Chart(chart) => {
            *has_svg = true;
            ctx.figure_seq += 1;
            let fig_id = format!("fig-chart-{}", ctx.figure_seq);
            let svg = render_chart_svg(chart);
            let cap = if chart.title.trim().is_empty() {
                None
            } else {
                Some(chart.title.as_str())
            };
            Some(render_accessible_figure(&fig_id, &svg, cap, pfx))
        }
        InlineControl::Shape(shape) => {
            *has_svg = true;
            ctx.figure_seq += 1;
            let fig_id = format!("fig-shape-{}", ctx.figure_seq);
            let svg = render_shape_svg(shape);
            Some(render_accessible_figure(&fig_id, &svg, None, pfx))
        }
        InlineControl::TextBox(tb) => {
            Some(render_textbox_control(ctx, tb, pfx, has_mathml, has_svg))
        }
        _ => None,
    }
}

fn render_paragraph_inline_content(
    out: &mut String,
    ctx: &mut RenderContext<'_>,
    para: &Paragraph,
    para_ext: Option<&ParagraphExt>,
    pfx: &str,
    has_mathml: &mut bool,
    has_svg: &mut bool,
) {
    let mut emitted_any = false;
    for run in &para.runs {
        if !run.text.is_empty() {
            emitted_any = true;
            let escaped = escape_html(&run.text);
            if run.char_shape_id != 0
                && let Some(ccls) = ctx.css.char_class(run.char_shape_id)
            {
                let _ = write!(
                    out,
                    "<span class=\"{}\">{escaped}</span>",
                    escape_attr(ccls)
                );
            } else {
                out.push_str(&escaped);
            }
        }
        if let Some(ctrl) = &run.control {
            emitted_any = true;
            match ctrl {
                InlineControl::Table(tbl) => {
                    ctx.table_count += 1;
                    render_table_control(out, ctx, tbl, pfx, has_mathml, has_svg);
                }
                InlineControl::Equation(eq) => {
                    ctx.equation_count += 1;
                    *has_mathml = true;
                    out.push_str(&render_equation_control(eq, MathMlDisplay::Inline, ctx));
                }
                InlineControl::Picture(pic) => {
                    out.push_str(&render_picture_control(pic, ctx));
                }
                InlineControl::Shape(shape) => {
                    *has_svg = true;
                    out.push_str(&render_shape_svg(shape));
                }
                InlineControl::TextBox(tb) => {
                    out.push_str(&render_textbox_control(ctx, tb, pfx, has_mathml, has_svg));
                }
                InlineControl::Field(field) => {
                    render_field_control(out, field, pfx);
                }
                InlineControl::Footnote(fn_obj) => {
                    let mut fn_body = String::new();
                    let mut fn_plain = String::new();
                    for (idx, fp) in fn_obj.paragraphs.iter().enumerate() {
                        if idx > 0 {
                            fn_body.push(' ');
                            fn_plain.push(' ');
                        }
                        let pt = fp.plain_text();
                        fn_plain.push_str(&pt);
                        render_paragraph_inline_content(
                            &mut fn_body,
                            ctx,
                            fp,
                            None,
                            pfx,
                            has_mathml,
                            has_svg,
                        );
                    }
                    let anchor = ctx.footnotes.register_and_render_ref(
                        fn_obj.number,
                        fn_obj.is_endnote,
                        fn_body,
                        fn_plain,
                        pfx,
                        ctx.xhtml_mode,
                    );
                    out.push_str(&anchor);
                }
                InlineControl::Chart(chart) => {
                    *has_svg = true;
                    out.push_str(&render_chart_svg(chart));
                }
                InlineControl::Emf(emf) => {
                    let _ = write!(
                        out,
                        "<span class=\"{pfx}-emf-placeholder\" role=\"img\" aria-label=\"Vector graphic BIN{}\">[Vector Graphic]</span>",
                        emf.bin_item_id
                    );
                }
                InlineControl::Tab => {
                    out.push_str("<span class=\"hwp-tab\" aria-hidden=\"true\">&#9;</span>");
                }
                InlineControl::LineBreak => {
                    if ctx.xhtml_mode {
                        out.push_str("<br/>");
                    } else {
                        out.push_str("<br>");
                    }
                }
                InlineControl::PageBreak => {
                    ctx.current_page += 1;
                    out.push_str(&render_pagebreak_marker(
                        ctx.current_page,
                        pfx,
                        ctx.xhtml_mode,
                    ));
                }
                InlineControl::ColumnBreak => {
                    let _ = write!(out, "<span class=\"{pfx}-u-break-col\"></span>");
                }
            }
        }
    }

    // Lossless rich inline controls (Dutmal <ruby>/<rt>, CharOverlap, Bookmark, Hyperlink, Memo)
    if let Some(ext) = para_ext {
        for rctrl in &ext.rich_controls {
            match rctrl {
                RichInlineControl::Ruby(ruby) => {
                    emitted_any = true;
                    out.push_str(&render_ruby_dutmal(ruby));
                }
                RichInlineControl::CharOverlap(ov) => {
                    emitted_any = true;
                    let _ = write!(
                        out,
                        "<span class=\"{pfx}-char-overlap\" aria-label=\"{}\">{}</span>",
                        escape_attr(&ov.chars),
                        escape_html(&ov.chars)
                    );
                }
                RichInlineControl::Bookmark(bm) => {
                    let bid = sanitize_css_ident(&bm.name, "bookmark");
                    let _ = write!(out, "<span id=\"bm-{bid}\"></span>");
                }
                RichInlineControl::Hyperlink(hl) => {
                    emitted_any = true;
                    if let Some(safe) = sanitize_uri(&hl.url) {
                        let label = if hl.text.is_empty() {
                            &hl.url
                        } else {
                            &hl.text
                        };
                        let _ = write!(
                            out,
                            "<a href=\"{}\" rel=\"noopener noreferrer\">{}</a>",
                            escape_attr(&safe),
                            escape_html(label)
                        );
                    } else {
                        out.push_str(&escape_html(&hl.text));
                    }
                }
                RichInlineControl::Memo(memo) => {
                    let memo_txt = memo
                        .paragraphs
                        .iter()
                        .map(Paragraph::plain_text)
                        .collect::<Vec<_>>()
                        .join(" ");
                    if !memo_txt.trim().is_empty() {
                        let _ = write!(
                            out,
                            "<aside class=\"{pfx}-memo\" role=\"note\" aria-label=\"Memo by {}\">{}</aside>",
                            escape_attr(&memo.author),
                            escape_html(memo_txt.trim())
                        );
                    }
                }
                _ => {}
            }
        }
    }

    if !emitted_any {
        out.push_str("&#160;");
    }
}

fn render_table_control(
    out: &mut String,
    ctx: &mut RenderContext<'_>,
    table: &Table,
    pfx: &str,
    has_mathml: &mut bool,
    has_svg: &mut bool,
) {
    let table_bf = if table.border_fill_id != 0 {
        ctx.css.border_class(table.border_fill_id).map(String::from)
    } else {
        None
    };

    let rich_caption = ctx
        .lossless
        .and_then(|ll| ll.rich_tables.get(&table.id))
        .and_then(|rt| rt.caption.as_ref())
        .map(|cap| {
            cap.paragraphs
                .iter()
                .map(Paragraph::plain_text)
                .collect::<Vec<_>>()
                .join(" ")
        });

    let opts = AccessibleTableRenderOptions {
        class_prefix: pfx,
        caption: rich_caption.as_deref(),
        use_grid_subgrid: ctx.config.include_grid_tables,
        enable_mobile_reflow: !ctx.xhtml_mode,
        table_border_class: table_bf.as_deref(),
    };

    // Clone border map lookup closure safely without borrowing ctx mutably twice
    let border_map = ctx.css.border_class_map.clone();
    render_accessible_table(
        out,
        table,
        &opts,
        |cell_out, cell: &TableCell| {
            for (p_idx, p) in cell.paragraphs.iter().enumerate() {
                if cell.paragraphs.len() > 1 {
                    let ps = ctx.doc.doc_info.para_shape(p.para_shape_id);
                    let cls_attr = build_paragraph_class_attr(ctx, p, &ps);
                    let _ = write!(cell_out, "<p{cls_attr}>");
                    render_paragraph_inline_content(
                        cell_out, ctx, p, None, pfx, has_mathml, has_svg,
                    );
                    cell_out.push_str("</p>");
                } else {
                    if p_idx > 0 {
                        cell_out.push(' ');
                    }
                    render_paragraph_inline_content(
                        cell_out, ctx, p, None, pfx, has_mathml, has_svg,
                    );
                }
            }
        },
        |bf_id| border_map.get(&bf_id).cloned(),
    );
}

fn render_equation_control(
    eq: &EquationObject,
    display: MathMlDisplay,
    ctx: &RenderContext<'_>,
) -> String {
    let opts = MathMlOptions {
        display,
        include_semantics_annotation: ctx.config.include_mathml_semantics,
        include_aria_label: true,
        include_xmlns: true,
        base_color: Some(eq.color),
        class_prefix: ctx.config.class_prefix.clone(),
        xhtml_compatible: ctx.xhtml_mode,
    };
    serialize_hancom_equation_to_mathml(&eq.script, &opts)
}

fn render_picture_control(pic: &PictureObject, ctx: &RenderContext<'_>) -> String {
    let alt = if pic.alt_text.trim().is_empty() {
        format!("Image {}", pic.bin_item_id)
    } else {
        pic.alt_text.clone()
    };
    let w_px = pic.width.to_px().round();
    let h_px = pic.height.to_px().round();
    let dim_attrs = if w_px > 0.0 && h_px > 0.0 {
        format!(" width=\"{}\" height=\"{}\"", w_px as u32, h_px as u32)
    } else {
        String::new()
    };
    let close = if ctx.xhtml_mode { "/>" } else { ">" };

    if let Some(asset) = ctx.image_by_bin_id.get(&pic.bin_item_id) {
        let src = if ctx.inline_data_uri_images {
            let b64 = BASE64.encode(&asset.bytes);
            format!("data:{};base64,{b64}", asset.media_type)
        } else {
            // Chapter files live inside OEBPS/text/, images inside OEBPS/images/
            format!("../{}", asset.epub_href)
        };
        format!(
            "<img src=\"{}\" alt=\"{}\"{dim_attrs}{close}",
            escape_attr(&src),
            escape_attr(&alt)
        )
    } else {
        format!(
            "<span class=\"hwp-img-missing\" role=\"img\" aria-label=\"{}\">[Missing image: {}]</span>",
            escape_attr(&alt),
            escape_html(&alt)
        )
    }
}

fn render_field_control(out: &mut String, field: &FieldControl, pfx: &str) {
    let display = if !field.text.is_empty() {
        field.text.as_str()
    } else if !field.instruction.is_empty() {
        field.instruction.as_str()
    } else {
        field.name.as_str()
    };

    match &field.kind {
        FieldKind::Hyperlink => {
            let raw_url = if !field.command.is_empty() {
                field.command.as_str()
            } else {
                field.name.as_str()
            };
            if let Some(safe_url) = sanitize_uri(raw_url) {
                let _ = write!(
                    out,
                    "<a class=\"{pfx}-link\" href=\"{}\" rel=\"noopener noreferrer\">{}</a>",
                    escape_attr(&safe_url),
                    escape_html(display)
                );
            } else {
                // Unsafe URI scheme (e.g. javascript:) downgraded to harmless <span>
                let _ = write!(
                    out,
                    "<span class=\"{pfx}-link-sanitized\">{}</span>",
                    escape_html(display)
                );
            }
        }
        FieldKind::Bookmark => {
            let bid = sanitize_css_ident(&field.name, "bm");
            let _ = write!(
                out,
                "<span id=\"bm-{bid}\" class=\"{pfx}-bookmark\">{}</span>",
                escape_html(display)
            );
        }
        FieldKind::Date => {
            let _ = write!(
                out,
                "<time class=\"{pfx}-field-date\">{}</time>",
                escape_html(display)
            );
        }
        _ => {
            let _ = write!(
                out,
                "<span class=\"{pfx}-field\" data-field-name=\"{}\">{}</span>",
                escape_attr(&field.name),
                escape_html(display)
            );
        }
    }
}

fn render_textbox_control(
    ctx: &mut RenderContext<'_>,
    tb: &TextBoxObject,
    pfx: &str,
    has_mathml: &mut bool,
    has_svg: &mut bool,
) -> String {
    let mut cls = format!("{pfx}-textbox");
    if tb.border_fill_id != 0
        && let Some(bcls) = ctx.css.border_class(tb.border_fill_id)
    {
        let _ = write!(cls, " {bcls}");
    }
    let mut out = String::with_capacity(256);
    let _ = writeln!(out, "<aside class=\"{}\" role=\"note\">", escape_attr(&cls));
    for p in &tb.paragraphs {
        out.push_str("  <p>");
        render_paragraph_inline_content(&mut out, ctx, p, None, pfx, has_mathml, has_svg);
        out.push_str("</p>\n");
    }
    out.push_str("</aside>\n");
    out
}

fn render_shape_svg(shape: &ShapeObject) -> String {
    let w = shape.width.to_px().max(24.0);
    let h = shape.height.to_px().max(16.0);
    let sw = shape.stroke_width.to_px().clamp(0.75, 12.0);
    let mut stroke = String::with_capacity(8);
    write_hex_color(&mut stroke, shape.stroke_color);
    let fill = if let Some(fc) = shape.fill_color {
        let mut s = String::with_capacity(8);
        write_hex_color(&mut s, fc);
        s
    } else {
        "none".to_string()
    };
    let label = shape
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let aria = if label.is_empty() {
        "Vector shape"
    } else {
        label.as_str()
    };

    let mut out = String::with_capacity(320);
    out.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 ");
    write_f2(&mut out, w);
    out.push(' ');
    write_f2(&mut out, h);
    let _ = write!(
        out,
        "\" width=\"{}\" height=\"{}\" role=\"img\" aria-label=\"{}\">",
        w.round() as u32,
        h.round() as u32,
        escape_attr(aria)
    );

    match shape.kind {
        ShapeKind::Rectangle => {
            let _ = write!(
                out,
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{}\"/>",
                sw / 2.0,
                sw / 2.0,
                (w - sw).max(1.0),
                (h - sw).max(1.0),
                sw
            );
        }
        ShapeKind::Ellipse | ShapeKind::Arc => {
            let _ = write!(
                out,
                "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{}\"/>",
                w / 2.0,
                h / 2.0,
                (w / 2.0 - sw).max(1.0),
                (h / 2.0 - sw).max(1.0),
                sw
            );
        }
        ShapeKind::Line => {
            let _ = write!(
                out,
                "<line x1=\"0\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{stroke}\" stroke-width=\"{}\"/>",
                h / 2.0,
                w,
                h / 2.0,
                sw
            );
        }
        ShapeKind::Polygon | ShapeKind::Curve => {
            let pts: String = if shape.points.is_empty() {
                format!("0,{h} {},0 {w},{h}", w / 2.0)
            } else {
                shape
                    .points
                    .iter()
                    .map(|(x, y)| format!("{:.1},{:.1}", x.to_px(), y.to_px()))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let _ = write!(
                out,
                "<polygon points=\"{pts}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{}\"/>",
                sw
            );
        }
    }

    if !label.is_empty() {
        let _ = write!(
            out,
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" dominant-baseline=\"central\" font-size=\"12\" fill=\"currentColor\">{}</text>",
            w / 2.0,
            h / 2.0,
            escape_xml(&label)
        );
    }
    out.push_str("</svg>");
    out
}

fn render_chart_svg(chart: &ChartObject) -> String {
    let w = chart.width.to_px().clamp(260.0, 960.0);
    let h = chart.height.to_px().clamp(160.0, 640.0);
    let title = if chart.title.trim().is_empty() {
        "Chart"
    } else {
        chart.title.trim()
    };
    let palette = [
        ColorRef::rgb(37, 99, 235),
        ColorRef::rgb(16, 185, 129),
        ColorRef::rgb(245, 158, 11),
        ColorRef::rgb(239, 68, 68),
        ColorRef::rgb(139, 92, 246),
    ];

    let max_val = chart
        .series
        .iter()
        .flat_map(|s| s.values.iter().copied())
        .fold(0.0_f64, |acc, v| acc.max(v.abs()))
        .max(1.0);

    let mut out = String::with_capacity(1024);
    let _ = write!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {} {}\" width=\"{}\" height=\"{}\" role=\"img\" aria-label=\"{}\">",
        w.round() as u32,
        h.round() as u32,
        w.round() as u32,
        h.round() as u32,
        escape_attr(title)
    );
    let _ = write!(out, "<title>{}</title>", escape_xml(title));
    let _ = write!(
        out,
        "<rect width=\"{}\" height=\"{}\" fill=\"var(--pub-surface, #ffffff)\" stroke=\"var(--pub-border, #cbd5e1)\" rx=\"6\"/>",
        w.round() as u32,
        h.round() as u32
    );

    let pad_l = 42.0;
    let pad_r = 20.0;
    let pad_t = 34.0;
    let pad_b = 34.0;
    let plot_w = (w - pad_l - pad_r).max(40.0);
    let plot_h = (h - pad_t - pad_b).max(40.0);

    let _ = write!(
        out,
        "<text x=\"{:.1}\" y=\"22\" text-anchor=\"middle\" font-size=\"13\" font-weight=\"700\" fill=\"currentColor\">{}</text>",
        w / 2.0,
        escape_xml(title)
    );

    match chart.kind {
        ChartKind::Column | ChartKind::Bar => {
            let n_cats = chart
                .categories
                .len()
                .max(chart.series.first().map(|s| s.values.len()).unwrap_or(1))
                .max(1);
            let n_ser = chart.series.len().max(1);
            let group_w = plot_w / (n_cats as f64);
            let bar_w = ((group_w * 0.72) / (n_ser as f64)).max(4.0);

            for (s_idx, ser) in chart.series.iter().enumerate() {
                let col = ser.color.unwrap_or(palette[s_idx % palette.len()]);
                let mut hex = String::with_capacity(8);
                write_hex_color(&mut hex, col);
                for (c_idx, &val) in ser.values.iter().enumerate() {
                    let frac = (val.max(0.0) / max_val).clamp(0.0, 1.0);
                    let bh = frac * plot_h;
                    let bx =
                        pad_l + (c_idx as f64) * group_w + group_w * 0.14 + (s_idx as f64) * bar_w;
                    let by = pad_t + plot_h - bh;
                    let _ = write!(
                        out,
                        "<rect x=\"{bx:.1}\" y=\"{by:.1}\" width=\"{:.1}\" height=\"{bh:.1}\" fill=\"{hex}\" rx=\"2\"/>",
                        (bar_w - 2.0).max(2.0)
                    );
                }
            }
            for (c_idx, cat) in chart.categories.iter().enumerate() {
                let cx = pad_l + (c_idx as f64 + 0.5) * group_w;
                let _ = write!(
                    out,
                    "<text x=\"{cx:.1}\" y=\"{:.1}\" text-anchor=\"middle\" font-size=\"10\" fill=\"currentColor\">{}</text>",
                    h - 12.0,
                    escape_xml(cat)
                );
            }
        }
        ChartKind::Line => {
            for (s_idx, ser) in chart.series.iter().enumerate() {
                let col = ser.color.unwrap_or(palette[s_idx % palette.len()]);
                let mut hex = String::with_capacity(8);
                write_hex_color(&mut hex, col);
                let n = ser.values.len().max(1);
                let mut pts = String::new();
                for (i, &val) in ser.values.iter().enumerate() {
                    let x = if n == 1 {
                        pad_l + plot_w / 2.0
                    } else {
                        pad_l + (i as f64 / (n - 1) as f64) * plot_w
                    };
                    let y = pad_t + plot_h * (1.0 - (val.max(0.0) / max_val).clamp(0.0, 1.0));
                    if i > 0 {
                        pts.push(' ');
                    }
                    let _ = write!(pts, "{x:.1},{y:.1}");
                }
                let _ = write!(
                    out,
                    "<polyline points=\"{pts}\" fill=\"none\" stroke=\"{hex}\" stroke-width=\"2.2\"/>"
                );
            }
        }
        ChartKind::Pie => {
            let cx = w / 2.0;
            let cy = pad_t + plot_h / 2.0;
            let r = (plot_w.min(plot_h) * 0.42).max(16.0);
            if let Some(ser) = chart.series.first() {
                let total: f64 = ser.values.iter().map(|v| v.max(0.0)).sum::<f64>().max(1e-9);
                let mut start_angle = -std::f64::consts::FRAC_PI_2;
                for (i, &val) in ser.values.iter().enumerate() {
                    let sweep = (val.max(0.0) / total) * std::f64::consts::TAU;
                    let end_angle = start_angle + sweep;
                    let x1 = cx + r * start_angle.cos();
                    let y1 = cy + r * start_angle.sin();
                    let x2 = cx + r * end_angle.cos();
                    let y2 = cy + r * end_angle.sin();
                    let large_arc = if sweep > std::f64::consts::PI { 1 } else { 0 };
                    let mut hex = String::with_capacity(8);
                    write_hex_color(&mut hex, palette[i % palette.len()]);
                    let _ = write!(
                        out,
                        "<path d=\"M{cx:.1},{cy:.1} L{x1:.1},{y1:.1} A{r:.1},{r:.1} 0 {large_arc},1 {x2:.1},{y2:.1} Z\" fill=\"{hex}\"/>"
                    );
                    start_angle = end_angle;
                }
            }
        }
    }

    out.push_str("</svg>");
    out
}

fn build_fixed_layout_body(
    doc: &Document,
    title: &str,
    lang: &str,
    chapters: &[ChapterDocument],
) -> String {
    let fixed_opts = FixedHtmlOptions {
        title: Some(title.to_string()),
        lang: lang.to_string(),
        include_toc_sidebar: false,
        include_text_overlay: true,
        text_as_paths_svg: false,
        embed_styles: false,
    };
    let fixed_full = render_document_to_fixed_html(doc, &fixed_opts);
    // Extract inner <main>...</main> from fixed HTML when available, else fall back to chapter frames
    if let Some(start) = fixed_full.find("<main")
        && let Some(end) = fixed_full.rfind("</main>")
    {
        let inner = &fixed_full[start..end + 7];
        return format!("<div class=\"hwp-fixed-stage\">{inner}</div>");
    }
    let mut out = String::new();
    for ch in chapters {
        out.push_str(&ch.body_html);
    }
    out
}

fn build_minimal_semantic_html(
    title: &str,
    author: &str,
    doc: &Document,
    config: &WebPublishConfig,
    css_text: &str,
    body_html: &str,
    toc: &[TocEntry],
) -> String {
    let pfx = sanitize_css_ident(&config.class_prefix, "hwp");
    let mut out = String::with_capacity(4096 + css_text.len() + body_html.len());
    out.push_str("<!DOCTYPE html>\n<html lang=\"");
    out.push_str(&escape_attr(&config.lang));
    out.push_str("\">\n<head>\n  <meta charset=\"UTF-8\">\n");
    out.push_str("  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n");
    let _ = writeln!(out, "  <title>{}</title>", escape_html(title));
    if !author.is_empty() {
        let _ = writeln!(
            out,
            "  <meta name=\"author\" content=\"{}\">",
            escape_attr(author)
        );
    }
    if !doc.summary.subject.trim().is_empty() {
        let _ = writeln!(
            out,
            "  <meta name=\"description\" content=\"{}\">",
            escape_attr(doc.summary.subject.trim())
        );
    }
    out.push_str("  <style>\n");
    out.push_str(css_text);
    out.push_str("\n  </style>\n</head>\n<body>\n");
    out.push_str(&render_skip_links(&pfx, !toc.is_empty()));
    let _ = writeln!(out, "<article class=\"{pfx}-article\" role=\"document\">");
    if !toc.is_empty() {
        out.push_str(&render_toc_nav(toc, &pfx, false, None));
    }
    out.push_str("<main id=\"main-content\" role=\"main\">\n");
    out.push_str(body_html);
    out.push_str("\n</main>\n</article>\n</body>\n</html>\n");
    out
}

fn count_words(s: &str) -> usize {
    s.split_whitespace().count()
}

// ============================================================================
// XSS-Hardened Escaping, URI Allowlisting & Media Detection Helpers
// ============================================================================

/// Escape text content for HTML5 (`&`, `<`, `>`, `"`, `'`).
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Escape an HTML5 / XHTML5 attribute value (`&`, `<`, `>`, `"`, `'`).
#[inline]
pub fn escape_attr(s: &str) -> String {
    escape_html(s)
}

/// Escape XML 1.0 text & attributes, stripping illegal XML control characters (`< 0x20` except `\t`, `\n`, `\r`).
pub fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(ch),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

/// Escape a string literal for safe inclusion inside CSS double-quoted `"..."` values.
pub fn escape_css_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\A "),
            '\r' => {}
            '<' => out.push_str("\\3c "),
            '>' => out.push_str("\\3e "),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

/// Write an XSS-hardened JSON string literal safe for inline `<script type="application/json">`.
///
/// Escapes `<`, `>`, `&`, U+2028, and U+2029 as `\uXXXX` so sequences like `</script>` or `<!--`
/// can never prematurely close the `<script>` element.
pub fn escape_script_json(out: &mut String, s: &str) {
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

/// Sanitize a CSS identifier / class prefix to lowercase ASCII `[a-z0-9-]`.
pub fn sanitize_css_ident(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch == ' ') && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        if out.is_empty() {
            fallback.to_string()
        } else {
            format!("{fallback}-{out}")
        }
    } else {
        out
    }
}

/// Sanitize an asset filename to prevent path traversal (`..`, `/`, `\`).
fn sanitize_asset_filename(raw: &str, fallback: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let mut out = String::with_capacity(base.len());
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('.');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Strict URI allowlister blocking `javascript:`, `vbscript:`, `data:text/html`, and control chars.
pub fn sanitize_uri(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Reject control characters or embedded newlines that could smuggle schemes
    if trimmed.chars().any(|c| (c as u32) < 0x20 || c == '\u{7F}') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let allowed_scheme = lower.starts_with('#')
        || lower.starts_with('/')
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:");
    if allowed_scheme
        && (is_safe_uri_str(trimmed) || lower.starts_with('#') || lower.starts_with('/'))
    {
        return Some(trimmed.to_string());
    }
    None
}

/// Detect canonical image MIME type by inspecting magic bytes first, then falling back to extension.
pub fn detect_image_mime(bytes: &[u8], ext_hint: &str) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return "image/png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    if bytes.starts_with(b"BM") {
        return "image/bmp";
    }
    if let Ok(head) = std::str::from_utf8(&bytes[..bytes.len().min(256)])
        && head.contains("<svg")
    {
        return "image/svg+xml";
    }
    match ext_hint
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        _ => "application/octet-stream",
    }
}

/// Map a detected MIME type back to a clean canonical file extension.
pub fn normalize_ext_for_mime(mime: &str, ext_hint: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/bmp" => "bmp",
        _ => match ext_hint
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "png" => "png",
            "jpg" | "jpeg" => "jpg",
            "gif" => "gif",
            "webp" => "webp",
            "svg" => "svg",
            "bmp" => "bmp",
            _ => "bin",
        },
    }
}

/// Detect canonical webfont MIME type from magic bytes or filename extension.
pub fn detect_font_mime(bytes: &[u8], filename: &str) -> &'static str {
    if bytes.starts_with(b"wOF2") {
        return "font/woff2";
    }
    if bytes.starts_with(b"wOFF") {
        return "font/woff";
    }
    if bytes.starts_with(b"OTTO") {
        return "font/otf";
    }
    if bytes.starts_with(&[0x00, 0x01, 0x00, 0x00]) || bytes.starts_with(b"true") {
        return "font/ttf";
    }
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".woff2") {
        "font/woff2"
    } else if lower.ends_with(".woff") {
        "font/woff"
    } else if lower.ends_with(".otf") {
        "font/otf"
    } else {
        "font/ttf"
    }
}
