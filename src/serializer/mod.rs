//! Multi-Format Document Serializers (`HWP 5.0`, `HWPX`, `HML 2.x`, `HWP 3.x`, `HTML5`, `Markdown`).
//!
//! 100% deterministic and WASM-safe (zero `SystemTime::now()` calls across all serializers).

pub mod archive_pro;
pub mod cfb_writer;
pub mod crypto_pro;
pub mod hml;
pub mod html;
pub mod hwp3;
pub mod hwp5;
pub mod hwpx;
pub mod markdown;
pub mod patch;
pub mod pro;

pub use hml::{preflight_hml, serialize_hml, serialize_hml_lossless};
pub use html::{
    HtmlLayoutMode, HtmlOptions, serialize_html, serialize_html_lossless,
    serialize_html_with_options,
};
pub use hwp3::{Hwp3SerializeOptions, serialize_hwp3, serialize_hwp3_with_options};
pub use hwp5::{
    Hwp5SerializeOptions, serialize_hwp5, serialize_hwp5_distribution, serialize_hwp5_lossless,
    serialize_hwp5_with_options,
};
pub use hwpx::{
    HwpxSerializeOptions, serialize_hwpx, serialize_hwpx_lossless, serialize_hwpx_with_options,
};
pub use markdown::{
    MarkdownOptions, serialize_markdown, serialize_markdown_lossless,
    serialize_markdown_with_options,
};
pub use patch::{
    CipherAlgorithm, EncryptOptions, KdfHash, serialize_hwp5_encrypted,
    serialize_hwp5_lossless_encrypted, serialize_hwpx_encrypted, serialize_hwpx_lossless_encrypted,
};

use crate::error::Result;
use crate::model::{Document, DocumentLossless};

/// Target output format for unified document serialization.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SerializeFormat {
    #[default]
    Hwp5,
    Hwp5Distribution,
    Hwpx,
    Hml,
    Hwp3,
    HtmlSemantic,
    HtmlFixed,
    Markdown,
}

/// Unified options envelope for multi-format document serialization.
#[derive(Debug, Clone, Default)]
pub struct SerializeOptions {
    pub format: SerializeFormat,
    pub hwp5: Hwp5SerializeOptions,
    pub hwpx: HwpxSerializeOptions,
    pub hwp3: Hwp3SerializeOptions,
    pub html: HtmlOptions,
    pub markdown: MarkdownOptions,
    /// Allow lossy fallback on HML preflight warnings.
    pub allow_lossy: bool,
}

impl SerializeOptions {
    /// Creates default [`SerializeOptions`] targeting [`SerializeFormat::Hwp5`].
    pub fn new() -> Self {
        Self::default()
    }

    pub fn for_format(format: SerializeFormat) -> Self {
        let mut opts = Self {
            format,
            ..Self::default()
        };
        if format == SerializeFormat::Hwp5Distribution {
            opts.hwp5.distribution = true;
        } else if format == SerializeFormat::HtmlFixed {
            opts.html.layout_mode = HtmlLayoutMode::FixedLayout;
        }
        opts
    }

    /// Sets whether lossy fallback is permitted (e.g. when serializing to HML).
    pub fn with_allow_lossy(mut self, allow_lossy: bool) -> Self {
        self.allow_lossy = allow_lossy;
        self
    }
}

/// Unified dispatch entry point serializing a canonical `Document` into any supported target format.
pub fn serialize_document(doc: &Document, opts: &SerializeOptions) -> Result<Vec<u8>> {
    match opts.format {
        SerializeFormat::Hwp5 => serialize_hwp5_with_options(doc, &opts.hwp5),
        SerializeFormat::Hwp5Distribution => {
            let mut h5 = opts.hwp5.clone();
            h5.distribution = true;
            serialize_hwp5_with_options(doc, &h5)
        }
        SerializeFormat::Hwpx => serialize_hwpx_with_options(doc, &opts.hwpx),
        SerializeFormat::Hml => serialize_hml(doc, opts.allow_lossy).map(String::into_bytes),
        SerializeFormat::Hwp3 => serialize_hwp3_with_options(doc, &opts.hwp3),
        SerializeFormat::HtmlSemantic => {
            let mut ho = opts.html.clone();
            ho.layout_mode = HtmlLayoutMode::Semantic;
            serialize_html_with_options(doc, &ho).map(String::into_bytes)
        }
        SerializeFormat::HtmlFixed => {
            let mut ho = opts.html.clone();
            ho.layout_mode = HtmlLayoutMode::FixedLayout;
            serialize_html_with_options(doc, &ho).map(String::into_bytes)
        }
        SerializeFormat::Markdown => {
            serialize_markdown_with_options(doc, &opts.markdown).map(String::into_bytes)
        }
    }
}

/// Unified dispatch entry point serializing a complete `DocumentLossless` envelope.
pub fn serialize_document_lossless(
    lossless: &DocumentLossless,
    opts: &SerializeOptions,
) -> Result<Vec<u8>> {
    match opts.format {
        SerializeFormat::Hwp5 => serialize_hwp5_lossless(lossless, &opts.hwp5),
        SerializeFormat::Hwp5Distribution => {
            let mut h5 = opts.hwp5.clone();
            h5.distribution = true;
            serialize_hwp5_lossless(lossless, &h5)
        }
        SerializeFormat::Hwpx => serialize_hwpx_lossless(lossless, &opts.hwpx),
        SerializeFormat::Hml => {
            serialize_hml_lossless(lossless, opts.allow_lossy).map(String::into_bytes)
        }
        SerializeFormat::Hwp3 => serialize_hwp3_with_options(&lossless.document, &opts.hwp3),
        SerializeFormat::HtmlSemantic => {
            let mut ho = opts.html.clone();
            ho.layout_mode = HtmlLayoutMode::Semantic;
            serialize_html_lossless(lossless, &ho).map(String::into_bytes)
        }
        SerializeFormat::HtmlFixed => {
            let mut ho = opts.html.clone();
            ho.layout_mode = HtmlLayoutMode::FixedLayout;
            serialize_html_lossless(lossless, &ho).map(String::into_bytes)
        }
        SerializeFormat::Markdown => {
            serialize_markdown_lossless(lossless, &opts.markdown).map(String::into_bytes)
        }
    }
}

#[cfg(test)]
mod tests;
