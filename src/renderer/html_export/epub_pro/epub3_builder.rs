//! Complete EPUB 3.3 OCF ZIP Package Builder & Compliance Verifier.
//!
//! Produces 100% byte-deterministic, W3C EPUB 3.3 & OCF 3.3 compliant `.epub` ZIP archives
//! with zero `std::time` calls (100% `wasm32`-safe):
//! - Uncompressed `mimetype` (`application/epub+zip`) written as ZIP entry #0 at byte offset 0
//!   with `CompressionMethod::Stored` and fixed DOS epoch `1980-01-01 00:00:00`.
//! - `META-INF/container.xml` and `META-INF/com.apple.ibooks.display-options.xml`.
//! - `OEBPS/content.opf` with Dublin Core metadata, `rendition:layout` (`reflowable` or
//!   `pre-paginated`), `rendition:orientation`, `rendition:spread`, complete Schema.org +
//!   EPUB Accessibility 1.1 (`a11y`) metadata, accurate manifest `properties` (`nav`, `mathml`,
//!   `svg`, `cover-image`), and `<spine>` reading order.
//! - `OEBPS/nav.xhtml` containing hierarchical `epub:type="toc"` (`role="doc-toc"`),
//!   `epub:type="page-list"` (`role="doc-pagelist"`), and `epub:type="landmarks"`.
//! - Optional EPUB 2 `OEBPS/toc.ncx` compatibility navigation control file.
//! - Chapter XHTML5 files (`OEBPS/text/chapter-NNN.xhtml`), compiled CSS stylesheet
//!   (`OEBPS/styles/stylesheet.css`), embedded BinData images (`OEBPS/images/`), and
//!   embedded `@font-face` font binaries (`OEBPS/fonts/`).
//! - Built-in [`verify_epub3_ocf`] structural & XML compliance verifier.

use super::{
    ChapterDocument, EmbeddedFontAsset, EmbeddedImageAsset, EpubAccessibilityMeta, LandmarkEntry,
    PageListEntry, TocEntry, escape_attr, escape_xml,
};
use crate::error::{Hwp2xError, Result};
use crate::paint::{sha256, sha256_hex};
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

/// Canonical EPUB OCF MIME type (exact 20 ASCII bytes, no trailing newline).
pub const EPUB_MIMETYPE: &[u8] = b"application/epub+zip";

/// Deterministic fallback `dcterms:modified` timestamp (zero `std::time` for `wasm32` safety).
pub const DEFAULT_EPUB_MODIFIED_UTC: &str = "2025-01-01T00:00:00Z";

/// EPUB 3.3 `rendition:layout` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EpubLayoutMode {
    #[default]
    Reflowable,
    PrePaginated,
}

impl EpubLayoutMode {
    pub const fn as_opf_value(self) -> &'static str {
        match self {
            Self::Reflowable => "reflowable",
            Self::PrePaginated => "pre-paginated",
        }
    }
}

/// EPUB 3.3 `rendition:orientation` hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EpubOrientation {
    #[default]
    Auto,
    Portrait,
    Landscape,
}

impl EpubOrientation {
    pub const fn as_opf_value(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Portrait => "portrait",
            Self::Landscape => "landscape",
        }
    }
}

/// EPUB 3.3 `rendition:spread` hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EpubSpreadMode {
    #[default]
    Auto,
    None,
    Landscape,
    Both,
}

impl EpubSpreadMode {
    pub const fn as_opf_value(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::None => "none",
            Self::Landscape => "landscape",
            Self::Both => "both",
        }
    }
}

/// EPUB 3.3 `<spine page-progression-direction="...">`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EpubPageProgression {
    #[default]
    Ltr,
    Rtl,
    Default,
}

impl EpubPageProgression {
    pub const fn as_opf_value(self) -> &'static str {
        match self {
            Self::Ltr => "ltr",
            Self::Rtl => "rtl",
            Self::Default => "default",
        }
    }
}

/// Complete Dublin Core, Rendition, and Schema.org Accessibility metadata for `OEBPS/content.opf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpubMetadata {
    pub identifier: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub creators: Vec<String>,
    pub language: String,
    pub description: Option<String>,
    pub subjects: Vec<String>,
    pub publisher: String,
    pub rights: Option<String>,
    /// ISO-8601 UTC string (`YYYY-MM-DDThh:mm:ssZ`).
    pub modified_utc: String,
    pub layout: EpubLayoutMode,
    pub orientation: EpubOrientation,
    pub spread: EpubSpreadMode,
    pub page_progression: EpubPageProgression,
    pub accessibility: EpubAccessibilityMeta,
    /// Emit legacy EPUB 2 `OEBPS/toc.ncx` alongside EPUB 3 `OEBPS/nav.xhtml`.
    pub include_legacy_ncx: bool,
    /// Generate an inline SVG cover page when no cover image is supplied.
    pub include_generated_cover: bool,
}

impl Default for EpubMetadata {
    fn default() -> Self {
        Self {
            identifier: String::new(),
            title: "Untitled Document".to_string(),
            subtitle: None,
            creators: Vec::new(),
            language: "ko".to_string(),
            description: None,
            subjects: Vec::new(),
            publisher: "hwp2x WebPublisherPro".to_string(),
            rights: None,
            modified_utc: DEFAULT_EPUB_MODIFIED_UTC.to_string(),
            layout: EpubLayoutMode::Reflowable,
            orientation: EpubOrientation::Auto,
            spread: EpubSpreadMode::Auto,
            page_progression: EpubPageProgression::Ltr,
            accessibility: EpubAccessibilityMeta::default(),
            include_legacy_ncx: true,
            include_generated_cover: false,
        }
    }
}

/// Manifest entry in `OEBPS/content.opf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpubManifestItem {
    pub id: String,
    /// Path relative to `OEBPS/` (e.g., `text/chapter-001.xhtml`, `images/img-001.png`).
    pub href: String,
    pub media_type: String,
    /// Space-separated EPUB 3.3 manifest properties (`nav`, `mathml`, `svg`, `cover-image`, `scripted`).
    pub properties: Vec<String>,
}

/// Spine reading-order entry in `OEBPS/content.opf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpubSpineItem {
    pub idref: String,
    pub linear: bool,
    pub properties: Vec<String>,
}

/// Summary report returned alongside compiled EPUB bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpubBuildReport {
    pub identifier: String,
    pub total_zip_bytes: usize,
    pub entry_paths: Vec<String>,
    pub manifest_count: usize,
    pub spine_count: usize,
    pub chapter_count: usize,
    pub image_count: usize,
    pub font_count: usize,
    pub has_mathml: bool,
    pub has_svg: bool,
    pub layout: String,
}

/// EPUB 3.3 OCF ZIP package builder.
#[derive(Debug, Clone)]
pub struct Epub3Builder {
    metadata: EpubMetadata,
    stylesheet_css: String,
    chapters: Vec<ChapterDocument>,
    toc_entries: Vec<TocEntry>,
    page_list: Vec<PageListEntry>,
    landmarks: Vec<LandmarkEntry>,
    images: Vec<EmbeddedImageAsset>,
    fonts: Vec<EmbeddedFontAsset>,
}

impl Epub3Builder {
    pub fn new(metadata: EpubMetadata) -> Self {
        Self {
            metadata,
            stylesheet_css: String::new(),
            chapters: Vec::new(),
            toc_entries: Vec::new(),
            page_list: Vec::new(),
            landmarks: Vec::new(),
            images: Vec::new(),
            fonts: Vec::new(),
        }
    }

    pub fn set_stylesheet(&mut self, css: impl Into<String>) -> &mut Self {
        self.stylesheet_css = css.into();
        self
    }

    pub fn add_chapter(&mut self, chapter: ChapterDocument) -> &mut Self {
        self.chapters.push(chapter);
        self
    }

    pub fn add_chapters(&mut self, chapters: Vec<ChapterDocument>) -> &mut Self {
        self.chapters.extend(chapters);
        self
    }

    pub fn set_toc(&mut self, toc: Vec<TocEntry>) -> &mut Self {
        self.toc_entries = toc;
        self
    }

    pub fn set_page_list(&mut self, pages: Vec<PageListEntry>) -> &mut Self {
        self.page_list = pages;
        self
    }

    pub fn set_landmarks(&mut self, landmarks: Vec<LandmarkEntry>) -> &mut Self {
        self.landmarks = landmarks;
        self
    }

    pub fn add_images(&mut self, images: Vec<EmbeddedImageAsset>) -> &mut Self {
        self.images.extend(images);
        self
    }

    pub fn add_fonts(&mut self, fonts: Vec<EmbeddedFontAsset>) -> &mut Self {
        self.fonts.extend(fonts);
        self
    }

    /// Package all chapters, styles, images, fonts, `container.xml`, `content.opf`, and
    /// `nav.xhtml` into a byte-deterministic, OCF-compliant EPUB 3.3 ZIP buffer.
    pub fn build(&self) -> Result<(Vec<u8>, EpubBuildReport)> {
        let mut meta = self.metadata.clone();
        if meta.title.trim().is_empty() {
            meta.title = "Untitled Document".to_string();
        }
        if meta.language.trim().is_empty() {
            meta.language = "ko".to_string();
        }
        if meta.identifier.trim().is_empty() {
            meta.identifier = derive_deterministic_urn(&meta, &self.chapters);
        }
        if meta.modified_utc.trim().is_empty() {
            meta.modified_utc = DEFAULT_EPUB_MODIFIED_UTC.to_string();
        }

        let has_mathml = self.chapters.iter().any(|c| c.has_mathml);
        let has_svg = self.chapters.iter().any(|c| c.has_svg);
        let has_images = !self.images.is_empty();
        let has_page_list = !self.page_list.is_empty();

        // Enrich accessibility features dynamically based on actual content present
        if has_mathml
            && !meta
                .accessibility
                .accessibility_features
                .iter()
                .any(|f| f == "MathML")
        {
            meta.accessibility
                .accessibility_features
                .push("MathML".to_string());
        }
        if has_page_list
            && !meta
                .accessibility
                .accessibility_features
                .iter()
                .any(|f| f == "pageNavigation")
        {
            meta.accessibility
                .accessibility_features
                .push("pageNavigation".to_string());
        }
        if (has_images || has_svg)
            && !meta
                .accessibility
                .access_modes
                .iter()
                .any(|m| m == "visual")
        {
            meta.accessibility.access_modes.push("visual".to_string());
        }

        // Build manifest & spine deterministically
        let mut manifest: Vec<EpubManifestItem> = Vec::new();
        let mut spine: Vec<EpubSpineItem> = Vec::new();
        let mut used_ids: BTreeSet<String> = BTreeSet::new();

        // Navigation document
        manifest.push(EpubManifestItem {
            id: "nav".to_string(),
            href: "nav.xhtml".to_string(),
            media_type: "application/xhtml+xml".to_string(),
            properties: vec!["nav".to_string()],
        });
        used_ids.insert("nav".to_string());

        // Optional legacy NCX
        if meta.include_legacy_ncx {
            manifest.push(EpubManifestItem {
                id: "ncx".to_string(),
                href: "toc.ncx".to_string(),
                media_type: "application/x-dtbncx+xml".to_string(),
                properties: Vec::new(),
            });
            used_ids.insert("ncx".to_string());
        }

        // Main stylesheet
        manifest.push(EpubManifestItem {
            id: "style-main".to_string(),
            href: "styles/stylesheet.css".to_string(),
            media_type: "text/css".to_string(),
            properties: Vec::new(),
        });
        used_ids.insert("style-main".to_string());

        // Optional generated SVG cover page
        let mut cover_xhtml: Option<String> = None;
        if meta.include_generated_cover {
            manifest.push(EpubManifestItem {
                id: "cover-page".to_string(),
                href: "text/cover.xhtml".to_string(),
                media_type: "application/xhtml+xml".to_string(),
                properties: vec!["svg".to_string()],
            });
            used_ids.insert("cover-page".to_string());
            spine.push(EpubSpineItem {
                idref: "cover-page".to_string(),
                linear: true,
                properties: if matches!(meta.layout, EpubLayoutMode::PrePaginated) {
                    vec!["page-spread-right".to_string()]
                } else {
                    Vec::new()
                },
            });
            cover_xhtml = Some(render_cover_xhtml(&meta));
        }

        // Chapters (ensure at least 1 chapter so OPF spine is always valid)
        let fallback_chapters: Vec<ChapterDocument>;
        let chapters_ref: &[ChapterDocument] = if self.chapters.is_empty() {
            fallback_chapters = vec![ChapterDocument {
                id: "chapter-001".to_string(),
                filename: "text/chapter-001.xhtml".to_string(),
                title: meta.title.clone(),
                body_html: "<p></p>".to_string(),
                has_mathml: false,
                has_svg: false,
                viewport_width_px: 794,
                viewport_height_px: 1123,
                section_index: 0,
            }];
            &fallback_chapters
        } else {
            &self.chapters
        };

        for (idx, ch) in chapters_ref.iter().enumerate() {
            let item_id = ensure_unique_xml_id(&ch.id, &mut used_ids, idx + 1);
            let mut props = Vec::new();
            if ch.has_mathml {
                props.push("mathml".to_string());
            }
            if ch.has_svg {
                props.push("svg".to_string());
            }
            manifest.push(EpubManifestItem {
                id: item_id.clone(),
                href: ch.filename.clone(),
                media_type: "application/xhtml+xml".to_string(),
                properties: props,
            });

            let mut spine_props = Vec::new();
            if matches!(meta.layout, EpubLayoutMode::PrePaginated) {
                let spread_prop = if idx.is_multiple_of(2) {
                    "page-spread-right"
                } else {
                    "page-spread-left"
                };
                spine_props.push(spread_prop.to_string());
            }
            spine.push(EpubSpineItem {
                idref: item_id,
                linear: true,
                properties: spine_props,
            });
        }

        // Embedded images
        for (idx, img) in self.images.iter().enumerate() {
            let item_id = ensure_unique_xml_id(&img.manifest_id, &mut used_ids, idx + 1);
            let mut props = Vec::new();
            if img.is_cover {
                props.push("cover-image".to_string());
            }
            manifest.push(EpubManifestItem {
                id: item_id,
                href: img.epub_href.clone(),
                media_type: img.media_type.clone(),
                properties: props,
            });
        }

        // Embedded fonts
        for (idx, font) in self.fonts.iter().enumerate() {
            let item_id = ensure_unique_xml_id(&font.manifest_id, &mut used_ids, idx + 1);
            manifest.push(EpubManifestItem {
                id: item_id,
                href: font.epub_href.clone(),
                media_type: font.media_type.clone(),
                properties: Vec::new(),
            });
        }

        // Prepare effective landmarks
        let effective_landmarks = if self.landmarks.is_empty() {
            build_default_landmarks(chapters_ref, meta.include_generated_cover)
        } else {
            self.landmarks.clone()
        };

        // Prepare effective TOC (fall back to chapter list if no explicit heading TOC)
        let effective_toc: Vec<TocEntry> = if self.toc_entries.is_empty() {
            chapters_ref
                .iter()
                .enumerate()
                .map(|(i, c)| TocEntry {
                    id: format!("sec-{}", i + 1),
                    level: 1,
                    title: c.title.clone(),
                    chapter_href: Some(c.filename.clone()),
                    page_number: Some(i + 1),
                })
                .collect()
        } else {
            self.toc_entries.clone()
        };

        // Serialize XML/XHTML documents
        let container_xml = render_container_xml();
        let ibooks_xml = render_ibooks_display_options(&meta);
        let content_opf = render_content_opf(&meta, &manifest, &spine);
        let nav_xhtml =
            render_nav_xhtml(&meta, &effective_toc, &self.page_list, &effective_landmarks);
        let toc_ncx = if meta.include_legacy_ncx {
            Some(render_toc_ncx(&meta, &effective_toc))
        } else {
            None
        };

        // Assemble deterministic OCF ZIP archive
        let cursor = Cursor::new(Vec::with_capacity(16_384));
        let mut zip = ZipWriter::new(cursor);

        let stored_opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .last_modified_time(fixed_zip_time());
        let deflated_opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(fixed_zip_time());

        let mut entry_paths: Vec<String> = Vec::new();
        let mut written: BTreeSet<String> = BTreeSet::new();

        // 1. mimetype MUST be the very first entry at byte offset 0, uncompressed (OCF 3.3 §3.3).
        zip.start_file("mimetype", stored_opts)?;
        zip.write_all(EPUB_MIMETYPE)?;
        entry_paths.push("mimetype".to_string());
        written.insert("mimetype".to_string());

        // 2. META-INF/container.xml & iBooks display options
        write_zip_entry(
            &mut zip,
            "META-INF/container.xml",
            container_xml.as_bytes(),
            deflated_opts,
            &mut entry_paths,
            &mut written,
        )?;
        write_zip_entry(
            &mut zip,
            "META-INF/com.apple.ibooks.display-options.xml",
            ibooks_xml.as_bytes(),
            deflated_opts,
            &mut entry_paths,
            &mut written,
        )?;

        // 3. OEBPS/content.opf, OEBPS/nav.xhtml, optional OEBPS/toc.ncx
        write_zip_entry(
            &mut zip,
            "OEBPS/content.opf",
            content_opf.as_bytes(),
            deflated_opts,
            &mut entry_paths,
            &mut written,
        )?;
        write_zip_entry(
            &mut zip,
            "OEBPS/nav.xhtml",
            nav_xhtml.as_bytes(),
            deflated_opts,
            &mut entry_paths,
            &mut written,
        )?;
        if let Some(ncx) = &toc_ncx {
            write_zip_entry(
                &mut zip,
                "OEBPS/toc.ncx",
                ncx.as_bytes(),
                deflated_opts,
                &mut entry_paths,
                &mut written,
            )?;
        }

        // 4. Stylesheet
        write_zip_entry(
            &mut zip,
            "OEBPS/styles/stylesheet.css",
            self.stylesheet_css.as_bytes(),
            deflated_opts,
            &mut entry_paths,
            &mut written,
        )?;

        // 5. Optional cover page
        if let Some(cover) = &cover_xhtml {
            write_zip_entry(
                &mut zip,
                "OEBPS/text/cover.xhtml",
                cover.as_bytes(),
                deflated_opts,
                &mut entry_paths,
                &mut written,
            )?;
        }

        // 6. Chapter XHTML5 files
        for ch in chapters_ref {
            let full_path = format!("OEBPS/{}", ch.filename);
            let xhtml = render_chapter_xhtml(&meta, ch);
            write_zip_entry(
                &mut zip,
                &full_path,
                xhtml.as_bytes(),
                deflated_opts,
                &mut entry_paths,
                &mut written,
            )?;
        }

        // 7. Embedded BinData images (stored uncompressed for already-compressed JPEG/PNG/WebP or deflated for SVG/BMP)
        for img in &self.images {
            let full_path = format!("OEBPS/{}", img.epub_href);
            let opts = if img.media_type == "image/svg+xml" || img.media_type == "image/bmp" {
                deflated_opts
            } else {
                stored_opts
            };
            write_zip_entry(
                &mut zip,
                &full_path,
                &img.bytes,
                opts,
                &mut entry_paths,
                &mut written,
            )?;
        }

        // 8. Embedded @font-face font binaries
        for font in &self.fonts {
            let full_path = format!("OEBPS/{}", font.epub_href);
            let opts = if font.media_type == "font/woff2" || font.media_type == "font/woff" {
                stored_opts
            } else {
                deflated_opts
            };
            write_zip_entry(
                &mut zip,
                &full_path,
                &font.bytes,
                opts,
                &mut entry_paths,
                &mut written,
            )?;
        }

        let finished = zip.finish()?;
        let bytes = finished.into_inner();

        let report = EpubBuildReport {
            identifier: meta.identifier,
            total_zip_bytes: bytes.len(),
            entry_paths,
            manifest_count: manifest.len(),
            spine_count: spine.len(),
            chapter_count: chapters_ref.len(),
            image_count: self.images.len(),
            font_count: self.fonts.len(),
            has_mathml,
            has_svg,
            layout: meta.layout.as_opf_value().to_string(),
        };

        Ok((bytes, report))
    }
}

fn fixed_zip_time() -> DateTime {
    DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap_or_default()
}

fn write_zip_entry(
    zip: &mut ZipWriter<Cursor<Vec<u8>>>,
    path: &str,
    data: &[u8],
    opts: SimpleFileOptions,
    entry_paths: &mut Vec<String>,
    written: &mut BTreeSet<String>,
) -> Result<()> {
    if !written.insert(path.to_string()) {
        return Ok(());
    }
    zip.start_file(path, opts)?;
    zip.write_all(data)?;
    entry_paths.push(path.to_string());
    Ok(())
}

fn ensure_unique_xml_id(raw: &str, used: &mut BTreeSet<String>, fallback_idx: usize) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for (i, ch) in raw.chars().enumerate() {
        if i == 0 {
            if ch.is_ascii_alphabetic() || ch == '_' {
                cleaned.push(ch);
            } else {
                cleaned.push('i');
                if ch.is_ascii_alphanumeric() {
                    cleaned.push(ch);
                }
            }
        } else if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            cleaned.push(ch);
        } else {
            cleaned.push('-');
        }
    }
    if cleaned.is_empty() {
        cleaned = format!("item-{fallback_idx}");
    }
    if used.insert(cleaned.clone()) {
        return cleaned;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{cleaned}-{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

/// Derive a deterministic `urn:uuid:...` identifier from document metadata & chapter contents
/// without touching `std::time` or random OS entropy (100% deterministic & `wasm32`-safe).
pub fn derive_deterministic_urn(meta: &EpubMetadata, chapters: &[ChapterDocument]) -> String {
    let mut seed = String::with_capacity(256);
    seed.push_str(&meta.title);
    seed.push('|');
    seed.push_str(&meta.language);
    seed.push('|');
    for c in &meta.creators {
        seed.push_str(c);
        seed.push(',');
    }
    seed.push('|');
    let _ = write!(seed, "{}", chapters.len());
    if let Some(first) = chapters.first() {
        seed.push('|');
        let snippet_len = first.body_html.len().min(256);
        // Ensure valid UTF-8 boundary
        let mut end = snippet_len;
        while end > 0 && !first.body_html.is_char_boundary(end) {
            end -= 1;
        }
        seed.push_str(&first.body_html[..end]);
    }
    let hex = sha256_hex(&sha256(seed.as_bytes()));
    // Format first 32 hex chars as RFC 4122 UUID v5-shaped string
    format!(
        "urn:uuid:{}-{}-5{}-a{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}

fn render_container_xml() -> String {
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
     <container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\">\n\
       <rootfiles>\n\
         <rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/>\n\
       </rootfiles>\n\
     </container>\n"
        .to_string()
}

fn render_ibooks_display_options(meta: &EpubMetadata) -> String {
    let fixed = if matches!(meta.layout, EpubLayoutMode::PrePaginated) {
        "true"
    } else {
        "false"
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <display_options>\n\
           <platform name=\"*\">\n\
             <option name=\"specified-fonts\">true</option>\n\
             <option name=\"fixed-layout\">{fixed}</option>\n\
           </platform>\n\
         </display_options>\n"
    )
}

fn render_content_opf(
    meta: &EpubMetadata,
    manifest: &[EpubManifestItem],
    spine: &[EpubSpineItem],
) -> String {
    let mut out = String::with_capacity(4096);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = writeln!(
        out,
        "<package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"pub-id\" xml:lang=\"{}\" prefix=\"rendition: http://www.idpf.org/vocab/rendition/# schema: http://schema.org/ a11y: http://www.idpf.org/epub/vocab/package/a11y/#\">",
        escape_attr(&meta.language)
    );

    // <metadata>
    out.push_str("  <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\">\n");
    let _ = writeln!(
        out,
        "    <dc:identifier id=\"pub-id\">{}</dc:identifier>",
        escape_xml(&meta.identifier)
    );
    let _ = writeln!(
        out,
        "    <dc:title id=\"title-main\">{}</dc:title>",
        escape_xml(&meta.title)
    );
    if let Some(sub) = &meta.subtitle
        && !sub.trim().is_empty()
    {
        let _ = writeln!(
            out,
            "    <dc:title id=\"title-sub\">{}</dc:title>",
            escape_xml(sub.trim())
        );
        out.push_str("    <meta refines=\"#title-sub\" property=\"title-type\">subtitle</meta>\n");
    }
    let _ = writeln!(
        out,
        "    <dc:language>{}</dc:language>",
        escape_xml(&meta.language)
    );
    for (idx, creator) in meta.creators.iter().enumerate() {
        if creator.trim().is_empty() {
            continue;
        }
        let _ = writeln!(
            out,
            "    <dc:creator id=\"creator-{idx}\">{}</dc:creator>",
            escape_xml(creator.trim())
        );
        let _ = writeln!(
            out,
            "    <meta refines=\"#creator-{idx}\" property=\"role\" scheme=\"marc:relators\">aut</meta>"
        );
    }
    if let Some(desc) = &meta.description
        && !desc.trim().is_empty()
    {
        let _ = writeln!(
            out,
            "    <dc:description>{}</dc:description>",
            escape_xml(desc.trim())
        );
    }
    for subject in &meta.subjects {
        if !subject.trim().is_empty() {
            let _ = writeln!(
                out,
                "    <dc:subject>{}</dc:subject>",
                escape_xml(subject.trim())
            );
        }
    }
    if !meta.publisher.trim().is_empty() {
        let _ = writeln!(
            out,
            "    <dc:publisher>{}</dc:publisher>",
            escape_xml(meta.publisher.trim())
        );
    }
    if let Some(rights) = &meta.rights
        && !rights.trim().is_empty()
    {
        let _ = writeln!(
            out,
            "    <dc:rights>{}</dc:rights>",
            escape_xml(rights.trim())
        );
    }
    let _ = writeln!(
        out,
        "    <meta property=\"dcterms:modified\">{}</meta>",
        escape_xml(&meta.modified_utc)
    );

    // EPUB 3.3 Rendition properties
    let _ = writeln!(
        out,
        "    <meta property=\"rendition:layout\">{}</meta>",
        meta.layout.as_opf_value()
    );
    let _ = writeln!(
        out,
        "    <meta property=\"rendition:orientation\">{}</meta>",
        meta.orientation.as_opf_value()
    );
    let _ = writeln!(
        out,
        "    <meta property=\"rendition:spread\">{}</meta>",
        meta.spread.as_opf_value()
    );

    // Schema.org & EPUB Accessibility 1.1 metadata
    let a11y = &meta.accessibility;
    for mode in &a11y.access_modes {
        let _ = writeln!(
            out,
            "    <meta property=\"schema:accessMode\">{}</meta>",
            escape_xml(mode)
        );
    }
    for suff in &a11y.access_modes_sufficient {
        let _ = writeln!(
            out,
            "    <meta property=\"schema:accessModeSufficient\">{}</meta>",
            escape_xml(suff)
        );
    }
    for feat in &a11y.accessibility_features {
        let _ = writeln!(
            out,
            "    <meta property=\"schema:accessibilityFeature\">{}</meta>",
            escape_xml(feat)
        );
    }
    for haz in &a11y.accessibility_hazards {
        let _ = writeln!(
            out,
            "    <meta property=\"schema:accessibilityHazard\">{}</meta>",
            escape_xml(haz)
        );
    }
    if !a11y.accessibility_summary.trim().is_empty() {
        let _ = writeln!(
            out,
            "    <meta property=\"schema:accessibilitySummary\">{}</meta>",
            escape_xml(&a11y.accessibility_summary)
        );
    }
    if let Some(conforms) = &a11y.conforms_to
        && !conforms.trim().is_empty()
    {
        let _ = writeln!(
            out,
            "    <link rel=\"dcterms:conformsTo\" href=\"{}\"/>",
            escape_attr(conforms.trim())
        );
    }
    if let Some(cert) = &a11y.certified_by
        && !cert.trim().is_empty()
    {
        let _ = writeln!(
            out,
            "    <meta property=\"a11y:certifiedBy\">{}</meta>",
            escape_xml(cert.trim())
        );
    }

    out.push_str("  </metadata>\n");

    // <manifest>
    out.push_str("  <manifest>\n");
    for item in manifest {
        let _ = write!(
            out,
            "    <item id=\"{}\" href=\"{}\" media-type=\"{}\"",
            escape_attr(&item.id),
            escape_attr(&item.href),
            escape_attr(&item.media_type)
        );
        if !item.properties.is_empty() {
            let props = item.properties.join(" ");
            let _ = write!(out, " properties=\"{}\"", escape_attr(&props));
        }
        out.push_str("/>\n");
    }
    out.push_str("  </manifest>\n");

    // <spine>
    let toc_attr = if meta.include_legacy_ncx {
        " toc=\"ncx\""
    } else {
        ""
    };
    let _ = writeln!(
        out,
        "  <spine{toc_attr} page-progression-direction=\"{}\">",
        meta.page_progression.as_opf_value()
    );
    for itemref in spine {
        let _ = write!(
            out,
            "    <itemref idref=\"{}\" linear=\"{}\"",
            escape_attr(&itemref.idref),
            if itemref.linear { "yes" } else { "no" }
        );
        if !itemref.properties.is_empty() {
            let props = itemref.properties.join(" ");
            let _ = write!(out, " properties=\"{}\"", escape_attr(&props));
        }
        out.push_str("/>\n");
    }
    out.push_str("  </spine>\n");
    out.push_str("</package>\n");
    out
}

fn render_nav_xhtml(
    meta: &EpubMetadata,
    toc: &[TocEntry],
    page_list: &[PageListEntry],
    landmarks: &[LandmarkEntry],
) -> String {
    let mut out = String::with_capacity(2048);
    let lang = escape_attr(&meta.language);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<!DOCTYPE html>\n");
    let _ = writeln!(
        out,
        "<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{lang}\" lang=\"{lang}\">"
    );
    out.push_str("<head>\n  <meta charset=\"UTF-8\"/>\n");
    let _ = writeln!(
        out,
        "  <title>{} — Navigation</title>",
        escape_xml(&meta.title)
    );
    out.push_str("  <link rel=\"stylesheet\" type=\"text/css\" href=\"styles/stylesheet.css\"/>\n");
    out.push_str("</head>\n<body>\n");

    // 1. Hierarchical TOC (<nav epub:type="toc" role="doc-toc">)
    out.push_str(
        "  <nav epub:type=\"toc\" id=\"toc\" role=\"doc-toc\" aria-label=\"Table of Contents\">\n",
    );
    out.push_str("    <h1>Table of Contents</h1>\n");
    emit_nested_toc_ol(&mut out, toc);
    out.push_str("  </nav>\n");

    // 2. Print correspondence page-list (<nav epub:type="page-list" role="doc-pagelist">)
    out.push_str("  <nav epub:type=\"page-list\" id=\"page-list\" role=\"doc-pagelist\" aria-label=\"Page List\" hidden=\"hidden\">\n");
    out.push_str("    <h2>Pages</h2>\n    <ol>\n");
    if page_list.is_empty() {
        // Ensure page-list always has at least page 1 referencing the first TOC target
        let first_href = toc
            .first()
            .and_then(|t| t.chapter_href.as_deref())
            .unwrap_or("text/chapter-001.xhtml");
        let _ = writeln!(
            out,
            "      <li><a href=\"{}#page-1\">1</a></li>",
            escape_attr(first_href)
        );
    } else {
        for p in page_list {
            let _ = writeln!(
                out,
                "      <li><a href=\"{}#{}\">{}</a></li>",
                escape_attr(&p.chapter_href),
                escape_attr(&p.anchor_id),
                escape_xml(&p.label)
            );
        }
    }
    out.push_str("    </ol>\n  </nav>\n");

    // 3. Structural landmarks (<nav epub:type="landmarks">)
    out.push_str("  <nav epub:type=\"landmarks\" id=\"landmarks\" aria-label=\"Landmarks\" hidden=\"hidden\">\n");
    out.push_str("    <h2>Landmarks</h2>\n    <ol>\n");
    for lm in landmarks {
        let _ = writeln!(
            out,
            "      <li><a epub:type=\"{}\" href=\"{}\">{}</a></li>",
            escape_attr(&lm.epub_type),
            escape_attr(&lm.href),
            escape_xml(&lm.label)
        );
    }
    out.push_str("    </ol>\n  </nav>\n");

    out.push_str("</body>\n</html>\n");
    out
}

/// Emit properly nested XHTML5 `<ol><li><a href="...">...</a></li></ol>` honoring heading depths.
fn emit_nested_toc_ol(out: &mut String, toc: &[TocEntry]) {
    if toc.is_empty() {
        out.push_str(
            "    <ol>\n      <li><a href=\"text/chapter-001.xhtml\">Start</a></li>\n    </ol>\n",
        );
        return;
    }

    let mut level_stack: Vec<u8> = Vec::new();
    let base_level = toc.iter().map(|e| e.level.clamp(1, 6)).min().unwrap_or(1);

    out.push_str("    <ol>\n");
    level_stack.push(base_level);

    for (idx, entry) in toc.iter().enumerate() {
        let lvl = entry.level.clamp(1, 6);
        let href = match &entry.chapter_href {
            Some(ch) if !entry.id.is_empty() => format!("{ch}#{}", entry.id),
            Some(ch) => ch.clone(),
            None => format!("text/chapter-001.xhtml#{}", entry.id),
        };

        if idx == 0 {
            let _ = write!(
                out,
                "      <li><a href=\"{}\">{}</a>",
                escape_attr(&href),
                escape_xml(&entry.title)
            );
            continue;
        }

        let current_lvl = *level_stack.last().unwrap_or(&base_level);
        if lvl > current_lvl {
            out.push_str("\n        <ol>\n");
            level_stack.push(lvl);
            let _ = write!(
                out,
                "          <li><a href=\"{}\">{}</a>",
                escape_attr(&href),
                escape_xml(&entry.title)
            );
        } else {
            out.push_str("</li>\n");
            while level_stack.len() > 1 && *level_stack.last().unwrap_or(&base_level) > lvl {
                level_stack.pop();
                out.push_str("        </ol>\n      </li>\n");
            }
            let _ = write!(
                out,
                "      <li><a href=\"{}\">{}</a>",
                escape_attr(&href),
                escape_xml(&entry.title)
            );
        }
    }

    out.push_str("</li>\n");
    while level_stack.len() > 1 {
        level_stack.pop();
        out.push_str("        </ol>\n      </li>\n");
    }
    out.push_str("    </ol>\n");
}

fn render_toc_ncx(meta: &EpubMetadata, toc: &[TocEntry]) -> String {
    let mut out = String::with_capacity(1536);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<ncx xmlns=\"http://www.daisy.org/z3986/2005/ncx/\" version=\"2005-1\">\n");
    out.push_str("  <head>\n");
    let _ = writeln!(
        out,
        "    <meta name=\"dtb:uid\" content=\"{}\"/>",
        escape_attr(&meta.identifier)
    );
    out.push_str("    <meta name=\"dtb:depth\" content=\"2\"/>\n");
    out.push_str("    <meta name=\"dtb:totalPageCount\" content=\"0\"/>\n");
    out.push_str("    <meta name=\"dtb:maxPageNumber\" content=\"0\"/>\n");
    out.push_str("  </head>\n");
    let _ = writeln!(
        out,
        "  <docTitle><text>{}</text></docTitle>",
        escape_xml(&meta.title)
    );
    out.push_str("  <navMap>\n");
    for (idx, entry) in toc.iter().enumerate() {
        let order = idx + 1;
        let href = match &entry.chapter_href {
            Some(ch) if !entry.id.is_empty() => format!("{ch}#{}", entry.id),
            Some(ch) => ch.clone(),
            None => format!("text/chapter-001.xhtml#{}", entry.id),
        };
        let _ = writeln!(
            out,
            "    <navPoint id=\"navpoint-{order}\" playOrder=\"{order}\">\n\
               <navLabel><text>{}</text></navLabel>\n\
               <content src=\"{}\"/>\n\
             </navPoint>",
            escape_xml(&entry.title),
            escape_attr(&href)
        );
    }
    out.push_str("  </navMap>\n</ncx>\n");
    out
}

fn render_chapter_xhtml(meta: &EpubMetadata, ch: &ChapterDocument) -> String {
    let lang = escape_attr(&meta.language);
    let mut out = String::with_capacity(1024 + ch.body_html.len());
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<!DOCTYPE html>\n");
    let _ = writeln!(
        out,
        "<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{lang}\" lang=\"{lang}\">"
    );
    out.push_str("<head>\n  <meta charset=\"UTF-8\"/>\n");
    if matches!(meta.layout, EpubLayoutMode::PrePaginated) {
        let w = ch.viewport_width_px.max(320);
        let h = ch.viewport_height_px.max(320);
        let _ = writeln!(
            out,
            "  <meta name=\"viewport\" content=\"width={w}, height={h}\"/>"
        );
    }
    let _ = writeln!(out, "  <title>{}</title>", escape_xml(&ch.title));
    out.push_str(
        "  <link rel=\"stylesheet\" type=\"text/css\" href=\"../styles/stylesheet.css\"/>\n",
    );
    out.push_str("</head>\n");
    if matches!(meta.layout, EpubLayoutMode::PrePaginated) {
        let w = ch.viewport_width_px.max(320);
        let h = ch.viewport_height_px.max(320);
        let _ = writeln!(
            out,
            "<body style=\"width:{w}px;height:{h}px;margin:0;padding:0;overflow:hidden;\">"
        );
    } else {
        out.push_str("<body>\n");
    }
    out.push_str("<main role=\"main\" epub:type=\"bodymatter\">\n");
    out.push_str(&ch.body_html);
    out.push_str("\n</main>\n</body>\n</html>\n");
    out
}

fn render_cover_xhtml(meta: &EpubMetadata) -> String {
    let lang = escape_attr(&meta.language);
    let author = meta
        .creators
        .first()
        .map(String::as_str)
        .unwrap_or(&meta.publisher);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE html>\n\
         <html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{lang}\" lang=\"{lang}\">\n\
         <head>\n\
           <meta charset=\"UTF-8\"/>\n\
           <meta name=\"viewport\" content=\"width=800, height=1200\"/>\n\
           <title>Cover — {}</title>\n\
         </head>\n\
         <body epub:type=\"cover\" role=\"doc-cover\" style=\"margin:0;padding:0;\">\n\
           <svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 800 1200\" width=\"100%\" height=\"100%\" role=\"img\" aria-label=\"{}\">\n\
             <rect width=\"800\" height=\"1200\" fill=\"#162a4c\"/>\n\
             <rect x=\"48\" y=\"48\" width=\"704\" height=\"1104\" fill=\"none\" stroke=\"#93b4e8\" stroke-width=\"2\"/>\n\
             <text x=\"400\" y=\"460\" text-anchor=\"middle\" fill=\"#ffffff\" font-size=\"44\" font-family=\"sans-serif\" font-weight=\"700\">{}</text>\n\
             <text x=\"400\" y=\"540\" text-anchor=\"middle\" fill=\"#cbd5e1\" font-size=\"24\" font-family=\"sans-serif\">{}</text>\n\
           </svg>\n\
         </body>\n\
         </html>\n",
        escape_xml(&meta.title),
        escape_attr(&meta.title),
        escape_xml(&meta.title),
        escape_xml(author),
    )
}

fn build_default_landmarks(chapters: &[ChapterDocument], has_cover: bool) -> Vec<LandmarkEntry> {
    let mut list = Vec::new();
    if has_cover {
        list.push(LandmarkEntry {
            epub_type: "cover".to_string(),
            href: "text/cover.xhtml".to_string(),
            label: "Cover".to_string(),
        });
    }
    list.push(LandmarkEntry {
        epub_type: "toc".to_string(),
        href: "nav.xhtml#toc".to_string(),
        label: "Table of Contents".to_string(),
    });
    if let Some(first) = chapters.first() {
        list.push(LandmarkEntry {
            epub_type: "bodymatter".to_string(),
            href: first.filename.clone(),
            label: "Start of Content".to_string(),
        });
    }
    list
}

// ============================================================================
// Built-in EPUB 3.3 OCF Structural & XML Compliance Verifier
// ============================================================================

/// Detailed compliance report returned by [`verify_epub3_ocf`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcfVerificationReport {
    pub is_valid: bool,
    pub mimetype_first_at_byte_zero: bool,
    pub mimetype_uncompressed: bool,
    pub mimetype_exact_payload: bool,
    pub has_container_xml: bool,
    pub opf_path: String,
    pub has_content_opf: bool,
    pub has_nav_xhtml: bool,
    pub has_toc: bool,
    pub has_page_list: bool,
    pub has_landmarks: bool,
    pub has_a11y_metadata: bool,
    pub rendition_layout: String,
    pub manifest_item_count: usize,
    pub spine_item_count: usize,
    pub missing_manifest_files: Vec<String>,
    pub errors: Vec<String>,
}

/// Verify an EPUB 3.3 ZIP buffer against OCF 3.3 and EPUB 3.3 structural rules:
/// 1. Raw ZIP local file header at byte 0 (`PK\x03\x04`), compression method 0 (`Stored`),
///    filename `"mimetype"`, exact 20-byte payload `"application/epub+zip"`.
/// 2. Valid XML `META-INF/container.xml` pointing to `content.opf`.
/// 3. Valid XML `OEBPS/content.opf` with Dublin Core metadata, `rendition:layout`, Schema.org
///    `a11y` metadata, manifest entries existing in archive, and valid spine `idref`s.
/// 4. Valid XML `OEBPS/nav.xhtml` containing `toc`, `page-list`, and `landmarks`.
pub fn verify_epub3_ocf(bytes: &[u8]) -> Result<OcfVerificationReport> {
    let mut report = OcfVerificationReport::default();

    // 1. Inspect raw ZIP local file header at offset 0
    if bytes.len() < 38 || &bytes[0..4] != b"PK\x03\x04" {
        report
            .errors
            .push("ZIP signature PK\\x03\\x04 missing at byte 0".to_string());
        return Ok(report);
    }
    let comp_method = u16::from_le_bytes([bytes[8], bytes[9]]);
    let name_len = usize::from(u16::from_le_bytes([bytes[26], bytes[27]]));
    let extra_len = usize::from(u16::from_le_bytes([bytes[28], bytes[29]]));
    let name_end = 30 + name_len;
    let payload_start = name_end + extra_len;
    let payload_end = payload_start + EPUB_MIMETYPE.len();

    report.mimetype_uncompressed = comp_method == 0;
    if bytes.len() >= payload_end {
        let entry_name = &bytes[30..name_end];
        let payload = &bytes[payload_start..payload_end];
        report.mimetype_first_at_byte_zero = entry_name == b"mimetype";
        report.mimetype_exact_payload = payload == EPUB_MIMETYPE;
    }

    if !report.mimetype_first_at_byte_zero {
        report
            .errors
            .push("First ZIP entry at byte 0 is not 'mimetype'".to_string());
    }
    if !report.mimetype_uncompressed {
        report.errors.push(format!(
            "'mimetype' must be Stored (0), found method {comp_method}"
        ));
    }
    if !report.mimetype_exact_payload {
        report
            .errors
            .push("'mimetype' payload does not match exact 'application/epub+zip'".to_string());
    }

    // 2. Open with ZipArchive and collect all entry paths
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    let mut all_paths: BTreeSet<String> = BTreeSet::new();
    for i in 0..archive.len() {
        let f = archive.by_index(i)?;
        let name = f.name()?.into_owned();
        if i == 0 && (name != "mimetype" || f.compression() != CompressionMethod::Stored) {
            report
                .errors
                .push("ZipArchive index 0 is not uncompressed 'mimetype'".to_string());
        }
        all_paths.insert(name);
    }

    // 3. Parse META-INF/container.xml
    if let Ok(container_str) = read_zip_entry_string(&mut archive, "META-INF/container.xml") {
        report.has_container_xml = true;
        if let Some(root_path) = parse_container_rootfile(&container_str, &mut report.errors) {
            report.opf_path = root_path;
        } else {
            report
                .errors
                .push("META-INF/container.xml missing <rootfile full-path>".to_string());
        }
    } else {
        report
            .errors
            .push("Missing META-INF/container.xml".to_string());
    }

    // 4. Parse content.opf
    let opf_dir = report
        .opf_path
        .rsplit_once('/')
        .map(|(d, _)| format!("{d}/"))
        .unwrap_or_default();

    let mut nav_href: Option<String> = None;
    if !report.opf_path.is_empty()
        && let Ok(opf_str) = read_zip_entry_string(&mut archive, &report.opf_path)
    {
        report.has_content_opf = true;
        let opf_parsed = parse_and_check_opf(&opf_str, &mut report.errors);
        report.rendition_layout = opf_parsed.rendition_layout;
        report.has_a11y_metadata = opf_parsed.has_a11y_metadata;
        report.manifest_item_count = opf_parsed.manifest_hrefs.len();
        report.spine_item_count = opf_parsed.spine_idrefs.len();
        nav_href = opf_parsed.nav_href;

        for href in opf_parsed.manifest_hrefs.values() {
            let full = format!("{opf_dir}{href}");
            if !all_paths.contains(&full) {
                report.missing_manifest_files.push(full);
            }
        }
        for idref in &opf_parsed.spine_idrefs {
            if !opf_parsed.manifest_hrefs.contains_key(idref) {
                report
                    .errors
                    .push(format!("Spine idref '{idref}' missing from OPF manifest"));
            }
        }
    } else {
        report
            .errors
            .push(format!("Missing OPF package file '{}'", report.opf_path));
    }

    // 5. Parse nav.xhtml
    if let Some(nh) = nav_href {
        let nav_full = format!("{opf_dir}{nh}");
        if let Ok(nav_str) = read_zip_entry_string(&mut archive, &nav_full) {
            report.has_nav_xhtml = true;
            check_nav_xhtml(&nav_str, &mut report);
        } else {
            report.errors.push(format!(
                "Navigation document '{nav_full}' missing from archive"
            ));
        }
    } else {
        report
            .errors
            .push("OPF manifest missing item with properties=\"nav\"".to_string());
    }

    report.is_valid = report.mimetype_first_at_byte_zero
        && report.mimetype_uncompressed
        && report.mimetype_exact_payload
        && report.has_container_xml
        && report.has_content_opf
        && report.has_nav_xhtml
        && report.has_toc
        && report.missing_manifest_files.is_empty()
        && report.errors.is_empty();

    Ok(report)
}

fn read_zip_entry_string(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<String> {
    let mut file = archive
        .by_name(name)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("EPUB missing '{name}': {e}")))?;
    let mut s = String::new();
    file.read_to_string(&mut s)?;
    Ok(s)
}

fn parse_container_rootfile(xml: &str, errors: &mut Vec<String>) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut found: Option<String> = None;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if local_tag_name(e.name().as_ref()) == b"rootfile" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"full-path"
                            && let Ok(val) = attr.unescape_value()
                        {
                            found = Some(val.into_owned());
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                errors.push(format!("container.xml parse error: {e}"));
                break;
            }
            _ => {}
        }
        buf.clear();
    }
    found
}

#[derive(Default)]
struct ParsedOpfCheck {
    rendition_layout: String,
    has_a11y_metadata: bool,
    nav_href: Option<String>,
    manifest_hrefs: BTreeMap<String, String>,
    spine_idrefs: Vec<String>,
}

fn parse_and_check_opf(xml: &str, errors: &mut Vec<String>) -> ParsedOpfCheck {
    let mut res = ParsedOpfCheck::default();
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut active_meta_prop: Option<String> = None;
    let mut has_title = false;
    let mut has_identifier = false;
    let mut has_language = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.name();
                let lname = local_tag_name(name.as_ref());
                match lname {
                    b"title" => has_title = true,
                    b"identifier" => has_identifier = true,
                    b"language" => has_language = true,
                    b"meta" => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"property"
                                && let Ok(v) = attr.unescape_value()
                            {
                                let prop = v.into_owned();
                                if prop.starts_with("schema:access") || prop.starts_with("a11y:") {
                                    res.has_a11y_metadata = true;
                                }
                                active_meta_prop = Some(prop);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(t)) => {
                if active_meta_prop.as_deref() == Some("rendition:layout")
                    && let Ok(txt) = t.unescape()
                {
                    res.rendition_layout = txt.trim().to_string();
                }
            }
            Ok(Event::End(e)) => {
                if local_tag_name(e.name().as_ref()) == b"meta" {
                    active_meta_prop = None;
                }
            }
            Ok(Event::Empty(e)) => {
                let name = e.name();
                let lname = local_tag_name(name.as_ref());
                if lname == b"item" {
                    let mut id = String::new();
                    let mut href = String::new();
                    let mut props = String::new();
                    for attr in e.attributes().flatten() {
                        if let Ok(v) = attr.unescape_value() {
                            match attr.key.as_ref() {
                                b"id" => id = v.into_owned(),
                                b"href" => href = v.into_owned(),
                                b"properties" => props = v.into_owned(),
                                _ => {}
                            }
                        }
                    }
                    if props.split_whitespace().any(|p| p == "nav") {
                        res.nav_href = Some(href.clone());
                    }
                    if !id.is_empty() && !href.is_empty() {
                        res.manifest_hrefs.insert(id, href);
                    }
                } else if lname == b"itemref" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"idref"
                            && let Ok(v) = attr.unescape_value()
                        {
                            res.spine_idrefs.push(v.into_owned());
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                errors.push(format!("content.opf XML parse error: {e}"));
                break;
            }
            _ => {}
        }
        buf.clear();
    }

    if !has_title {
        errors.push("content.opf missing <dc:title>".to_string());
    }
    if !has_identifier {
        errors.push("content.opf missing <dc:identifier>".to_string());
    }
    if !has_language {
        errors.push("content.opf missing <dc:language>".to_string());
    }
    res
}

fn check_nav_xhtml(xml: &str, report: &mut OcfVerificationReport) {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if local_tag_name(e.name().as_ref()) == b"nav" {
                    for attr in e.attributes().flatten() {
                        if local_tag_name(attr.key.as_ref()) == b"type"
                            && let Ok(v) = attr.unescape_value()
                        {
                            match v.trim() {
                                "toc" => report.has_toc = true,
                                "page-list" => report.has_page_list = true,
                                "landmarks" => report.has_landmarks = true,
                                _ => {}
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                report
                    .errors
                    .push(format!("nav.xhtml XML parse error: {e}"));
                break;
            }
            _ => {}
        }
        buf.clear();
    }
}

fn local_tag_name(raw: &[u8]) -> &[u8] {
    raw.rsplit(|&b| b == b':').next().unwrap_or(raw)
}
