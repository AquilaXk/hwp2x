//! Deep Hancom compatibility, recovery, streaming, quirk normalization,
//! KS X 6101 extension evaluation & binary/XML fingerprinting engine.
//!
//! Modularized into:
//! - [`fingerprint`]: Zero-copy O(1) binary & XML format/version fingerprinter (`fingerprint_bytes`)
//! - [`recovery`]: Corrupt/truncated CFB, damaged-CD ZIP, and malformed HML recovery (`recover_document`)
//! - [`streaming`]: Low-memory lazy section/paragraph/table/text iterator with SWAR scanning (`StreamingReader`)
//! - [`quirks`]: Hancom 5.0.0.x / 2010–2024 quirk & PUA normalizer (`normalize_document_quirks`)
//! - [`extensions`]: KS X 6101 `hp10:` / `ha:` / `hc:` & `<hp:switch>` capability evaluator (`SwitchEvaluator`, `resolve_xml_switches`)

pub mod extensions;
pub mod fingerprint;
pub mod quirks;
pub mod recovery;
pub mod streaming;

#[cfg(test)]
mod tests;

pub use extensions::{
    CapabilityProfile, DetectedExtensionElement, ExtensionCategory, ExtensionNamespace,
    ResolvedSwitchXml, SwitchDecision, SwitchEvaluator, resolve_xml_switches,
};
pub use fingerprint::{
    DetectedFormat, FormatFingerprint, Hwp5FlagSummary, HwpxDialect, fingerprint_bytes,
};
pub use quirks::{
    HANCOM_PUA_END, HANCOM_PUA_START, HancomEra, PuaNormalizationMode, QuirkAdjustment,
    QuirkCategory, QuirkOptions, QuirkReport, detect_hancom_era, is_hancom_pua,
    map_hancom_pua_char, normalize_document_quirks, normalize_document_quirks_with_options,
};
pub use recovery::{
    RecoveryOptions, RecoveryReport, RecoveryStrategy, RecoveryWarning, inflate_prefix_salvage,
    recover_document, recover_document_with_options, recover_hml, recover_hwp5, recover_hwpx,
};
pub use streaming::{
    ParsedSectionIter, StreamedParagraph, StreamedSection, StreamedTableCell, StreamingMetadata,
    StreamingParagraphIter, StreamingReader, StreamingSectionIter, swar_decode_hwp5_utf16le,
    swar_find_next_utf16le_ctrl, swar_find_xml_special,
};
