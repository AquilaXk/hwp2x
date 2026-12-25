//! Lossless Surgical In-Place Patchers (`HWPX`, `HWP 5.0`), Password-Encrypted Writers,
//! Package Integrity Verification, and Multi-Format Record Encoder Verification Matrix.
//!
//! 100% deterministic and WASM-safe (zero `SystemTime::now()` calls).

pub mod crypto_write;
pub mod encoder_matrix;
pub mod hwp5_patch;
pub mod hwpx_patch;

#[cfg(test)]
mod tests;

pub use crypto_write::{
    CipherAlgorithm, EncryptOptions, KdfHash, serialize_hwp5_encrypted,
    serialize_hwp5_lossless_encrypted, serialize_hwpx_encrypted, serialize_hwpx_lossless_encrypted,
};
pub use encoder_matrix::{
    ConstructKind, ConstructMatrixRow, ContentLoss, ContentLossReport, EncoderMatrixReport,
    FormatCheckOutcome, analyze_content_loss, attach_watermark_to_lossless,
    build_encoder_matrix_document, lower_watermark_to_master_page, verify_encoder_matrix,
};
pub use hwp5_patch::{
    Hwp5BinDataPatch, Hwp5PatchPlan, Hwp5PatchReport, patch_hwp5_in_place, patch_hwp5_with_plan,
    seal_hwp5_document_lossless, surgical_insert_bin_data_record, surgical_insert_docinfo_record,
    surgical_patch_section_paragraphs, surgical_update_docinfo_section_count,
};
pub use hwpx_patch::{
    HwpxBinDataPatch, HwpxCustomEntry, HwpxMetadataPatch, HwpxParagraphPatch, HwpxPatchPlan,
    HwpxPatchReport, HwpxTableCellPatch, PackageCheckIssue, PackageCheckReport,
    PackageCheckSeverity, check_hwpx_package, patch_hwpx_in_place,
};

use serde::{Deserialize, Serialize};

/// Strategy selector controlling how surgical in-place patchers handle mutated streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PatchStrategy {
    /// Fail closed if a targeted stream cannot be patched surgically without full re-encoding.
    SurgicalOnly,
    /// Patch surgically wherever possible and fall back to lossless full re-encoding per mutated stream.
    #[default]
    SurgicalWithFallback,
    /// Force full lossless re-encoding while still preserving auxiliary container entries.
    FullRewrite,
}

/// Unified options controlling surgical patching behavior.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchOptions {
    pub strategy: PatchStrategy,
    /// Preserve unknown auxiliary ZIP entries / CFB streams verbatim.
    pub preserve_aux_entries: bool,
    /// Regenerate preview text (`Preview/PrvText.txt` / `/PrvText`) when document text changed.
    pub update_preview_text: bool,
    /// Verify `RecordSeal` / `DocInfoSeal` / `SectionSeal` digests before verbatim passthrough.
    pub use_seals: bool,
}

impl Default for PatchOptions {
    fn default() -> Self {
        Self {
            strategy: PatchStrategy::SurgicalWithFallback,
            preserve_aux_entries: true,
            update_preview_text: false,
            use_seals: true,
        }
    }
}
