//! Structural Document AST Diff, Operational Semantic Patch (`H2MP`),
//! 3-Way Field-Level Merge & AST Canonicalizer Engine.
//!
//! Modular architecture:
//! - [`patience_myers`]: Pure-Rust Patience + Myers O(ND) structural sequence differ,
//!   content fingerprinting, move detection, UTF-8 grapheme/word tokenization, and granular
//!   run-level text & formatting diffing.
//! - [`three_way_merge`]: Field-level 3-way structural merge (`merge_documents`) handling
//!   disjoint paragraph edits, run edits, table cell edits, and independent formatting fields
//!   (e.g. `bold` + `text_color`) with structured [`MergeConflict`] reporting and 4 policies.
//! - [`patch_codec`]: Deterministic binary (`H2MP`) & JSON-Patch codec with SHA-256 pre/post
//!   revision hashes, LEB128 varints, deduplicated string table, IEEE CRC32 integrity check,
//!   and human-readable unified diff summary formatter.
//! - [`canonicalizer`]: Lossless AST canonicalizer merging adjacent identical-`CharShape` runs,
//!   stripping ghost runs, deduplicating styles/borders with full reference remapping, optional
//!   Unicode NFC normalization, unreferenced `BinData` pruning, and semantic equivalence verification.

pub mod canonicalizer;
pub mod patch_codec;
pub mod patience_myers;
pub mod three_way_merge;

#[cfg(test)]
mod tests;

pub use canonicalizer::{
    CanonicalizeConfig, CanonicalizeReport, SemanticEquivalenceReport, canonicalize_document,
    canonicalize_document_with_config, normalize_nfc, verify_semantic_equivalence,
};
pub use patch_codec::{
    H2MP_FORMAT_VERSION, H2MP_MAGIC, H2mpHeader, Rfc6902Op, UnifiedDiffOptions, crc32_ieee,
    decode_h2mp, decode_json_patch, encode_h2mp, encode_json_patch, format_document_unified_diff,
    format_unified_diff, format_unified_diff_with_options, peek_h2mp_header, to_rfc6902_json,
    to_rfc6902_ops,
};
pub use patience_myers::{
    ContentFingerprint, RawEditOp, RunDiffOp, RunFormattingDiff, SeqDiffResult, SeqEdit,
    SequenceDiffConfig, TextSpanEdit, TextToken, TokenKind, diff_paragraph_sequences,
    diff_run_sequences, diff_sequences_with_moves, diff_table_row_sequences, diff_text_spans,
    myers_diff, patience_unique_anchors, segment_graphemes, tokenize_words,
};
pub use three_way_merge::{
    ConflictKind, ConflictPath, ConflictPayload, ConflictPolicy, MergeConflict, MergeOutcome,
    MergeStats, merge_documents, merge_documents_with_policy,
};

use crate::model::Document;
use crate::model::docinfo::{
    Alignment, BinDataItem, BorderFill, BorderLineKind, BreakLatinWord, BreakNonLatinWord,
    BulletDef, CharShape, DocInfo, DocumentFormat, DocumentSummary, DocumentVersion, FontFace,
    HeadingKind, HwpUnitCharProvenance, LineSpacingKind, NumberingDef, OutlineType, ParaShape,
    ParaVerticalAlign, ShadowType, StyleDef, SymMark, TabAlign, TabDef, UnderlineKind,
};
use crate::model::fills::BorderLineStyle;
use crate::model::paragraph::{
    ChartObject, InlineControl, LineSeg, Paragraph, Run, ShapeObject, TextBoxObject,
};
use crate::model::section::{
    ApplyPageTarget, ColumnDef, HeaderFooter, MasterPage, PageDef, Section, VerticalTextMode,
};
use crate::model::table::{Table, TableCell, TablePageBreak, TableRow, TextWrapMode};
use crate::model::visitor::DocumentFingerprint;
use crate::units::{ColorRef, HwpUnit, Margins};
use patience_myers::{HashBuffer, canonical_f64_bits, feed_paragraph};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Current semantic patch schema version.
pub const PATCH_SCHEMA_VERSION: u16 = 1;

// ── Errors ──────────────────────────────────────────────────────────────────

/// Structured error type for patch application, serialization, merge, and canonicalization.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PatchError {
    #[error("pre-image document revision hash mismatch: expected {expected}, got {actual}")]
    PreImageHashMismatch { expected: String, actual: String },

    #[error("post-image document revision hash mismatch: expected {expected}, got {actual}")]
    PostImageHashMismatch { expected: String, actual: String },

    #[error("section index {section_idx} out of bounds (len {len})")]
    SectionOutOfBounds { section_idx: usize, len: usize },

    #[error("paragraph index {para_idx} out of bounds in section {section_idx} (len {len})")]
    ParagraphOutOfBounds {
        section_idx: usize,
        para_idx: usize,
        len: usize,
    },

    #[error(
        "run index {run_idx} out of bounds in section {section_idx} paragraph {para_idx} (len {len})"
    )]
    RunOutOfBounds {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        len: usize,
    },

    #[error("expected table at section {section_idx} paragraph {para_idx} run {run_idx}")]
    TableNotFound {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
    },

    #[error("table row index {row_idx} out of bounds (len {len})")]
    TableRowOutOfBounds { row_idx: usize, len: usize },

    #[error("table cell index ({row_idx}, {cell_idx}) out of bounds (row len {len})")]
    TableCellOutOfBounds {
        row_idx: usize,
        cell_idx: usize,
        len: usize,
    },

    #[error("table column operation at col {col_idx} invalid: {reason}")]
    InvalidTableColumnOp { col_idx: usize, reason: String },

    #[error(
        "invalid run text span at byte offset {byte_offset}: expected {expected:?}, found {actual:?}"
    )]
    InvalidTextSpan {
        byte_offset: usize,
        expected: String,
        actual: String,
    },

    #[error("invalid move from {from} to {to} in sequence of length {len}")]
    InvalidMove { from: usize, to: usize, len: usize },

    #[error("DocInfo table {table} index {index} out of bounds (len {len})")]
    DocInfoOutOfBounds {
        table: &'static str,
        index: usize,
        len: usize,
    },

    #[error("H2MP / JSON codec error: {0}")]
    CodecError(String),

    #[error("3-way merge failed under ConflictPolicy::Fail with {0} conflict(s)")]
    MergeConflictFailure(usize),

    #[error("canonicalization semantic equivalence invariant failed: {0}")]
    CanonicalizationInvariantFailed(String),
}

// ── Configuration & Statistics ──────────────────────────────────────────────

/// Configuration controlling structural document diff generation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelDiffConfig {
    /// Detect paragraph & table-row moves rather than emitting Delete + Insert pairs.
    pub detect_moves: bool,
    /// Emit granular run-level text & CharShape ops instead of replacing whole paragraphs.
    pub granular_run_diffs: bool,
    /// Emit granular table row/column/cell/span ops instead of replacing whole table runs.
    pub granular_table_diffs: bool,
    /// Emit granular field-level `CharShape` and `ParaShape` patch ops.
    pub granular_style_diffs: bool,
    /// Use Patience unique-anchor alignment prior to Myers O(ND).
    pub use_patience_anchors: bool,
    /// Minimum similarity score in `[0.0, 1.0]` for fuzzy move detection.
    pub move_similarity_threshold: f64,
    /// Verify pre-image and post-image SHA-256 revision hashes during [`apply_patch`].
    pub verify_hashes: bool,
    /// Upper bound on Myers edit distance `D`.
    pub max_myers_d: usize,
    /// Prefer word-level tokenization for run text diffs.
    pub word_level_text_diff: bool,
}

impl Default for ModelDiffConfig {
    fn default() -> Self {
        Self {
            detect_moves: true,
            granular_run_diffs: true,
            granular_table_diffs: true,
            granular_style_diffs: true,
            use_patience_anchors: true,
            move_similarity_threshold: 0.85,
            verify_hashes: true,
            max_myers_d: 2048,
            word_level_text_diff: true,
        }
    }
}

impl ModelDiffConfig {
    pub fn to_sequence_config(&self) -> SequenceDiffConfig {
        SequenceDiffConfig {
            use_patience_anchors: self.use_patience_anchors,
            detect_moves: self.detect_moves,
            move_similarity_threshold: self.move_similarity_threshold,
            modify_similarity_threshold: 0.35,
            max_myers_d: self.max_myers_d,
            word_level_text_diff: self.word_level_text_diff,
        }
    }
}

/// Aggregated operation metrics for a [`DocPatch`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStats {
    pub sections_added: usize,
    pub sections_removed: usize,
    pub sections_modified: usize,
    pub paragraphs_inserted: usize,
    pub paragraphs_deleted: usize,
    pub paragraphs_moved: usize,
    pub paragraphs_replaced: usize,
    pub paragraphs_modified: usize,
    pub runs_inserted: usize,
    pub runs_deleted: usize,
    pub runs_text_edited: usize,
    pub runs_style_changed: usize,
    pub runs_replaced: usize,
    pub table_rows_inserted: usize,
    pub table_rows_deleted: usize,
    pub table_rows_moved: usize,
    pub table_cols_inserted: usize,
    pub table_cols_deleted: usize,
    pub table_cells_modified: usize,
    pub table_merges_changed: usize,
    pub char_shapes_upserted: usize,
    pub para_shapes_upserted: usize,
    pub border_fills_upserted: usize,
    pub styles_upserted: usize,
    pub fonts_upserted: usize,
    pub bin_data_upserted: usize,
    pub metadata_fields_changed: usize,
    pub page_setups_changed: usize,
    pub headers_footers_changed: usize,
    pub total_ops: usize,
}

impl DiffStats {
    pub fn is_empty(&self) -> bool {
        self.total_ops == 0
    }
}

/// Summary returned after successfully applying a [`DocPatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchApplyReport {
    pub ops_applied: usize,
    pub pre_image_verified: bool,
    pub post_image_verified: bool,
    pub resulting_hash: [u8; 32],
}

// ── Typed Delta Payloads ────────────────────────────────────────────────────

/// Document summary metadata fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum MetadataField {
    Title = 0,
    Author = 1,
    Subject = 2,
    Keywords = 3,
    Created = 4,
    Modified = 5,
}

impl MetadataField {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Author => "author",
            Self::Subject => "subject",
            Self::Keywords => "keywords",
            Self::Created => "created",
            Self::Modified => "modified",
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Title),
            1 => Some(Self::Author),
            2 => Some(Self::Subject),
            3 => Some(Self::Keywords),
            4 => Some(Self::Created),
            5 => Some(Self::Modified),
            _ => None,
        }
    }
}

/// Granular, invertible field-level delta for a single [`CharShape`] attribute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CharShapeFieldDelta {
    Id {
        old: u16,
        new: u16,
    },
    FontIds {
        old: [u16; 7],
        new: [u16; 7],
    },
    BaseSize {
        old: HwpUnit,
        new: HwpUnit,
    },
    Bold {
        old: bool,
        new: bool,
    },
    Italic {
        old: bool,
        new: bool,
    },
    Underline {
        old: UnderlineKind,
        new: UnderlineKind,
    },
    Strikeout {
        old: bool,
        new: bool,
    },
    Outline {
        old: bool,
        new: bool,
    },
    Shadow {
        old: bool,
        new: bool,
    },
    Emboss {
        old: bool,
        new: bool,
    },
    Engrave {
        old: bool,
        new: bool,
    },
    Superscript {
        old: bool,
        new: bool,
    },
    Subscript {
        old: bool,
        new: bool,
    },
    TextColor {
        old: ColorRef,
        new: ColorRef,
    },
    ShadeColor {
        old: Option<ColorRef>,
        new: Option<ColorRef>,
    },
    RatioPercent {
        old: u16,
        new: u16,
    },
    SpacingPercent {
        old: i16,
        new: i16,
    },
    Ratios {
        old: [u8; 7],
        new: [u8; 7],
    },
    Spacings {
        old: [i8; 7],
        new: [i8; 7],
    },
    RelSizes {
        old: [u8; 7],
        new: [u8; 7],
    },
    CharOffsets {
        old: [i8; 7],
        new: [i8; 7],
    },
    UnderlineShape {
        old: BorderLineStyle,
        new: BorderLineStyle,
    },
    UnderlineColor {
        old: ColorRef,
        new: ColorRef,
    },
    OutlineType {
        old: OutlineType,
        new: OutlineType,
    },
    ShadowType {
        old: ShadowType,
        new: ShadowType,
    },
    ShadowOffsetX {
        old: i8,
        new: i8,
    },
    ShadowOffsetY {
        old: i8,
        new: i8,
    },
    ShadowColor {
        old: ColorRef,
        new: ColorRef,
    },
    StrikeoutShape {
        old: BorderLineStyle,
        new: BorderLineStyle,
    },
    StrikeoutColor {
        old: ColorRef,
        new: ColorRef,
    },
    OverlineShape {
        old: BorderLineStyle,
        new: BorderLineStyle,
    },
    OverlineColor {
        old: ColorRef,
        new: ColorRef,
    },
    SymMark {
        old: SymMark,
        new: SymMark,
    },
    UseFontSpace {
        old: bool,
        new: bool,
    },
    UseKerning {
        old: bool,
        new: bool,
    },
    BorderFillId {
        old: Option<u16>,
        new: Option<u16>,
    },
    RawAttr {
        old: u32,
        new: u32,
    },
    RawData {
        old: Option<Vec<u8>>,
        new: Option<Vec<u8>>,
    },
}

impl CharShapeFieldDelta {
    pub fn apply_to(&self, cs: &mut CharShape) {
        match self {
            Self::Id { new, .. } => cs.id = *new,
            Self::FontIds { new, .. } => cs.font_ids = *new,
            Self::BaseSize { new, .. } => cs.base_size = *new,
            Self::Bold { new, .. } => cs.bold = *new,
            Self::Italic { new, .. } => cs.italic = *new,
            Self::Underline { new, .. } => cs.underline = *new,
            Self::Strikeout { new, .. } => cs.strikeout = *new,
            Self::Outline { new, .. } => cs.outline = *new,
            Self::Shadow { new, .. } => cs.shadow = *new,
            Self::Emboss { new, .. } => cs.emboss = *new,
            Self::Engrave { new, .. } => cs.engrave = *new,
            Self::Superscript { new, .. } => cs.superscript = *new,
            Self::Subscript { new, .. } => cs.subscript = *new,
            Self::TextColor { new, .. } => cs.text_color = *new,
            Self::ShadeColor { new, .. } => cs.shade_color = *new,
            Self::RatioPercent { new, .. } => cs.ratio_percent = *new,
            Self::SpacingPercent { new, .. } => cs.spacing_percent = *new,
            Self::Ratios { new, .. } => cs.ratios = *new,
            Self::Spacings { new, .. } => cs.spacings = *new,
            Self::RelSizes { new, .. } => cs.rel_sizes = *new,
            Self::CharOffsets { new, .. } => cs.char_offsets = *new,
            Self::UnderlineShape { new, .. } => cs.underline_shape = *new,
            Self::UnderlineColor { new, .. } => cs.underline_color = *new,
            Self::OutlineType { new, .. } => cs.outline_type = *new,
            Self::ShadowType { new, .. } => cs.shadow_type = *new,
            Self::ShadowOffsetX { new, .. } => cs.shadow_offset_x = *new,
            Self::ShadowOffsetY { new, .. } => cs.shadow_offset_y = *new,
            Self::ShadowColor { new, .. } => cs.shadow_color = *new,
            Self::StrikeoutShape { new, .. } => cs.strikeout_shape = *new,
            Self::StrikeoutColor { new, .. } => cs.strikeout_color = *new,
            Self::OverlineShape { new, .. } => cs.overline_shape = *new,
            Self::OverlineColor { new, .. } => cs.overline_color = *new,
            Self::SymMark { new, .. } => cs.sym_mark = *new,
            Self::UseFontSpace { new, .. } => cs.use_font_space = *new,
            Self::UseKerning { new, .. } => cs.use_kerning = *new,
            Self::BorderFillId { new, .. } => cs.border_fill_id = *new,
            Self::RawAttr { new, .. } => cs.raw_attr = *new,
            Self::RawData { new, .. } => cs.raw_data = new.clone(),
        }
    }

    pub fn invert(&self) -> Self {
        match self {
            Self::Id { old, new } => Self::Id {
                old: *new,
                new: *old,
            },
            Self::FontIds { old, new } => Self::FontIds {
                old: *new,
                new: *old,
            },
            Self::BaseSize { old, new } => Self::BaseSize {
                old: *new,
                new: *old,
            },
            Self::Bold { old, new } => Self::Bold {
                old: *new,
                new: *old,
            },
            Self::Italic { old, new } => Self::Italic {
                old: *new,
                new: *old,
            },
            Self::Underline { old, new } => Self::Underline {
                old: *new,
                new: *old,
            },
            Self::Strikeout { old, new } => Self::Strikeout {
                old: *new,
                new: *old,
            },
            Self::Outline { old, new } => Self::Outline {
                old: *new,
                new: *old,
            },
            Self::Shadow { old, new } => Self::Shadow {
                old: *new,
                new: *old,
            },
            Self::Emboss { old, new } => Self::Emboss {
                old: *new,
                new: *old,
            },
            Self::Engrave { old, new } => Self::Engrave {
                old: *new,
                new: *old,
            },
            Self::Superscript { old, new } => Self::Superscript {
                old: *new,
                new: *old,
            },
            Self::Subscript { old, new } => Self::Subscript {
                old: *new,
                new: *old,
            },
            Self::TextColor { old, new } => Self::TextColor {
                old: *new,
                new: *old,
            },
            Self::ShadeColor { old, new } => Self::ShadeColor {
                old: *new,
                new: *old,
            },
            Self::RatioPercent { old, new } => Self::RatioPercent {
                old: *new,
                new: *old,
            },
            Self::SpacingPercent { old, new } => Self::SpacingPercent {
                old: *new,
                new: *old,
            },
            Self::Ratios { old, new } => Self::Ratios {
                old: *new,
                new: *old,
            },
            Self::Spacings { old, new } => Self::Spacings {
                old: *new,
                new: *old,
            },
            Self::RelSizes { old, new } => Self::RelSizes {
                old: *new,
                new: *old,
            },
            Self::CharOffsets { old, new } => Self::CharOffsets {
                old: *new,
                new: *old,
            },
            Self::UnderlineShape { old, new } => Self::UnderlineShape {
                old: *new,
                new: *old,
            },
            Self::UnderlineColor { old, new } => Self::UnderlineColor {
                old: *new,
                new: *old,
            },
            Self::OutlineType { old, new } => Self::OutlineType {
                old: *new,
                new: *old,
            },
            Self::ShadowType { old, new } => Self::ShadowType {
                old: *new,
                new: *old,
            },
            Self::ShadowOffsetX { old, new } => Self::ShadowOffsetX {
                old: *new,
                new: *old,
            },
            Self::ShadowOffsetY { old, new } => Self::ShadowOffsetY {
                old: *new,
                new: *old,
            },
            Self::ShadowColor { old, new } => Self::ShadowColor {
                old: *new,
                new: *old,
            },
            Self::StrikeoutShape { old, new } => Self::StrikeoutShape {
                old: *new,
                new: *old,
            },
            Self::StrikeoutColor { old, new } => Self::StrikeoutColor {
                old: *new,
                new: *old,
            },
            Self::OverlineShape { old, new } => Self::OverlineShape {
                old: *new,
                new: *old,
            },
            Self::OverlineColor { old, new } => Self::OverlineColor {
                old: *new,
                new: *old,
            },
            Self::SymMark { old, new } => Self::SymMark {
                old: *new,
                new: *old,
            },
            Self::UseFontSpace { old, new } => Self::UseFontSpace {
                old: *new,
                new: *old,
            },
            Self::UseKerning { old, new } => Self::UseKerning {
                old: *new,
                new: *old,
            },
            Self::BorderFillId { old, new } => Self::BorderFillId {
                old: *new,
                new: *old,
            },
            Self::RawAttr { old, new } => Self::RawAttr {
                old: *new,
                new: *old,
            },
            Self::RawData { old, new } => Self::RawData {
                old: new.clone(),
                new: old.clone(),
            },
        }
    }

    pub const fn field_name(&self) -> &'static str {
        match self {
            Self::Id { .. } => "id",
            Self::FontIds { .. } => "font_ids",
            Self::BaseSize { .. } => "base_size",
            Self::Bold { .. } => "bold",
            Self::Italic { .. } => "italic",
            Self::Underline { .. } => "underline",
            Self::Strikeout { .. } => "strikeout",
            Self::Outline { .. } => "outline",
            Self::Shadow { .. } => "shadow",
            Self::Emboss { .. } => "emboss",
            Self::Engrave { .. } => "engrave",
            Self::Superscript { .. } => "superscript",
            Self::Subscript { .. } => "subscript",
            Self::TextColor { .. } => "text_color",
            Self::ShadeColor { .. } => "shade_color",
            Self::RatioPercent { .. } => "ratio_percent",
            Self::SpacingPercent { .. } => "spacing_percent",
            Self::Ratios { .. } => "ratios",
            Self::Spacings { .. } => "spacings",
            Self::RelSizes { .. } => "rel_sizes",
            Self::CharOffsets { .. } => "char_offsets",
            Self::UnderlineShape { .. } => "underline_shape",
            Self::UnderlineColor { .. } => "underline_color",
            Self::OutlineType { .. } => "outline_type",
            Self::ShadowType { .. } => "shadow_type",
            Self::ShadowOffsetX { .. } => "shadow_offset_x",
            Self::ShadowOffsetY { .. } => "shadow_offset_y",
            Self::ShadowColor { .. } => "shadow_color",
            Self::StrikeoutShape { .. } => "strikeout_shape",
            Self::StrikeoutColor { .. } => "strikeout_color",
            Self::OverlineShape { .. } => "overline_shape",
            Self::OverlineColor { .. } => "overline_color",
            Self::SymMark { .. } => "sym_mark",
            Self::UseFontSpace { .. } => "use_font_space",
            Self::UseKerning { .. } => "use_kerning",
            Self::BorderFillId { .. } => "border_fill_id",
            Self::RawAttr { .. } => "raw_attr",
            Self::RawData { .. } => "raw_data",
        }
    }
}

/// Extract exact field-level deltas between two [`CharShape`]s.
pub fn diff_char_shape_fields(old: &CharShape, new: &CharShape) -> Vec<CharShapeFieldDelta> {
    let mut out = Vec::new();
    if old.id != new.id {
        out.push(CharShapeFieldDelta::Id {
            old: old.id,
            new: new.id,
        });
    }
    if old.font_ids != new.font_ids {
        out.push(CharShapeFieldDelta::FontIds {
            old: old.font_ids,
            new: new.font_ids,
        });
    }
    if old.base_size != new.base_size {
        out.push(CharShapeFieldDelta::BaseSize {
            old: old.base_size,
            new: new.base_size,
        });
    }
    if old.bold != new.bold {
        out.push(CharShapeFieldDelta::Bold {
            old: old.bold,
            new: new.bold,
        });
    }
    if old.italic != new.italic {
        out.push(CharShapeFieldDelta::Italic {
            old: old.italic,
            new: new.italic,
        });
    }
    if old.underline != new.underline {
        out.push(CharShapeFieldDelta::Underline {
            old: old.underline,
            new: new.underline,
        });
    }
    if old.strikeout != new.strikeout {
        out.push(CharShapeFieldDelta::Strikeout {
            old: old.strikeout,
            new: new.strikeout,
        });
    }
    if old.outline != new.outline {
        out.push(CharShapeFieldDelta::Outline {
            old: old.outline,
            new: new.outline,
        });
    }
    if old.shadow != new.shadow {
        out.push(CharShapeFieldDelta::Shadow {
            old: old.shadow,
            new: new.shadow,
        });
    }
    if old.emboss != new.emboss {
        out.push(CharShapeFieldDelta::Emboss {
            old: old.emboss,
            new: new.emboss,
        });
    }
    if old.engrave != new.engrave {
        out.push(CharShapeFieldDelta::Engrave {
            old: old.engrave,
            new: new.engrave,
        });
    }
    if old.superscript != new.superscript {
        out.push(CharShapeFieldDelta::Superscript {
            old: old.superscript,
            new: new.superscript,
        });
    }
    if old.subscript != new.subscript {
        out.push(CharShapeFieldDelta::Subscript {
            old: old.subscript,
            new: new.subscript,
        });
    }
    if old.text_color != new.text_color {
        out.push(CharShapeFieldDelta::TextColor {
            old: old.text_color,
            new: new.text_color,
        });
    }
    if old.shade_color != new.shade_color {
        out.push(CharShapeFieldDelta::ShadeColor {
            old: old.shade_color,
            new: new.shade_color,
        });
    }
    if old.ratio_percent != new.ratio_percent {
        out.push(CharShapeFieldDelta::RatioPercent {
            old: old.ratio_percent,
            new: new.ratio_percent,
        });
    }
    if old.spacing_percent != new.spacing_percent {
        out.push(CharShapeFieldDelta::SpacingPercent {
            old: old.spacing_percent,
            new: new.spacing_percent,
        });
    }
    if old.ratios != new.ratios {
        out.push(CharShapeFieldDelta::Ratios {
            old: old.ratios,
            new: new.ratios,
        });
    }
    if old.spacings != new.spacings {
        out.push(CharShapeFieldDelta::Spacings {
            old: old.spacings,
            new: new.spacings,
        });
    }
    if old.rel_sizes != new.rel_sizes {
        out.push(CharShapeFieldDelta::RelSizes {
            old: old.rel_sizes,
            new: new.rel_sizes,
        });
    }
    if old.char_offsets != new.char_offsets {
        out.push(CharShapeFieldDelta::CharOffsets {
            old: old.char_offsets,
            new: new.char_offsets,
        });
    }
    if old.underline_shape != new.underline_shape {
        out.push(CharShapeFieldDelta::UnderlineShape {
            old: old.underline_shape,
            new: new.underline_shape,
        });
    }
    if old.underline_color != new.underline_color {
        out.push(CharShapeFieldDelta::UnderlineColor {
            old: old.underline_color,
            new: new.underline_color,
        });
    }
    if old.outline_type != new.outline_type {
        out.push(CharShapeFieldDelta::OutlineType {
            old: old.outline_type,
            new: new.outline_type,
        });
    }
    if old.shadow_type != new.shadow_type {
        out.push(CharShapeFieldDelta::ShadowType {
            old: old.shadow_type,
            new: new.shadow_type,
        });
    }
    if old.shadow_offset_x != new.shadow_offset_x {
        out.push(CharShapeFieldDelta::ShadowOffsetX {
            old: old.shadow_offset_x,
            new: new.shadow_offset_x,
        });
    }
    if old.shadow_offset_y != new.shadow_offset_y {
        out.push(CharShapeFieldDelta::ShadowOffsetY {
            old: old.shadow_offset_y,
            new: new.shadow_offset_y,
        });
    }
    if old.shadow_color != new.shadow_color {
        out.push(CharShapeFieldDelta::ShadowColor {
            old: old.shadow_color,
            new: new.shadow_color,
        });
    }
    if old.strikeout_shape != new.strikeout_shape {
        out.push(CharShapeFieldDelta::StrikeoutShape {
            old: old.strikeout_shape,
            new: new.strikeout_shape,
        });
    }
    if old.strikeout_color != new.strikeout_color {
        out.push(CharShapeFieldDelta::StrikeoutColor {
            old: old.strikeout_color,
            new: new.strikeout_color,
        });
    }
    if old.overline_shape != new.overline_shape {
        out.push(CharShapeFieldDelta::OverlineShape {
            old: old.overline_shape,
            new: new.overline_shape,
        });
    }
    if old.overline_color != new.overline_color {
        out.push(CharShapeFieldDelta::OverlineColor {
            old: old.overline_color,
            new: new.overline_color,
        });
    }
    if old.sym_mark != new.sym_mark {
        out.push(CharShapeFieldDelta::SymMark {
            old: old.sym_mark,
            new: new.sym_mark,
        });
    }
    if old.use_font_space != new.use_font_space {
        out.push(CharShapeFieldDelta::UseFontSpace {
            old: old.use_font_space,
            new: new.use_font_space,
        });
    }
    if old.use_kerning != new.use_kerning {
        out.push(CharShapeFieldDelta::UseKerning {
            old: old.use_kerning,
            new: new.use_kerning,
        });
    }
    if old.border_fill_id != new.border_fill_id {
        out.push(CharShapeFieldDelta::BorderFillId {
            old: old.border_fill_id,
            new: new.border_fill_id,
        });
    }
    if old.raw_attr != new.raw_attr {
        out.push(CharShapeFieldDelta::RawAttr {
            old: old.raw_attr,
            new: new.raw_attr,
        });
    }
    if old.raw_data != new.raw_data {
        out.push(CharShapeFieldDelta::RawData {
            old: old.raw_data.clone(),
            new: new.raw_data.clone(),
        });
    }
    out
}

/// Granular, invertible field-level delta for a single [`ParaShape`] attribute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParaShapeFieldDelta {
    Id {
        old: u16,
        new: u16,
    },
    Alignment {
        old: Alignment,
        new: Alignment,
    },
    MarginLeft {
        old: HwpUnit,
        new: HwpUnit,
    },
    MarginRight {
        old: HwpUnit,
        new: HwpUnit,
    },
    Indent {
        old: HwpUnit,
        new: HwpUnit,
    },
    SpaceBefore {
        old: HwpUnit,
        new: HwpUnit,
    },
    SpaceAfter {
        old: HwpUnit,
        new: HwpUnit,
    },
    LineSpacingKind {
        old: LineSpacingKind,
        new: LineSpacingKind,
    },
    LineSpacingValue {
        old: i32,
        new: i32,
    },
    TabDefId {
        old: u16,
        new: u16,
    },
    BorderFillId {
        old: u16,
        new: u16,
    },
    HeadingKind {
        old: HeadingKind,
        new: HeadingKind,
    },
    HeadingId {
        old: u16,
        new: u16,
    },
    HeadingLevel {
        old: u8,
        new: u8,
    },
    KeepWithNext {
        old: bool,
        new: bool,
    },
    KeepLinesTogether {
        old: bool,
        new: bool,
    },
    PageBreakBefore {
        old: bool,
        new: bool,
    },
    BreakLatinWord {
        old: BreakLatinWord,
        new: BreakLatinWord,
    },
    BreakNonLatinWord {
        old: BreakNonLatinWord,
        new: BreakNonLatinWord,
    },
    WidowOrphan {
        old: bool,
        new: bool,
    },
    AutoSpaceEaEn {
        old: bool,
        new: bool,
    },
    AutoSpaceEaNum {
        old: bool,
        new: bool,
    },
    Condense {
        old: u8,
        new: u8,
    },
    SnapToGrid {
        old: bool,
        new: bool,
    },
    FontLineHeight {
        old: bool,
        new: bool,
    },
    SingleLine {
        old: bool,
        new: bool,
    },
    SuppressLineNumbers {
        old: bool,
        new: bool,
    },
    VerticalAlign {
        old: ParaVerticalAlign,
        new: ParaVerticalAlign,
    },
    BorderSpacing {
        old: Margins,
        new: Margins,
    },
    BorderConnect {
        old: bool,
        new: bool,
    },
    BorderIgnoreMargin {
        old: bool,
        new: bool,
    },
    UnitProvenance {
        old: Option<HwpUnitCharProvenance>,
        new: Option<HwpUnitCharProvenance>,
    },
    RawAttrs {
        old: (u32, u32, u32),
        new: (u32, u32, u32),
    },
    RawData {
        old: Option<Vec<u8>>,
        new: Option<Vec<u8>>,
    },
}

impl ParaShapeFieldDelta {
    pub fn apply_to(&self, ps: &mut ParaShape) {
        match self {
            Self::Id { new, .. } => ps.id = *new,
            Self::Alignment { new, .. } => ps.alignment = *new,
            Self::MarginLeft { new, .. } => ps.margin_left = *new,
            Self::MarginRight { new, .. } => ps.margin_right = *new,
            Self::Indent { new, .. } => ps.indent = *new,
            Self::SpaceBefore { new, .. } => ps.space_before = *new,
            Self::SpaceAfter { new, .. } => ps.space_after = *new,
            Self::LineSpacingKind { new, .. } => ps.line_spacing_kind = *new,
            Self::LineSpacingValue { new, .. } => ps.line_spacing_value = *new,
            Self::TabDefId { new, .. } => ps.tab_def_id = *new,
            Self::BorderFillId { new, .. } => ps.border_fill_id = *new,
            Self::HeadingKind { new, .. } => ps.heading_kind = *new,
            Self::HeadingId { new, .. } => ps.heading_id = *new,
            Self::HeadingLevel { new, .. } => ps.heading_level = *new,
            Self::KeepWithNext { new, .. } => ps.keep_with_next = *new,
            Self::KeepLinesTogether { new, .. } => ps.keep_lines_together = *new,
            Self::PageBreakBefore { new, .. } => ps.page_break_before = *new,
            Self::BreakLatinWord { new, .. } => ps.break_latin_word = *new,
            Self::BreakNonLatinWord { new, .. } => ps.break_non_latin_word = *new,
            Self::WidowOrphan { new, .. } => ps.widow_orphan = *new,
            Self::AutoSpaceEaEn { new, .. } => ps.auto_space_ea_en = *new,
            Self::AutoSpaceEaNum { new, .. } => ps.auto_space_ea_num = *new,
            Self::Condense { new, .. } => ps.condense = *new,
            Self::SnapToGrid { new, .. } => ps.snap_to_grid = *new,
            Self::FontLineHeight { new, .. } => ps.font_line_height = *new,
            Self::SingleLine { new, .. } => ps.single_line = *new,
            Self::SuppressLineNumbers { new, .. } => ps.suppress_line_numbers = *new,
            Self::VerticalAlign { new, .. } => ps.vertical_align = *new,
            Self::BorderSpacing { new, .. } => ps.border_spacing = *new,
            Self::BorderConnect { new, .. } => ps.border_connect = *new,
            Self::BorderIgnoreMargin { new, .. } => ps.border_ignore_margin = *new,
            Self::UnitProvenance { new, .. } => ps.unit_provenance = *new,
            Self::RawAttrs { new, .. } => ps.raw_attrs = *new,
            Self::RawData { new, .. } => ps.raw_data = new.clone(),
        }
    }

    pub fn invert(&self) -> Self {
        match self {
            Self::Id { old, new } => Self::Id {
                old: *new,
                new: *old,
            },
            Self::Alignment { old, new } => Self::Alignment {
                old: *new,
                new: *old,
            },
            Self::MarginLeft { old, new } => Self::MarginLeft {
                old: *new,
                new: *old,
            },
            Self::MarginRight { old, new } => Self::MarginRight {
                old: *new,
                new: *old,
            },
            Self::Indent { old, new } => Self::Indent {
                old: *new,
                new: *old,
            },
            Self::SpaceBefore { old, new } => Self::SpaceBefore {
                old: *new,
                new: *old,
            },
            Self::SpaceAfter { old, new } => Self::SpaceAfter {
                old: *new,
                new: *old,
            },
            Self::LineSpacingKind { old, new } => Self::LineSpacingKind {
                old: *new,
                new: *old,
            },
            Self::LineSpacingValue { old, new } => Self::LineSpacingValue {
                old: *new,
                new: *old,
            },
            Self::TabDefId { old, new } => Self::TabDefId {
                old: *new,
                new: *old,
            },
            Self::BorderFillId { old, new } => Self::BorderFillId {
                old: *new,
                new: *old,
            },
            Self::HeadingKind { old, new } => Self::HeadingKind {
                old: *new,
                new: *old,
            },
            Self::HeadingId { old, new } => Self::HeadingId {
                old: *new,
                new: *old,
            },
            Self::HeadingLevel { old, new } => Self::HeadingLevel {
                old: *new,
                new: *old,
            },
            Self::KeepWithNext { old, new } => Self::KeepWithNext {
                old: *new,
                new: *old,
            },
            Self::KeepLinesTogether { old, new } => Self::KeepLinesTogether {
                old: *new,
                new: *old,
            },
            Self::PageBreakBefore { old, new } => Self::PageBreakBefore {
                old: *new,
                new: *old,
            },
            Self::BreakLatinWord { old, new } => Self::BreakLatinWord {
                old: *new,
                new: *old,
            },
            Self::BreakNonLatinWord { old, new } => Self::BreakNonLatinWord {
                old: *new,
                new: *old,
            },
            Self::WidowOrphan { old, new } => Self::WidowOrphan {
                old: *new,
                new: *old,
            },
            Self::AutoSpaceEaEn { old, new } => Self::AutoSpaceEaEn {
                old: *new,
                new: *old,
            },
            Self::AutoSpaceEaNum { old, new } => Self::AutoSpaceEaNum {
                old: *new,
                new: *old,
            },
            Self::Condense { old, new } => Self::Condense {
                old: *new,
                new: *old,
            },
            Self::SnapToGrid { old, new } => Self::SnapToGrid {
                old: *new,
                new: *old,
            },
            Self::FontLineHeight { old, new } => Self::FontLineHeight {
                old: *new,
                new: *old,
            },
            Self::SingleLine { old, new } => Self::SingleLine {
                old: *new,
                new: *old,
            },
            Self::SuppressLineNumbers { old, new } => Self::SuppressLineNumbers {
                old: *new,
                new: *old,
            },
            Self::VerticalAlign { old, new } => Self::VerticalAlign {
                old: *new,
                new: *old,
            },
            Self::BorderSpacing { old, new } => Self::BorderSpacing {
                old: *new,
                new: *old,
            },
            Self::BorderConnect { old, new } => Self::BorderConnect {
                old: *new,
                new: *old,
            },
            Self::BorderIgnoreMargin { old, new } => Self::BorderIgnoreMargin {
                old: *new,
                new: *old,
            },
            Self::UnitProvenance { old, new } => Self::UnitProvenance {
                old: *new,
                new: *old,
            },
            Self::RawAttrs { old, new } => Self::RawAttrs {
                old: *new,
                new: *old,
            },
            Self::RawData { old, new } => Self::RawData {
                old: new.clone(),
                new: old.clone(),
            },
        }
    }

    pub const fn field_name(&self) -> &'static str {
        match self {
            Self::Id { .. } => "id",
            Self::Alignment { .. } => "alignment",
            Self::MarginLeft { .. } => "margin_left",
            Self::MarginRight { .. } => "margin_right",
            Self::Indent { .. } => "indent",
            Self::SpaceBefore { .. } => "space_before",
            Self::SpaceAfter { .. } => "space_after",
            Self::LineSpacingKind { .. } => "line_spacing_kind",
            Self::LineSpacingValue { .. } => "line_spacing_value",
            Self::TabDefId { .. } => "tab_def_id",
            Self::BorderFillId { .. } => "border_fill_id",
            Self::HeadingKind { .. } => "heading_kind",
            Self::HeadingId { .. } => "heading_id",
            Self::HeadingLevel { .. } => "heading_level",
            Self::KeepWithNext { .. } => "keep_with_next",
            Self::KeepLinesTogether { .. } => "keep_lines_together",
            Self::PageBreakBefore { .. } => "page_break_before",
            Self::BreakLatinWord { .. } => "break_latin_word",
            Self::BreakNonLatinWord { .. } => "break_non_latin_word",
            Self::WidowOrphan { .. } => "widow_orphan",
            Self::AutoSpaceEaEn { .. } => "auto_space_ea_en",
            Self::AutoSpaceEaNum { .. } => "auto_space_ea_num",
            Self::Condense { .. } => "condense",
            Self::SnapToGrid { .. } => "snap_to_grid",
            Self::FontLineHeight { .. } => "font_line_height",
            Self::SingleLine { .. } => "single_line",
            Self::SuppressLineNumbers { .. } => "suppress_line_numbers",
            Self::VerticalAlign { .. } => "vertical_align",
            Self::BorderSpacing { .. } => "border_spacing",
            Self::BorderConnect { .. } => "border_connect",
            Self::BorderIgnoreMargin { .. } => "border_ignore_margin",
            Self::UnitProvenance { .. } => "unit_provenance",
            Self::RawAttrs { .. } => "raw_attrs",
            Self::RawData { .. } => "raw_data",
        }
    }
}

/// Extract exact field-level deltas between two [`ParaShape`]s.
pub fn diff_para_shape_fields(old: &ParaShape, new: &ParaShape) -> Vec<ParaShapeFieldDelta> {
    let mut out = Vec::new();
    if old.id != new.id {
        out.push(ParaShapeFieldDelta::Id {
            old: old.id,
            new: new.id,
        });
    }
    if old.alignment != new.alignment {
        out.push(ParaShapeFieldDelta::Alignment {
            old: old.alignment,
            new: new.alignment,
        });
    }
    if old.margin_left != new.margin_left {
        out.push(ParaShapeFieldDelta::MarginLeft {
            old: old.margin_left,
            new: new.margin_left,
        });
    }
    if old.margin_right != new.margin_right {
        out.push(ParaShapeFieldDelta::MarginRight {
            old: old.margin_right,
            new: new.margin_right,
        });
    }
    if old.indent != new.indent {
        out.push(ParaShapeFieldDelta::Indent {
            old: old.indent,
            new: new.indent,
        });
    }
    if old.space_before != new.space_before {
        out.push(ParaShapeFieldDelta::SpaceBefore {
            old: old.space_before,
            new: new.space_before,
        });
    }
    if old.space_after != new.space_after {
        out.push(ParaShapeFieldDelta::SpaceAfter {
            old: old.space_after,
            new: new.space_after,
        });
    }
    if old.line_spacing_kind != new.line_spacing_kind {
        out.push(ParaShapeFieldDelta::LineSpacingKind {
            old: old.line_spacing_kind,
            new: new.line_spacing_kind,
        });
    }
    if old.line_spacing_value != new.line_spacing_value {
        out.push(ParaShapeFieldDelta::LineSpacingValue {
            old: old.line_spacing_value,
            new: new.line_spacing_value,
        });
    }
    if old.tab_def_id != new.tab_def_id {
        out.push(ParaShapeFieldDelta::TabDefId {
            old: old.tab_def_id,
            new: new.tab_def_id,
        });
    }
    if old.border_fill_id != new.border_fill_id {
        out.push(ParaShapeFieldDelta::BorderFillId {
            old: old.border_fill_id,
            new: new.border_fill_id,
        });
    }
    if old.heading_kind != new.heading_kind {
        out.push(ParaShapeFieldDelta::HeadingKind {
            old: old.heading_kind,
            new: new.heading_kind,
        });
    }
    if old.heading_id != new.heading_id {
        out.push(ParaShapeFieldDelta::HeadingId {
            old: old.heading_id,
            new: new.heading_id,
        });
    }
    if old.heading_level != new.heading_level {
        out.push(ParaShapeFieldDelta::HeadingLevel {
            old: old.heading_level,
            new: new.heading_level,
        });
    }
    if old.keep_with_next != new.keep_with_next {
        out.push(ParaShapeFieldDelta::KeepWithNext {
            old: old.keep_with_next,
            new: new.keep_with_next,
        });
    }
    if old.keep_lines_together != new.keep_lines_together {
        out.push(ParaShapeFieldDelta::KeepLinesTogether {
            old: old.keep_lines_together,
            new: new.keep_lines_together,
        });
    }
    if old.page_break_before != new.page_break_before {
        out.push(ParaShapeFieldDelta::PageBreakBefore {
            old: old.page_break_before,
            new: new.page_break_before,
        });
    }
    if old.break_latin_word != new.break_latin_word {
        out.push(ParaShapeFieldDelta::BreakLatinWord {
            old: old.break_latin_word,
            new: new.break_latin_word,
        });
    }
    if old.break_non_latin_word != new.break_non_latin_word {
        out.push(ParaShapeFieldDelta::BreakNonLatinWord {
            old: old.break_non_latin_word,
            new: new.break_non_latin_word,
        });
    }
    if old.widow_orphan != new.widow_orphan {
        out.push(ParaShapeFieldDelta::WidowOrphan {
            old: old.widow_orphan,
            new: new.widow_orphan,
        });
    }
    if old.auto_space_ea_en != new.auto_space_ea_en {
        out.push(ParaShapeFieldDelta::AutoSpaceEaEn {
            old: old.auto_space_ea_en,
            new: new.auto_space_ea_en,
        });
    }
    if old.auto_space_ea_num != new.auto_space_ea_num {
        out.push(ParaShapeFieldDelta::AutoSpaceEaNum {
            old: old.auto_space_ea_num,
            new: new.auto_space_ea_num,
        });
    }
    if old.condense != new.condense {
        out.push(ParaShapeFieldDelta::Condense {
            old: old.condense,
            new: new.condense,
        });
    }
    if old.snap_to_grid != new.snap_to_grid {
        out.push(ParaShapeFieldDelta::SnapToGrid {
            old: old.snap_to_grid,
            new: new.snap_to_grid,
        });
    }
    if old.font_line_height != new.font_line_height {
        out.push(ParaShapeFieldDelta::FontLineHeight {
            old: old.font_line_height,
            new: new.font_line_height,
        });
    }
    if old.single_line != new.single_line {
        out.push(ParaShapeFieldDelta::SingleLine {
            old: old.single_line,
            new: new.single_line,
        });
    }
    if old.suppress_line_numbers != new.suppress_line_numbers {
        out.push(ParaShapeFieldDelta::SuppressLineNumbers {
            old: old.suppress_line_numbers,
            new: new.suppress_line_numbers,
        });
    }
    if old.vertical_align != new.vertical_align {
        out.push(ParaShapeFieldDelta::VerticalAlign {
            old: old.vertical_align,
            new: new.vertical_align,
        });
    }
    if old.border_spacing != new.border_spacing {
        out.push(ParaShapeFieldDelta::BorderSpacing {
            old: old.border_spacing,
            new: new.border_spacing,
        });
    }
    if old.border_connect != new.border_connect {
        out.push(ParaShapeFieldDelta::BorderConnect {
            old: old.border_connect,
            new: new.border_connect,
        });
    }
    if old.border_ignore_margin != new.border_ignore_margin {
        out.push(ParaShapeFieldDelta::BorderIgnoreMargin {
            old: old.border_ignore_margin,
            new: new.border_ignore_margin,
        });
    }
    if old.unit_provenance != new.unit_provenance {
        out.push(ParaShapeFieldDelta::UnitProvenance {
            old: old.unit_provenance,
            new: new.unit_provenance,
        });
    }
    if old.raw_attrs != new.raw_attrs {
        out.push(ParaShapeFieldDelta::RawAttrs {
            old: old.raw_attrs,
            new: new.raw_attrs,
        });
    }
    if old.raw_data != new.raw_data {
        out.push(ParaShapeFieldDelta::RawData {
            old: old.raw_data.clone(),
            new: new.raw_data.clone(),
        });
    }
    out
}

/// Snapshot of non-row structural properties of a [`Table`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TablePropsSnapshot {
    pub id: u32,
    pub row_count: u16,
    pub col_count: u16,
    pub width: HwpUnit,
    pub height: HwpUnit,
    pub cell_spacing: HwpUnit,
    pub page_break: TablePageBreak,
    pub repeat_header: bool,
    pub treat_as_char: bool,
    pub wrap_mode: TextWrapMode,
    pub outer_margin: Margins,
    pub border_fill_id: u16,
}

impl TablePropsSnapshot {
    pub fn from_table(t: &Table) -> Self {
        Self {
            id: t.id,
            row_count: t.row_count,
            col_count: t.col_count,
            width: t.width,
            height: t.height,
            cell_spacing: t.cell_spacing,
            page_break: t.page_break,
            repeat_header: t.repeat_header,
            treat_as_char: t.treat_as_char,
            wrap_mode: t.wrap_mode,
            outer_margin: t.outer_margin,
            border_fill_id: t.border_fill_id,
        }
    }

    pub fn apply_to(&self, t: &mut Table) {
        t.id = self.id;
        t.row_count = self.row_count;
        t.col_count = self.col_count;
        t.width = self.width;
        t.height = self.height;
        t.cell_spacing = self.cell_spacing;
        t.page_break = self.page_break;
        t.repeat_header = self.repeat_header;
        t.treat_as_char = self.treat_as_char;
        t.wrap_mode = self.wrap_mode;
        t.outer_margin = self.outer_margin;
        t.border_fill_id = self.border_fill_id;
    }
}

/// Boxed payload for paragraph-level attribute changes (keeps [`PatchOp`] compact).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParagraphAttrsDelta {
    pub old_id: u32,
    pub new_id: u32,
    pub old_para_shape_id: u16,
    pub new_para_shape_id: u16,
    pub old_style_id: u16,
    pub new_style_id: u16,
    pub old_page_break: bool,
    pub new_page_break: bool,
    pub old_column_break: bool,
    pub new_column_break: bool,
    pub old_line_segs: Vec<LineSeg>,
    pub new_line_segs: Vec<LineSeg>,
}

impl ParagraphAttrsDelta {
    pub fn invert(&self) -> Self {
        Self {
            old_id: self.new_id,
            new_id: self.old_id,
            old_para_shape_id: self.new_para_shape_id,
            new_para_shape_id: self.old_para_shape_id,
            old_style_id: self.new_style_id,
            new_style_id: self.old_style_id,
            old_page_break: self.new_page_break,
            new_page_break: self.old_page_break,
            old_column_break: self.new_column_break,
            new_column_break: self.old_column_break,
            old_line_segs: self.new_line_segs.clone(),
            new_line_segs: self.old_line_segs.clone(),
        }
    }
}

/// Boxed payload for section page-setup / column / writing-mode deltas.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SectionPageSetupDelta {
    pub old_index: usize,
    pub new_index: usize,
    pub old_page_def: PageDef,
    pub new_page_def: PageDef,
    pub old_column_def: ColumnDef,
    pub new_column_def: ColumnDef,
    pub old_vertical_mode: VerticalTextMode,
    pub new_vertical_mode: VerticalTextMode,
}

impl SectionPageSetupDelta {
    pub fn invert(&self) -> Self {
        Self {
            old_index: self.new_index,
            new_index: self.old_index,
            old_page_def: self.new_page_def,
            new_page_def: self.old_page_def,
            old_column_def: self.new_column_def,
            new_column_def: self.old_column_def,
            old_vertical_mode: self.new_vertical_mode,
            new_vertical_mode: self.old_vertical_mode,
        }
    }
}

/// Boxed payload for section header / footer / master-page updates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SectionFurnitureDelta {
    pub old_headers: Vec<HeaderFooter>,
    pub new_headers: Vec<HeaderFooter>,
    pub old_footers: Vec<HeaderFooter>,
    pub new_footers: Vec<HeaderFooter>,
    pub old_master_pages: Vec<MasterPage>,
    pub new_master_pages: Vec<MasterPage>,
}

impl SectionFurnitureDelta {
    pub fn invert(&self) -> Self {
        Self {
            old_headers: self.new_headers.clone(),
            new_headers: self.old_headers.clone(),
            old_footers: self.new_footers.clone(),
            new_footers: self.old_footers.clone(),
            old_master_pages: self.new_master_pages.clone(),
            new_master_pages: self.old_master_pages.clone(),
        }
    }
}

// ── PatchOp & DocPatch ──────────────────────────────────────────────────────

/// Typed, strictly invertible structural AST edit operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PatchOp {
    // ── Document Header & Metadata ──
    SetDocumentFormat {
        old: DocumentFormat,
        new: DocumentFormat,
    },
    SetDocumentVersion {
        old: DocumentVersion,
        new: DocumentVersion,
    },
    UpdateMetadataField {
        field: MetadataField,
        old_value: String,
        new_value: String,
    },
    SetUnsupportedElements {
        old: Vec<String>,
        new: Vec<String>,
    },

    // ── DocInfo Stylesheet & Resources ──
    UpsertFont {
        index: usize,
        old: Option<Box<FontFace>>,
        new: Option<Box<FontFace>>,
    },
    UpsertCharShape {
        index: usize,
        old: Option<Box<CharShape>>,
        new: Option<Box<CharShape>>,
    },
    PatchCharShapeFields {
        index: usize,
        changes: Vec<CharShapeFieldDelta>,
    },
    UpsertParaShape {
        index: usize,
        old: Option<Box<ParaShape>>,
        new: Option<Box<ParaShape>>,
    },
    PatchParaShapeFields {
        index: usize,
        changes: Vec<ParaShapeFieldDelta>,
    },
    UpsertBorderFill {
        index: usize,
        old: Option<Box<BorderFill>>,
        new: Option<Box<BorderFill>>,
    },
    UpsertStyleDef {
        index: usize,
        old: Option<Box<StyleDef>>,
        new: Option<Box<StyleDef>>,
    },
    UpsertTabDef {
        index: usize,
        old: Option<Box<TabDef>>,
        new: Option<Box<TabDef>>,
    },
    UpsertNumberingDef {
        index: usize,
        old: Option<Box<NumberingDef>>,
        new: Option<Box<NumberingDef>>,
    },
    UpsertBulletDef {
        index: usize,
        old: Option<Box<BulletDef>>,
        new: Option<Box<BulletDef>>,
    },
    UpsertBinData {
        index: usize,
        old: Option<Box<BinDataItem>>,
        new: Option<Box<BinDataItem>>,
    },

    // ── Section Structure & Page Setup ──
    InsertSection {
        section_idx: usize,
        section: Box<Section>,
    },
    DeleteSection {
        section_idx: usize,
        section: Box<Section>,
    },
    UpdateSectionPageSetup {
        section_idx: usize,
        delta: Box<SectionPageSetupDelta>,
    },
    UpdateSectionFurniture {
        section_idx: usize,
        delta: Box<SectionFurnitureDelta>,
    },

    // ── Paragraph Operations ──
    InsertParagraph {
        section_idx: usize,
        para_idx: usize,
        paragraph: Box<Paragraph>,
    },
    DeleteParagraph {
        section_idx: usize,
        para_idx: usize,
        paragraph: Box<Paragraph>,
    },
    MoveParagraph {
        section_idx: usize,
        from_idx: usize,
        to_idx: usize,
    },
    ReplaceParagraph {
        section_idx: usize,
        para_idx: usize,
        old: Box<Paragraph>,
        new: Box<Paragraph>,
    },
    UpdateParagraphAttrs {
        section_idx: usize,
        para_idx: usize,
        delta: Box<ParagraphAttrsDelta>,
    },

    // ── Run-Level Text & Style Operations ──
    InsertRun {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        run: Box<Run>,
    },
    DeleteRun {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        run: Box<Run>,
    },
    ReplaceRun {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        old: Box<Run>,
        new: Box<Run>,
    },
    EditRunText {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        byte_offset: usize,
        old_text: String,
        new_text: String,
    },
    SetRunCharShape {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        old_char_shape_id: u16,
        new_char_shape_id: u16,
    },

    // ── Table Row / Column / Cell / Merge Operations ──
    UpdateTableProps {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        old: Box<TablePropsSnapshot>,
        new: Box<TablePropsSnapshot>,
    },
    InsertTableRow {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        row_idx: usize,
        row: Box<TableRow>,
    },
    DeleteTableRow {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        row_idx: usize,
        row: Box<TableRow>,
    },
    MoveTableRow {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        from_row: usize,
        to_row: usize,
    },
    InsertTableCol {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        col_idx: usize,
        cells: Vec<TableCell>,
    },
    DeleteTableCol {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        col_idx: usize,
        cells: Vec<TableCell>,
    },
    UpdateTableCell {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        row_idx: usize,
        cell_idx: usize,
        old: Box<TableCell>,
        new: Box<TableCell>,
    },
    SetTableCellSpan {
        section_idx: usize,
        para_idx: usize,
        run_idx: usize,
        row_idx: usize,
        cell_idx: usize,
        old_col_span: u16,
        new_col_span: u16,
        old_row_span: u16,
        new_row_span: u16,
    },
}

/// Complete, self-verifying operational semantic document patch (`H2MP`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocPatch {
    pub schema_version: u16,
    /// Exact SHA-256 revision hash of the base (pre-image) [`Document`].
    pub base_hash: [u8; 32],
    /// Exact SHA-256 revision hash of the target (post-image) [`Document`].
    pub target_hash: [u8; 32],
    /// Semantic fingerprint SHA-256 of the base [`Document`].
    pub base_semantic_hash: [u8; 32],
    /// Semantic fingerprint SHA-256 of the target [`Document`].
    pub target_semantic_hash: [u8; 32],
    /// Optional human-readable summary description.
    pub description: String,
    /// Ordered sequence of invertible structural operations.
    pub ops: Vec<PatchOp>,
    /// Aggregated diff statistics.
    pub stats: DiffStats,
}

impl DocPatch {
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn base_hash_hex(&self) -> String {
        hash_to_hex(&self.base_hash)
    }

    pub fn target_hash_hex(&self) -> String {
        hash_to_hex(&self.target_hash)
    }
}

// ── Exact Structural Hashing & Equality ─────────────────────────────────────

/// Format a 32-byte SHA-256 digest as lowercase 64-character hex.
pub fn hash_to_hex(digest: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for &b in digest {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Compute an exact, deterministic SHA-256 revision hash covering every AST field of [`Document`].
///
/// Guarantees `document_revision_hash(&a) == document_revision_hash(&b)` whenever
/// [`documents_structurally_equal`] is `true`, and detects any revision drift before patch application.
pub fn document_revision_hash(doc: &Document) -> [u8; 32] {
    let mut h = HashBuffer::with_capacity(2048);
    feed_document_exact(&mut h, doc);
    h.finish_sha256()
}

fn feed_document_exact(h: &mut HashBuffer, doc: &Document) {
    h.push_bytes(b"H2DOC1");
    let fmt: u8 = match doc.format {
        DocumentFormat::Hwp5 => 0,
        DocumentFormat::Hwp3 => 1,
        DocumentFormat::Hwpx => 2,
        DocumentFormat::Hml => 3,
        DocumentFormat::Synthetic => 4,
    };
    h.push_u8(fmt);
    h.push_bytes(&[
        doc.version.major,
        doc.version.minor,
        doc.version.build,
        doc.version.revision,
    ]);
    feed_summary(h, &doc.summary);
    feed_doc_info_exact(h, &doc.doc_info);
    h.push_u32(doc.sections.len() as u32);
    for sec in &doc.sections {
        feed_section_exact(h, sec);
    }
    h.push_u32(doc.unsupported_elements.len() as u32);
    for item in &doc.unsupported_elements {
        h.push_str(item);
    }
}

fn feed_summary(h: &mut HashBuffer, s: &DocumentSummary) {
    h.push_str(&s.title);
    h.push_str(&s.author);
    h.push_str(&s.subject);
    h.push_str(&s.keywords);
    h.push_str(&s.created);
    h.push_str(&s.modified);
}

fn feed_opt_str(h: &mut HashBuffer, s: &Option<String>) {
    match s {
        Some(v) => {
            h.push_u8(1);
            h.push_str(v);
        }
        None => h.push_u8(0),
    }
}

fn feed_opt_bytes(h: &mut HashBuffer, b: &Option<Vec<u8>>) {
    match b {
        Some(v) => {
            h.push_u8(1);
            h.push_u32(v.len() as u32);
            h.push_bytes(v);
        }
        None => h.push_u8(0),
    }
}

fn feed_font_face(h: &mut HashBuffer, f: &FontFace) {
    h.push_u16(f.id);
    h.push_str(&f.name);
    feed_opt_str(h, &f.alternate);
    h.push_str(&f.default_fallback);
    h.push_u8(f.script as u8);
    h.push_u8(f.font_type.to_hwp5());
    match f.alt_font_type {
        Some(t) => {
            h.push_u8(1);
            h.push_u8(t.to_hwp5());
        }
        None => h.push_u8(0),
    }
    match f.panose {
        Some(p) => {
            h.push_u8(1);
            h.push_bytes(&p.to_bytes());
        }
        None => h.push_u8(0),
    }
    match &f.subst_font {
        Some(sf) => {
            h.push_u8(1);
            h.push_str(&sf.face);
            h.push_u8(sf.font_type.to_hwp5());
            h.push_bool(sf.is_embedded);
            feed_opt_str(h, &sf.bin_item_id_ref);
        }
        None => h.push_u8(0),
    }
    feed_opt_str(h, &f.default_name);
    h.push_bool(f.is_embedded);
    feed_opt_str(h, &f.bin_item_id_ref);
    match f.metrics {
        Some(m) => {
            h.push_u8(1);
            h.push_i16(m.ascent);
            h.push_i16(m.descent);
            h.push_u16(m.em_size);
            h.push_u16(m.avg_width);
        }
        None => h.push_u8(0),
    }
    feed_opt_bytes(h, &f.raw_data);
}

fn feed_char_shape_exact(h: &mut HashBuffer, cs: &CharShape) {
    h.push_u16(cs.id);
    for &fid in &cs.font_ids {
        h.push_u16(fid);
    }
    h.push_unit(cs.base_size);
    h.push_bool(cs.bold);
    h.push_bool(cs.italic);
    h.push_u8(underline_code(cs.underline));
    h.push_bool(cs.strikeout);
    h.push_bool(cs.outline);
    h.push_bool(cs.shadow);
    h.push_bool(cs.emboss);
    h.push_bool(cs.engrave);
    h.push_bool(cs.superscript);
    h.push_bool(cs.subscript);
    h.push_color(cs.text_color);
    h.push_opt_color(cs.shade_color);
    h.push_u16(cs.ratio_percent);
    h.push_i16(cs.spacing_percent);
    h.push_bytes(&cs.ratios);
    for &sp in &cs.spacings {
        h.push_u8(sp as u8);
    }
    h.push_bytes(&cs.rel_sizes);
    for &off in &cs.char_offsets {
        h.push_u8(off as u8);
    }
    h.push_u8(cs.underline_shape.to_hwp5());
    h.push_color(cs.underline_color);
    h.push_u8(cs.outline_type.to_hwp5());
    h.push_u8(cs.shadow_type.to_hwp5());
    h.push_u8(cs.shadow_offset_x as u8);
    h.push_u8(cs.shadow_offset_y as u8);
    h.push_color(cs.shadow_color);
    h.push_u8(cs.strikeout_shape.to_hwp5());
    h.push_color(cs.strikeout_color);
    h.push_u8(cs.overline_shape.to_hwp5());
    h.push_color(cs.overline_color);
    h.push_u8(cs.sym_mark.to_hwp5());
    h.push_bool(cs.use_font_space);
    h.push_bool(cs.use_kerning);
    match cs.border_fill_id {
        Some(id) => {
            h.push_u8(1);
            h.push_u16(id);
        }
        None => h.push_u8(0),
    }
    h.push_u32(cs.raw_attr);
    feed_opt_bytes(h, &cs.raw_data);
}

fn feed_para_shape_exact(h: &mut HashBuffer, ps: &ParaShape) {
    h.push_u16(ps.id);
    h.push_u8(alignment_code(ps.alignment));
    h.push_unit(ps.margin_left);
    h.push_unit(ps.margin_right);
    h.push_unit(ps.indent);
    h.push_unit(ps.space_before);
    h.push_unit(ps.space_after);
    h.push_u8(line_spacing_kind_code(ps.line_spacing_kind));
    h.push_i32(ps.line_spacing_value);
    h.push_u16(ps.tab_def_id);
    h.push_u16(ps.border_fill_id);
    h.push_u8(heading_kind_code(ps.heading_kind));
    h.push_u16(ps.heading_id);
    h.push_u8(ps.heading_level);
    h.push_bool(ps.keep_with_next);
    h.push_bool(ps.keep_lines_together);
    h.push_bool(ps.page_break_before);
    h.push_u8(ps.break_latin_word.to_hwp5());
    h.push_bool(ps.break_non_latin_word.to_hwp5_bit());
    h.push_bool(ps.widow_orphan);
    h.push_bool(ps.auto_space_ea_en);
    h.push_bool(ps.auto_space_ea_num);
    h.push_u8(ps.condense);
    h.push_bool(ps.snap_to_grid);
    h.push_bool(ps.font_line_height);
    h.push_bool(ps.single_line);
    h.push_bool(ps.suppress_line_numbers);
    h.push_u8(ps.vertical_align.to_hwp5());
    h.push_margins(ps.border_spacing);
    h.push_bool(ps.border_connect);
    h.push_bool(ps.border_ignore_margin);
    match ps.unit_provenance {
        Some(p) => {
            h.push_u8(1);
            h.push_bool(p.indent_is_char);
            h.push_bool(p.left_is_char);
            h.push_bool(p.right_is_char);
            h.push_bool(p.prev_is_char);
            h.push_bool(p.next_is_char);
        }
        None => h.push_u8(0),
    }
    h.push_u32(ps.raw_attrs.0);
    h.push_u32(ps.raw_attrs.1);
    h.push_u32(ps.raw_attrs.2);
    feed_opt_bytes(h, &ps.raw_data);
}

fn feed_border_fill_exact(h: &mut HashBuffer, bf: &BorderFill) {
    h.push_u16(bf.id);
    for e in [bf.left, bf.right, bf.top, bf.bottom] {
        h.push_u8(border_line_kind_code(e.kind));
        h.push_unit(e.width);
        h.push_color(e.color);
    }
    h.push_opt_color(bf.background_color);
}

fn feed_doc_info_exact(h: &mut HashBuffer, di: &DocInfo) {
    h.push_u32(di.fonts.len() as u32);
    for f in &di.fonts {
        feed_font_face(h, f);
    }
    h.push_u32(di.char_shapes.len() as u32);
    for cs in &di.char_shapes {
        feed_char_shape_exact(h, cs);
    }
    h.push_u32(di.para_shapes.len() as u32);
    for ps in &di.para_shapes {
        feed_para_shape_exact(h, ps);
    }
    h.push_u32(di.tab_defs.len() as u32);
    for td in &di.tab_defs {
        h.push_u16(td.id);
        h.push_bool(td.auto_tab_left);
        h.push_bool(td.auto_tab_right);
        h.push_u32(td.stops.len() as u32);
        for st in &td.stops {
            h.push_unit(st.position);
            h.push_u8(tab_align_code(st.align));
            h.push_u8(border_line_kind_code(st.leader));
        }
    }
    h.push_u32(di.border_fills.len() as u32);
    for bf in &di.border_fills {
        feed_border_fill_exact(h, bf);
    }
    h.push_u32(di.styles.len() as u32);
    for st in &di.styles {
        h.push_u16(st.id);
        h.push_str(&st.name);
        h.push_str(&st.english_name);
        h.push_u16(st.para_shape_id);
        h.push_u16(st.char_shape_id);
    }
    h.push_u32(di.numberings.len() as u32);
    for nd in &di.numberings {
        h.push_u16(nd.id);
        h.push_u16(nd.start);
        h.push_u32(nd.formats.len() as u32);
        for f in &nd.formats {
            h.push_str(f);
        }
    }
    h.push_u32(di.bullets.len() as u32);
    for b in &di.bullets {
        h.push_u16(b.id);
        h.push_u32(b.glyph as u32);
    }
    h.push_u32(di.bin_data.len() as u32);
    for bd in &di.bin_data {
        h.push_u16(bd.id);
        h.push_str(&bd.name);
        h.push_str(&bd.ext);
        h.push_u32(bd.data.len() as u32);
        h.push_bytes(&bd.data);
    }
}

fn feed_section_exact(h: &mut HashBuffer, sec: &Section) {
    h.push_u32(sec.index as u32);
    h.push_unit(sec.page_def.width);
    h.push_unit(sec.page_def.height);
    h.push_bool(sec.page_def.landscape);
    h.push_margins(sec.page_def.margins);
    h.push_unit(sec.page_def.header_margin);
    h.push_unit(sec.page_def.footer_margin);
    h.push_unit(sec.page_def.gutter);
    h.push_u16(sec.column_def.count);
    h.push_unit(sec.column_def.gap);
    h.push_bool(sec.column_def.same_width);
    h.push_bool(sec.column_def.separator_line);
    h.push_u8(vertical_mode_code(sec.vertical_mode));
    h.push_u32(sec.headers.len() as u32);
    for hf in &sec.headers {
        feed_header_footer_exact(h, hf);
    }
    h.push_u32(sec.footers.len() as u32);
    for hf in &sec.footers {
        feed_header_footer_exact(h, hf);
    }
    h.push_u32(sec.master_pages.len() as u32);
    for mp in &sec.master_pages {
        h.push_u8(apply_target_code(mp.target));
        h.push_bool(mp.overlap);
        h.push_bool(mp.is_extension);
        h.push_u32(mp.paragraphs.len() as u32);
        for p in &mp.paragraphs {
            feed_paragraph(h, p, true);
        }
    }
    h.push_u32(sec.paragraphs.len() as u32);
    for p in &sec.paragraphs {
        feed_paragraph(h, p, true);
    }
}

fn feed_header_footer_exact(h: &mut HashBuffer, hf: &HeaderFooter) {
    h.push_bool(hf.is_footer);
    h.push_u8(apply_target_code(hf.target));
    h.push_u32(hf.paragraphs.len() as u32);
    for p in &hf.paragraphs {
        feed_paragraph(h, p, true);
    }
}

pub(crate) const fn underline_code(u: UnderlineKind) -> u8 {
    match u {
        UnderlineKind::None => 0,
        UnderlineKind::Bottom => 1,
        UnderlineKind::Center => 2,
        UnderlineKind::Top => 3,
    }
}

pub(crate) const fn alignment_code(a: Alignment) -> u8 {
    match a {
        Alignment::Justify => 0,
        Alignment::Left => 1,
        Alignment::Right => 2,
        Alignment::Center => 3,
        Alignment::Distribute => 4,
        Alignment::DistributeSpace => 5,
    }
}

pub(crate) const fn line_spacing_kind_code(k: LineSpacingKind) -> u8 {
    match k {
        LineSpacingKind::Percent => 0,
        LineSpacingKind::Fixed => 1,
        LineSpacingKind::BetweenLines => 2,
        LineSpacingKind::AtLeast => 3,
    }
}

pub(crate) const fn heading_kind_code(k: HeadingKind) -> u8 {
    match k {
        HeadingKind::None => 0,
        HeadingKind::Outline => 1,
        HeadingKind::Number => 2,
        HeadingKind::Bullet => 3,
    }
}

pub(crate) const fn border_line_kind_code(k: BorderLineKind) -> u8 {
    match k {
        BorderLineKind::None => 0,
        BorderLineKind::Solid => 1,
        BorderLineKind::Dash => 2,
        BorderLineKind::Dot => 3,
        BorderLineKind::DashDot => 4,
        BorderLineKind::DashDotDot => 5,
        BorderLineKind::LongDash => 6,
        BorderLineKind::CircleDot => 7,
        BorderLineKind::DoubleSlim => 8,
        BorderLineKind::SlimThick => 9,
        BorderLineKind::ThickSlim => 10,
        BorderLineKind::SlimThickSlim => 11,
    }
}

pub(crate) const fn tab_align_code(a: TabAlign) -> u8 {
    match a {
        TabAlign::Left => 0,
        TabAlign::Right => 1,
        TabAlign::Center => 2,
        TabAlign::Decimal => 3,
    }
}

pub(crate) const fn apply_target_code(t: ApplyPageTarget) -> u8 {
    match t {
        ApplyPageTarget::Both => 0,
        ApplyPageTarget::Even => 1,
        ApplyPageTarget::Odd => 2,
    }
}

pub(crate) const fn vertical_mode_code(m: VerticalTextMode) -> u8 {
    match m {
        VerticalTextMode::Horizontal => 0,
        VerticalTextMode::VerticalRotateLatin => 1,
        VerticalTextMode::VerticalUprightLatin => 2,
    }
}

// ── Exact Structural Equality Predicates ────────────────────────────────────

/// Exact recursive structural equality between two [`Document`]s.
pub fn documents_structurally_equal(a: &Document, b: &Document) -> bool {
    a.format == b.format
        && a.version == b.version
        && summaries_equal(&a.summary, &b.summary)
        && doc_infos_equal(&a.doc_info, &b.doc_info)
        && a.sections.len() == b.sections.len()
        && a.sections
            .iter()
            .zip(b.sections.iter())
            .all(|(sa, sb)| sections_equal(sa, sb))
        && a.unsupported_elements == b.unsupported_elements
}

pub fn summaries_equal(a: &DocumentSummary, b: &DocumentSummary) -> bool {
    a.title == b.title
        && a.author == b.author
        && a.subject == b.subject
        && a.keywords == b.keywords
        && a.created == b.created
        && a.modified == b.modified
}

pub fn tab_defs_equal(a: &TabDef, b: &TabDef) -> bool {
    a.id == b.id
        && a.auto_tab_left == b.auto_tab_left
        && a.auto_tab_right == b.auto_tab_right
        && a.stops == b.stops
}

pub fn style_defs_equal(a: &StyleDef, b: &StyleDef) -> bool {
    a.id == b.id
        && a.name == b.name
        && a.english_name == b.english_name
        && a.para_shape_id == b.para_shape_id
        && a.char_shape_id == b.char_shape_id
}

pub fn numbering_defs_equal(a: &NumberingDef, b: &NumberingDef) -> bool {
    a.id == b.id && a.start == b.start && a.formats == b.formats
}

pub fn bullet_defs_equal(a: &BulletDef, b: &BulletDef) -> bool {
    a.id == b.id && a.glyph == b.glyph
}

pub fn bin_data_items_equal(a: &BinDataItem, b: &BinDataItem) -> bool {
    a.id == b.id && a.name == b.name && a.ext == b.ext && a.data == b.data
}

pub fn doc_infos_equal(a: &DocInfo, b: &DocInfo) -> bool {
    a.fonts == b.fonts
        && a.char_shapes == b.char_shapes
        && a.para_shapes == b.para_shapes
        && a.tab_defs.len() == b.tab_defs.len()
        && a.tab_defs
            .iter()
            .zip(b.tab_defs.iter())
            .all(|(x, y)| tab_defs_equal(x, y))
        && a.border_fills == b.border_fills
        && a.styles.len() == b.styles.len()
        && a.styles
            .iter()
            .zip(b.styles.iter())
            .all(|(x, y)| style_defs_equal(x, y))
        && a.numberings.len() == b.numberings.len()
        && a.numberings
            .iter()
            .zip(b.numberings.iter())
            .all(|(x, y)| numbering_defs_equal(x, y))
        && a.bullets.len() == b.bullets.len()
        && a.bullets
            .iter()
            .zip(b.bullets.iter())
            .all(|(x, y)| bullet_defs_equal(x, y))
        && a.bin_data.len() == b.bin_data.len()
        && a.bin_data
            .iter()
            .zip(b.bin_data.iter())
            .all(|(x, y)| bin_data_items_equal(x, y))
}

pub fn header_footers_equal(a: &HeaderFooter, b: &HeaderFooter) -> bool {
    a.is_footer == b.is_footer
        && a.target == b.target
        && a.paragraphs.len() == b.paragraphs.len()
        && a.paragraphs
            .iter()
            .zip(b.paragraphs.iter())
            .all(|(pa, pb)| paragraphs_equal(pa, pb))
}

pub fn master_pages_equal(a: &MasterPage, b: &MasterPage) -> bool {
    a.target == b.target
        && a.overlap == b.overlap
        && a.is_extension == b.is_extension
        && a.paragraphs.len() == b.paragraphs.len()
        && a.paragraphs
            .iter()
            .zip(b.paragraphs.iter())
            .all(|(pa, pb)| paragraphs_equal(pa, pb))
}

pub fn sections_equal(a: &Section, b: &Section) -> bool {
    a.index == b.index
        && a.page_def == b.page_def
        && a.column_def == b.column_def
        && a.vertical_mode == b.vertical_mode
        && a.headers.len() == b.headers.len()
        && a.headers
            .iter()
            .zip(b.headers.iter())
            .all(|(x, y)| header_footers_equal(x, y))
        && a.footers.len() == b.footers.len()
        && a.footers
            .iter()
            .zip(b.footers.iter())
            .all(|(x, y)| header_footers_equal(x, y))
        && a.master_pages.len() == b.master_pages.len()
        && a.master_pages
            .iter()
            .zip(b.master_pages.iter())
            .all(|(x, y)| master_pages_equal(x, y))
        && a.paragraphs.len() == b.paragraphs.len()
        && a.paragraphs
            .iter()
            .zip(b.paragraphs.iter())
            .all(|(x, y)| paragraphs_equal(x, y))
}

pub fn paragraphs_equal(a: &Paragraph, b: &Paragraph) -> bool {
    a.id == b.id
        && a.para_shape_id == b.para_shape_id
        && a.style_id == b.style_id
        && a.page_break == b.page_break
        && a.column_break == b.column_break
        && a.line_segs == b.line_segs
        && a.runs.len() == b.runs.len()
        && a.runs
            .iter()
            .zip(b.runs.iter())
            .all(|(ra, rb)| runs_equal(ra, rb))
}

pub fn runs_equal(a: &Run, b: &Run) -> bool {
    a.char_shape_id == b.char_shape_id
        && a.text == b.text
        && opt_controls_equal(&a.control, &b.control)
}

pub fn opt_controls_equal(a: &Option<InlineControl>, b: &Option<InlineControl>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(ca), Some(cb)) => controls_equal(ca, cb),
        _ => false,
    }
}

pub fn controls_equal(a: &InlineControl, b: &InlineControl) -> bool {
    match (a, b) {
        (InlineControl::Table(ta), InlineControl::Table(tb)) => tables_equal(ta, tb),
        (InlineControl::Equation(ea), InlineControl::Equation(eb)) => ea == eb,
        (InlineControl::Picture(pa), InlineControl::Picture(pb)) => pa == pb,
        (InlineControl::Shape(sa), InlineControl::Shape(sb)) => shapes_equal(sa, sb),
        (InlineControl::TextBox(ta), InlineControl::TextBox(tb)) => text_boxes_equal(ta, tb),
        (InlineControl::Field(fa), InlineControl::Field(fb)) => fa == fb,
        (InlineControl::Footnote(fa), InlineControl::Footnote(fb)) => {
            fa.number == fb.number
                && fa.is_endnote == fb.is_endnote
                && fa.paragraphs.len() == fb.paragraphs.len()
                && fa
                    .paragraphs
                    .iter()
                    .zip(fb.paragraphs.iter())
                    .all(|(x, y)| paragraphs_equal(x, y))
        }
        (InlineControl::Chart(ca), InlineControl::Chart(cb)) => charts_equal(ca, cb),
        (InlineControl::Emf(ea), InlineControl::Emf(eb)) => ea == eb,
        (InlineControl::Tab, InlineControl::Tab)
        | (InlineControl::LineBreak, InlineControl::LineBreak)
        | (InlineControl::PageBreak, InlineControl::PageBreak)
        | (InlineControl::ColumnBreak, InlineControl::ColumnBreak) => true,
        _ => false,
    }
}

fn shapes_equal(a: &ShapeObject, b: &ShapeObject) -> bool {
    a.kind == b.kind
        && a.width == b.width
        && a.height == b.height
        && a.x_offset == b.x_offset
        && a.y_offset == b.y_offset
        && a.stroke_color == b.stroke_color
        && a.stroke_width == b.stroke_width
        && a.fill_color == b.fill_color
        && a.points == b.points
        && a.treat_as_char == b.treat_as_char
        && a.wrap_mode == b.wrap_mode
        && a.paragraphs.len() == b.paragraphs.len()
        && a.paragraphs
            .iter()
            .zip(b.paragraphs.iter())
            .all(|(x, y)| paragraphs_equal(x, y))
}

fn text_boxes_equal(a: &TextBoxObject, b: &TextBoxObject) -> bool {
    a.width == b.width
        && a.height == b.height
        && a.border_fill_id == b.border_fill_id
        && a.treat_as_char == b.treat_as_char
        && a.wrap_mode == b.wrap_mode
        && a.paragraphs.len() == b.paragraphs.len()
        && a.paragraphs
            .iter()
            .zip(b.paragraphs.iter())
            .all(|(x, y)| paragraphs_equal(x, y))
}

fn charts_equal(a: &ChartObject, b: &ChartObject) -> bool {
    a.title == b.title
        && a.kind == b.kind
        && a.categories == b.categories
        && a.width == b.width
        && a.height == b.height
        && a.series.len() == b.series.len()
        && a.series.iter().zip(b.series.iter()).all(|(sa, sb)| {
            sa.name == sb.name
                && sa.color == sb.color
                && sa.values.len() == sb.values.len()
                && sa
                    .values
                    .iter()
                    .zip(sb.values.iter())
                    .all(|(&x, &y)| canonical_f64_bits(x) == canonical_f64_bits(y))
        })
}

pub fn tables_equal(a: &Table, b: &Table) -> bool {
    TablePropsSnapshot::from_table(a) == TablePropsSnapshot::from_table(b)
        && a.rows.len() == b.rows.len()
        && a.rows
            .iter()
            .zip(b.rows.iter())
            .all(|(ra, rb)| table_rows_equal(ra, rb))
}

pub fn table_rows_equal(a: &TableRow, b: &TableRow) -> bool {
    a.cells.len() == b.cells.len()
        && a.cells
            .iter()
            .zip(b.cells.iter())
            .all(|(ca, cb)| table_cells_equal(ca, cb))
}

pub fn table_cells_equal(a: &TableCell, b: &TableCell) -> bool {
    a.col == b.col
        && a.row == b.row
        && a.col_span == b.col_span
        && a.row_span == b.row_span
        && a.width == b.width
        && a.height == b.height
        && a.border_fill_id == b.border_fill_id
        && a.margin == b.margin
        && a.vertical_align == b.vertical_align
        && a.is_header == b.is_header
        && a.formula == b.formula
        && a.paragraphs.len() == b.paragraphs.len()
        && a.paragraphs
            .iter()
            .zip(b.paragraphs.iter())
            .all(|(pa, pb)| paragraphs_equal(pa, pb))
}

// ── Document Diff Engine ────────────────────────────────────────────────────

/// Compute a minimal, invertible structural [`DocPatch`] transforming `old` into `new`
/// using default [`ModelDiffConfig`].
pub fn diff_documents(old: &Document, new: &Document) -> DocPatch {
    diff_documents_with_config(old, new, &ModelDiffConfig::default())
}

/// Compute a minimal, invertible structural [`DocPatch`] transforming `old` into `new`.
pub fn diff_documents_with_config(
    old: &Document,
    new: &Document,
    config: &ModelDiffConfig,
) -> DocPatch {
    let base_hash = document_revision_hash(old);
    let target_hash = document_revision_hash(new);
    let base_semantic_hash = DocumentFingerprint::compute(old).sha256;
    let target_semantic_hash = DocumentFingerprint::compute(new).sha256;

    let mut ops = Vec::new();
    let mut stats = DiffStats::default();

    if base_hash == target_hash && documents_structurally_equal(old, new) {
        return DocPatch {
            schema_version: PATCH_SCHEMA_VERSION,
            base_hash,
            target_hash,
            base_semantic_hash,
            target_semantic_hash,
            description: "No structural differences".to_string(),
            ops,
            stats,
        };
    }

    // 1. Header & Metadata
    if old.format != new.format {
        ops.push(PatchOp::SetDocumentFormat {
            old: old.format,
            new: new.format,
        });
        stats.metadata_fields_changed += 1;
    }
    if old.version != new.version {
        ops.push(PatchOp::SetDocumentVersion {
            old: old.version,
            new: new.version,
        });
        stats.metadata_fields_changed += 1;
    }
    diff_summary_ops(&old.summary, &new.summary, &mut ops, &mut stats);
    if old.unsupported_elements != new.unsupported_elements {
        ops.push(PatchOp::SetUnsupportedElements {
            old: old.unsupported_elements.clone(),
            new: new.unsupported_elements.clone(),
        });
        stats.metadata_fields_changed += 1;
    }

    // 2. DocInfo Stylesheet & Resources
    diff_doc_info_ops(&old.doc_info, &new.doc_info, config, &mut ops, &mut stats);

    // 3. Sections
    let shared_secs = old.sections.len().min(new.sections.len());
    for sec_idx in 0..shared_secs {
        diff_section_ops(
            sec_idx,
            &old.sections[sec_idx],
            &new.sections[sec_idx],
            &old.doc_info,
            &new.doc_info,
            config,
            &mut ops,
            &mut stats,
        );
    }
    // Append newly added sections in ascending order
    for (offset, sec) in new.sections[shared_secs..].iter().enumerate() {
        let sec_idx = shared_secs + offset;
        ops.push(PatchOp::InsertSection {
            section_idx: sec_idx,
            section: Box::new(sec.clone()),
        });
        stats.sections_added += 1;
    }
    // Remove excess old sections in descending order (strictly LIFO invertible!)
    for (offset, sec) in old.sections[shared_secs..].iter().enumerate().rev() {
        let sec_idx = shared_secs + offset;
        ops.push(PatchOp::DeleteSection {
            section_idx: sec_idx,
            section: Box::new(sec.clone()),
        });
        stats.sections_removed += 1;
    }

    stats.total_ops = ops.len();
    let description = build_patch_description(&stats);

    DocPatch {
        schema_version: PATCH_SCHEMA_VERSION,
        base_hash,
        target_hash,
        base_semantic_hash,
        target_semantic_hash,
        description,
        ops,
        stats,
    }
}

fn build_patch_description(stats: &DiffStats) -> String {
    if stats.total_ops == 0 {
        return "No structural differences".to_string();
    }
    let mut parts = Vec::new();
    if stats.paragraphs_inserted > 0 {
        parts.push(format!("+{}p", stats.paragraphs_inserted));
    }
    if stats.paragraphs_deleted > 0 {
        parts.push(format!("-{}p", stats.paragraphs_deleted));
    }
    if stats.paragraphs_moved > 0 {
        parts.push(format!("~{}p(moved)", stats.paragraphs_moved));
    }
    if stats.paragraphs_modified + stats.paragraphs_replaced > 0 {
        parts.push(format!(
            "*{}p",
            stats.paragraphs_modified + stats.paragraphs_replaced
        ));
    }
    if stats.table_cells_modified
        + stats.table_rows_inserted
        + stats.table_rows_deleted
        + stats.table_cols_inserted
        + stats.table_cols_deleted
        > 0
    {
        parts.push(format!(
            "tbl(+{}r/-{}r/+{}c/-{}c/*{}cell)",
            stats.table_rows_inserted,
            stats.table_rows_deleted,
            stats.table_cols_inserted,
            stats.table_cols_deleted,
            stats.table_cells_modified
        ));
    }
    let style_total = stats.char_shapes_upserted
        + stats.para_shapes_upserted
        + stats.border_fills_upserted
        + stats.styles_upserted
        + stats.fonts_upserted;
    if style_total > 0 {
        parts.push(format!("styles({style_total})"));
    }
    if stats.metadata_fields_changed > 0 {
        parts.push(format!("meta({})", stats.metadata_fields_changed));
    }
    if stats.page_setups_changed > 0 {
        parts.push(format!("page({})", stats.page_setups_changed));
    }
    if parts.is_empty() {
        format!("{} op(s)", stats.total_ops)
    } else {
        format!("{} op(s): {}", stats.total_ops, parts.join(", "))
    }
}

fn diff_summary_ops(
    old: &DocumentSummary,
    new: &DocumentSummary,
    ops: &mut Vec<PatchOp>,
    stats: &mut DiffStats,
) {
    let pairs: [(MetadataField, &str, &str); 6] = [
        (MetadataField::Title, &old.title, &new.title),
        (MetadataField::Author, &old.author, &new.author),
        (MetadataField::Subject, &old.subject, &new.subject),
        (MetadataField::Keywords, &old.keywords, &new.keywords),
        (MetadataField::Created, &old.created, &new.created),
        (MetadataField::Modified, &old.modified, &new.modified),
    ];
    for (field, ov, nv) in pairs {
        if ov != nv {
            ops.push(PatchOp::UpdateMetadataField {
                field,
                old_value: ov.to_string(),
                new_value: nv.to_string(),
            });
            stats.metadata_fields_changed += 1;
        }
    }
}

fn diff_doc_info_ops(
    old: &DocInfo,
    new: &DocInfo,
    config: &ModelDiffConfig,
    ops: &mut Vec<PatchOp>,
    stats: &mut DiffStats,
) {
    // Fonts
    diff_vec_upsert(
        &old.fonts,
        &new.fonts,
        |a, b| a == b,
        |index, o, n| PatchOp::UpsertFont {
            index,
            old: o.map(Box::new),
            new: n.map(Box::new),
        },
        ops,
        &mut stats.fonts_upserted,
    );

    // CharShapes (granular field-level deltas for shared indices!)
    let shared_cs = old.char_shapes.len().min(new.char_shapes.len());
    for i in 0..shared_cs {
        if old.char_shapes[i] != new.char_shapes[i] {
            if config.granular_style_diffs {
                let changes = diff_char_shape_fields(&old.char_shapes[i], &new.char_shapes[i]);
                if !changes.is_empty() {
                    ops.push(PatchOp::PatchCharShapeFields { index: i, changes });
                    stats.char_shapes_upserted += 1;
                }
            } else {
                ops.push(PatchOp::UpsertCharShape {
                    index: i,
                    old: Some(Box::new(old.char_shapes[i].clone())),
                    new: Some(Box::new(new.char_shapes[i].clone())),
                });
                stats.char_shapes_upserted += 1;
            }
        }
    }
    for (offset, cs) in new.char_shapes[shared_cs..].iter().enumerate() {
        ops.push(PatchOp::UpsertCharShape {
            index: shared_cs + offset,
            old: None,
            new: Some(Box::new(cs.clone())),
        });
        stats.char_shapes_upserted += 1;
    }
    for (offset, cs) in old.char_shapes[shared_cs..].iter().enumerate().rev() {
        ops.push(PatchOp::UpsertCharShape {
            index: shared_cs + offset,
            old: Some(Box::new(cs.clone())),
            new: None,
        });
        stats.char_shapes_upserted += 1;
    }

    // ParaShapes (granular field-level deltas for shared indices!)
    let shared_ps = old.para_shapes.len().min(new.para_shapes.len());
    for i in 0..shared_ps {
        if old.para_shapes[i] != new.para_shapes[i] {
            if config.granular_style_diffs {
                let changes = diff_para_shape_fields(&old.para_shapes[i], &new.para_shapes[i]);
                if !changes.is_empty() {
                    ops.push(PatchOp::PatchParaShapeFields { index: i, changes });
                    stats.para_shapes_upserted += 1;
                }
            } else {
                ops.push(PatchOp::UpsertParaShape {
                    index: i,
                    old: Some(Box::new(old.para_shapes[i].clone())),
                    new: Some(Box::new(new.para_shapes[i].clone())),
                });
                stats.para_shapes_upserted += 1;
            }
        }
    }
    for (offset, ps) in new.para_shapes[shared_ps..].iter().enumerate() {
        ops.push(PatchOp::UpsertParaShape {
            index: shared_ps + offset,
            old: None,
            new: Some(Box::new(ps.clone())),
        });
        stats.para_shapes_upserted += 1;
    }
    for (offset, ps) in old.para_shapes[shared_ps..].iter().enumerate().rev() {
        ops.push(PatchOp::UpsertParaShape {
            index: shared_ps + offset,
            old: Some(Box::new(ps.clone())),
            new: None,
        });
        stats.para_shapes_upserted += 1;
    }

    // BorderFills
    diff_vec_upsert(
        &old.border_fills,
        &new.border_fills,
        |a, b| a == b,
        |index, o, n| PatchOp::UpsertBorderFill {
            index,
            old: o.map(Box::new),
            new: n.map(Box::new),
        },
        ops,
        &mut stats.border_fills_upserted,
    );

    // StyleDefs
    diff_vec_upsert(
        &old.styles,
        &new.styles,
        style_defs_equal,
        |index, o, n| PatchOp::UpsertStyleDef {
            index,
            old: o.map(Box::new),
            new: n.map(Box::new),
        },
        ops,
        &mut stats.styles_upserted,
    );

    // TabDefs, Numberings, Bullets
    let mut aux_counter = 0usize;
    diff_vec_upsert(
        &old.tab_defs,
        &new.tab_defs,
        tab_defs_equal,
        |index, o, n| PatchOp::UpsertTabDef {
            index,
            old: o.map(Box::new),
            new: n.map(Box::new),
        },
        ops,
        &mut aux_counter,
    );
    diff_vec_upsert(
        &old.numberings,
        &new.numberings,
        numbering_defs_equal,
        |index, o, n| PatchOp::UpsertNumberingDef {
            index,
            old: o.map(Box::new),
            new: n.map(Box::new),
        },
        ops,
        &mut aux_counter,
    );
    diff_vec_upsert(
        &old.bullets,
        &new.bullets,
        bullet_defs_equal,
        |index, o, n| PatchOp::UpsertBulletDef {
            index,
            old: o.map(Box::new),
            new: n.map(Box::new),
        },
        ops,
        &mut aux_counter,
    );
    stats.styles_upserted += aux_counter;

    // BinData
    diff_vec_upsert(
        &old.bin_data,
        &new.bin_data,
        bin_data_items_equal,
        |index, o, n| PatchOp::UpsertBinData {
            index,
            old: o.map(Box::new),
            new: n.map(Box::new),
        },
        ops,
        &mut stats.bin_data_upserted,
    );
}

fn diff_vec_upsert<T, EqFn, MakeOp>(
    old: &[T],
    new: &[T],
    eq_fn: EqFn,
    make_op: MakeOp,
    ops: &mut Vec<PatchOp>,
    counter: &mut usize,
) where
    T: Clone,
    EqFn: Fn(&T, &T) -> bool,
    MakeOp: Fn(usize, Option<T>, Option<T>) -> PatchOp,
{
    let shared = old.len().min(new.len());
    for i in 0..shared {
        if !eq_fn(&old[i], &new[i]) {
            ops.push(make_op(i, Some(old[i].clone()), Some(new[i].clone())));
            *counter += 1;
        }
    }
    for (offset, item) in new[shared..].iter().enumerate() {
        ops.push(make_op(shared + offset, None, Some(item.clone())));
        *counter += 1;
    }
    for (offset, item) in old[shared..].iter().enumerate().rev() {
        ops.push(make_op(shared + offset, Some(item.clone()), None));
        *counter += 1;
    }
}

/// Compute a minimum-length sequence of `(from_idx, to_idx)` single-element moves
/// transforming permutation `working` into `desired`, mutating `working` in lockstep.
///
/// Uses the Longest Increasing Subsequence (LIS) of desired ranks so elements already in
/// relative order stay fixed and only the `N - LIS` displaced items are moved.
fn compute_minimal_moves(working: &mut Vec<usize>, desired: &[usize]) -> Vec<(usize, usize)> {
    use std::collections::{BTreeMap, BTreeSet};

    if working.len() <= 1 || working.as_slice() == desired {
        return Vec::new();
    }

    let rank_by_id: BTreeMap<usize, usize> = desired
        .iter()
        .enumerate()
        .map(|(rank, &id)| (id, rank))
        .collect();

    // Compute LIS over ranks in `working`
    let ranks: Vec<usize> = working
        .iter()
        .map(|id| *rank_by_id.get(id).unwrap_or(&usize::MAX))
        .collect();
    let mut pile_tops: Vec<usize> = Vec::with_capacity(ranks.len());
    let mut pile_pos: Vec<usize> = Vec::with_capacity(ranks.len());
    let mut prev: Vec<Option<usize>> = vec![None; ranks.len()];

    for (i, &r) in ranks.iter().enumerate() {
        let pos = pile_tops.partition_point(|&val| val < r);
        if pos > 0 {
            prev[i] = Some(pile_pos[pos - 1]);
        }
        if pos == pile_tops.len() {
            pile_tops.push(r);
            pile_pos.push(i);
        } else {
            pile_tops[pos] = r;
            pile_pos[pos] = i;
        }
    }

    let mut in_order: BTreeSet<usize> = BTreeSet::new();
    let mut cur = pile_pos.last().copied();
    while let Some(idx) = cur {
        in_order.insert(working[idx]);
        cur = prev[idx];
    }

    let to_move: Vec<usize> = desired
        .iter()
        .copied()
        .filter(|id| !in_order.contains(id))
        .collect();

    let mut moves = Vec::with_capacity(to_move.len());
    for id in to_move {
        let Some(from_idx) = working.iter().position(|&w| w == id) else {
            continue;
        };
        let target_rank = *rank_by_id.get(&id).unwrap_or(&usize::MAX);
        working.remove(from_idx);
        let to_idx = working
            .iter()
            .position(|w| {
                in_order.contains(w) && rank_by_id.get(w).copied().unwrap_or(0) > target_rank
            })
            .unwrap_or(working.len());
        working.insert(to_idx, id);
        in_order.insert(id);
        if from_idx != to_idx {
            moves.push((from_idx, to_idx));
        }
    }

    moves
}

#[allow(clippy::too_many_arguments)]
fn diff_section_ops(
    section_idx: usize,
    old: &Section,
    new: &Section,
    old_doc_info: &DocInfo,
    new_doc_info: &DocInfo,
    config: &ModelDiffConfig,
    ops: &mut Vec<PatchOp>,
    stats: &mut DiffStats,
) {
    let ops_before = ops.len();

    // Page setup / columns / vertical mode / section index
    if old.index != new.index
        || old.page_def != new.page_def
        || old.column_def != new.column_def
        || old.vertical_mode != new.vertical_mode
    {
        ops.push(PatchOp::UpdateSectionPageSetup {
            section_idx,
            delta: Box::new(SectionPageSetupDelta {
                old_index: old.index,
                new_index: new.index,
                old_page_def: old.page_def,
                new_page_def: new.page_def,
                old_column_def: old.column_def,
                new_column_def: new.column_def,
                old_vertical_mode: old.vertical_mode,
                new_vertical_mode: new.vertical_mode,
            }),
        });
        stats.page_setups_changed += 1;
    }

    // Headers / Footers / MasterPages
    let hf_changed = old.headers.len() != new.headers.len()
        || !old
            .headers
            .iter()
            .zip(new.headers.iter())
            .all(|(a, b)| header_footers_equal(a, b))
        || old.footers.len() != new.footers.len()
        || !old
            .footers
            .iter()
            .zip(new.footers.iter())
            .all(|(a, b)| header_footers_equal(a, b))
        || old.master_pages.len() != new.master_pages.len()
        || !old
            .master_pages
            .iter()
            .zip(new.master_pages.iter())
            .all(|(a, b)| master_pages_equal(a, b));

    if hf_changed {
        ops.push(PatchOp::UpdateSectionFurniture {
            section_idx,
            delta: Box::new(SectionFurnitureDelta {
                old_headers: old.headers.clone(),
                new_headers: new.headers.clone(),
                old_footers: old.footers.clone(),
                new_footers: new.footers.clone(),
                old_master_pages: old.master_pages.clone(),
                new_master_pages: new.master_pages.clone(),
            }),
        });
        stats.headers_footers_changed += 1;
    }

    // Paragraphs via Patience + Myers + Move Detection
    let seq_cfg = config.to_sequence_config();
    let seq = diff_paragraph_sequences(&old.paragraphs, &new.paragraphs, &seq_cfg);

    // Collect deleted old indices, inserted new indices, and surviving (old_idx -> new_idx) pairs
    let mut deleted_old: Vec<usize> = Vec::new();
    let mut inserted_new: Vec<usize> = Vec::new();
    let mut old_to_new: Vec<(usize, usize)> = Vec::new();

    for edit in &seq.edits {
        match *edit {
            SeqEdit::Delete { old_idx } => deleted_old.push(old_idx),
            SeqEdit::Insert { new_idx } => inserted_new.push(new_idx),
            SeqEdit::Keep { old_idx, new_idx }
            | SeqEdit::Move {
                old_idx, new_idx, ..
            }
            | SeqEdit::Modify {
                old_idx, new_idx, ..
            } => {
                old_to_new.push((old_idx, new_idx));
            }
        }
    }

    // Track live surviving working sequence of `(old_idx, target_new_idx)`
    let mut working: Vec<usize> = (0..old.paragraphs.len()).collect();

    // Step A: Delete unmatched old paragraphs in descending index order
    deleted_old.sort_unstable_by(|a, b| b.cmp(a));
    for del_old_idx in deleted_old {
        if let Some(pos) = working.iter().position(|&idx| idx == del_old_idx) {
            working.remove(pos);
            ops.push(PatchOp::DeleteParagraph {
                section_idx,
                para_idx: pos,
                paragraph: Box::new(old.paragraphs[del_old_idx].clone()),
            });
            stats.paragraphs_deleted += 1;
        }
    }

    // Step B: Reorder surviving paragraphs with minimum `MoveParagraph` ops using LIS
    let mut desired_order: Vec<(usize, usize)> = old_to_new;
    desired_order.sort_unstable_by_key(|&(_, new_idx)| new_idx);
    let desired_ids: Vec<usize> = desired_order.iter().map(|&(old_idx, _)| old_idx).collect();

    for (from_idx, to_idx) in compute_minimal_moves(&mut working, &desired_ids) {
        ops.push(PatchOp::MoveParagraph {
            section_idx,
            from_idx,
            to_idx,
        });
        stats.paragraphs_moved += 1;
    }

    // Step C: Insert unmatched new paragraphs in ascending `new_idx` order
    inserted_new.sort_unstable();
    for new_idx in inserted_new {
        ops.push(PatchOp::InsertParagraph {
            section_idx,
            para_idx: new_idx,
            paragraph: Box::new(new.paragraphs[new_idx].clone()),
        });
        stats.paragraphs_inserted += 1;
    }

    // Step D: Emit granular paragraph/run/table edits on every surviving pair `(old_idx, new_idx)`
    // which now sits at exact index `new_idx`!
    for &(old_idx, new_idx) in &desired_order {
        let p_old = &old.paragraphs[old_idx];
        let p_new = &new.paragraphs[new_idx];
        if !paragraphs_equal(p_old, p_new) {
            diff_paragraph_ops(
                section_idx,
                new_idx,
                p_old,
                p_new,
                old_doc_info,
                new_doc_info,
                config,
                ops,
                stats,
            );
        }
    }

    if ops.len() > ops_before {
        stats.sections_modified += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn diff_paragraph_ops(
    section_idx: usize,
    para_idx: usize,
    old: &Paragraph,
    new: &Paragraph,
    old_doc_info: &DocInfo,
    new_doc_info: &DocInfo,
    config: &ModelDiffConfig,
    ops: &mut Vec<PatchOp>,
    stats: &mut DiffStats,
) {
    if !config.granular_run_diffs {
        ops.push(PatchOp::ReplaceParagraph {
            section_idx,
            para_idx,
            old: Box::new(old.clone()),
            new: Box::new(new.clone()),
        });
        stats.paragraphs_replaced += 1;
        return;
    }

    stats.paragraphs_modified += 1;

    // 1. Paragraph-level attributes
    if old.id != new.id
        || old.para_shape_id != new.para_shape_id
        || old.style_id != new.style_id
        || old.page_break != new.page_break
        || old.column_break != new.column_break
        || old.line_segs != new.line_segs
    {
        ops.push(PatchOp::UpdateParagraphAttrs {
            section_idx,
            para_idx,
            delta: Box::new(ParagraphAttrsDelta {
                old_id: old.id,
                new_id: new.id,
                old_para_shape_id: old.para_shape_id,
                new_para_shape_id: new.para_shape_id,
                old_style_id: old.style_id,
                new_style_id: new.style_id,
                old_page_break: old.page_break,
                new_page_break: new.page_break,
                old_column_break: old.column_break,
                new_column_break: new.column_break,
                old_line_segs: old.line_segs.clone(),
                new_line_segs: new.line_segs.clone(),
            }),
        });
    }

    // 2. Granular run alignment
    let seq_cfg = config.to_sequence_config();
    let run_ops = diff_run_sequences(
        &old.runs,
        &new.runs,
        Some(old_doc_info),
        Some(new_doc_info),
        &seq_cfg,
    );

    let mut deleted_runs: Vec<usize> = Vec::new();
    let mut inserted_runs: Vec<usize> = Vec::new();
    let mut paired_runs: Vec<(usize, usize)> = Vec::new();

    for rop in &run_ops {
        match rop {
            RunDiffOp::Delete { old_idx } => deleted_runs.push(*old_idx),
            RunDiffOp::Insert { new_idx } => inserted_runs.push(*new_idx),
            RunDiffOp::Keep { old_idx, new_idx }
            | RunDiffOp::Modify {
                old_idx, new_idx, ..
            } => {
                paired_runs.push((*old_idx, *new_idx));
            }
        }
    }

    // Track surviving run indices
    let mut working_runs: Vec<usize> = (0..old.runs.len()).collect();

    // Delete unmatched old runs in descending order
    deleted_runs.sort_unstable_by(|a, b| b.cmp(a));
    for del_idx in deleted_runs {
        if let Some(pos) = working_runs.iter().position(|&idx| idx == del_idx) {
            working_runs.remove(pos);
            ops.push(PatchOp::DeleteRun {
                section_idx,
                para_idx,
                run_idx: pos,
                run: Box::new(old.runs[del_idx].clone()),
            });
            stats.runs_deleted += 1;
        }
    }

    // Insert unmatched new runs in ascending order
    inserted_runs.sort_unstable();
    for ins_idx in inserted_runs {
        ops.push(PatchOp::InsertRun {
            section_idx,
            para_idx,
            run_idx: ins_idx,
            run: Box::new(new.runs[ins_idx].clone()),
        });
        stats.runs_inserted += 1;
    }

    // Now each paired (old_idx, new_idx) sits at exact `run_idx = new_idx`!
    paired_runs.sort_unstable_by_key(|&(_, new_idx)| new_idx);
    for (old_idx, new_idx) in paired_runs {
        let r_old = &old.runs[old_idx];
        let r_new = &new.runs[new_idx];
        if runs_equal(r_old, r_new) {
            continue;
        }

        // Check if both runs carry Tables and granular table diffing is enabled
        if config.granular_table_diffs
            && let (Some(InlineControl::Table(t_old)), Some(InlineControl::Table(t_new))) =
                (&r_old.control, &r_new.control)
        {
            if r_old.char_shape_id != r_new.char_shape_id {
                ops.push(PatchOp::SetRunCharShape {
                    section_idx,
                    para_idx,
                    run_idx: new_idx,
                    old_char_shape_id: r_old.char_shape_id,
                    new_char_shape_id: r_new.char_shape_id,
                });
                stats.runs_style_changed += 1;
            }
            if r_old.text != r_new.text {
                for edit in diff_text_spans(&r_old.text, &r_new.text, &seq_cfg) {
                    ops.push(PatchOp::EditRunText {
                        section_idx,
                        para_idx,
                        run_idx: new_idx,
                        byte_offset: edit.byte_offset,
                        old_text: edit.old_text,
                        new_text: edit.new_text,
                    });
                    stats.runs_text_edited += 1;
                }
            }
            if !tables_equal(t_old, t_new) {
                diff_table_ops(
                    section_idx,
                    para_idx,
                    new_idx,
                    t_old,
                    t_new,
                    config,
                    ops,
                    stats,
                );
            }
            continue;
        }

        // If inline controls changed (non-table), replace the run atomically
        if !opt_controls_equal(&r_old.control, &r_new.control) {
            ops.push(PatchOp::ReplaceRun {
                section_idx,
                para_idx,
                run_idx: new_idx,
                old: Box::new(r_old.clone()),
                new: Box::new(r_new.clone()),
            });
            stats.runs_replaced += 1;
            continue;
        }

        // Same control (typically None) -> emit granular CharShape + TextSpan edits
        if r_old.char_shape_id != r_new.char_shape_id {
            ops.push(PatchOp::SetRunCharShape {
                section_idx,
                para_idx,
                run_idx: new_idx,
                old_char_shape_id: r_old.char_shape_id,
                new_char_shape_id: r_new.char_shape_id,
            });
            stats.runs_style_changed += 1;
        }
        if r_old.text != r_new.text {
            for edit in diff_text_spans(&r_old.text, &r_new.text, &seq_cfg) {
                ops.push(PatchOp::EditRunText {
                    section_idx,
                    para_idx,
                    run_idx: new_idx,
                    byte_offset: edit.byte_offset,
                    old_text: edit.old_text,
                    new_text: edit.new_text,
                });
                stats.runs_text_edited += 1;
            }
        }
    }
}

fn is_regular_unmerged_grid(table: &Table) -> bool {
    if table.rows.is_empty() || table.col_count == 0 {
        return false;
    }
    let cols = usize::from(table.col_count);
    table.rows.iter().all(|row| {
        row.cells.len() == cols && row.cells.iter().all(|c| c.col_span == 1 && c.row_span == 1)
    })
}

fn find_inserted_col_index(old: &Table, new: &Table) -> usize {
    // Compare column text signatures between old (K cols) and new (K+1 cols)
    let old_cols = usize::from(old.col_count);
    let new_cols = usize::from(new.col_count);
    let mut best_col = new_cols - 1;
    let mut best_score = 0usize;

    for candidate in 0..new_cols {
        let mut score = 0usize;
        for row_idx in 0..old.rows.len() {
            let mut new_c = 0usize;
            for old_cell in old.rows[row_idx].cells.iter().take(old_cols) {
                if new_c == candidate {
                    new_c += 1;
                }
                if old_cell.plain_text() == new.rows[row_idx].cells[new_c].plain_text() {
                    score += 1;
                }
                new_c += 1;
            }
        }
        if score > best_score {
            best_score = score;
            best_col = candidate;
        }
    }
    best_col
}

#[allow(clippy::too_many_arguments)]
fn diff_table_ops(
    section_idx: usize,
    para_idx: usize,
    run_idx: usize,
    old: &Table,
    new: &Table,
    config: &ModelDiffConfig,
    ops: &mut Vec<PatchOp>,
    stats: &mut DiffStats,
) {
    let mut cur = old.clone();

    // Step 1: Detect pure single-column insert or delete on regular grids with identical row counts
    if is_regular_unmerged_grid(&cur)
        && is_regular_unmerged_grid(new)
        && cur.rows.len() == new.rows.len()
    {
        if new.col_count == cur.col_count + 1 {
            let col_idx = find_inserted_col_index(&cur, new);
            let cells: Vec<TableCell> = new.rows.iter().map(|r| r.cells[col_idx].clone()).collect();
            for (r, cell) in cells.iter().enumerate() {
                cur.rows[r].cells.insert(col_idx, cell.clone());
            }
            cur.col_count += 1;
            ops.push(PatchOp::InsertTableCol {
                section_idx,
                para_idx,
                run_idx,
                col_idx,
                cells,
            });
            stats.table_cols_inserted += 1;
        } else if cur.col_count == new.col_count + 1 {
            let col_idx = find_inserted_col_index(new, &cur);
            let mut removed = Vec::with_capacity(cur.rows.len());
            for row in &mut cur.rows {
                removed.push(row.cells.remove(col_idx));
            }
            cur.col_count = cur.col_count.saturating_sub(1);
            ops.push(PatchOp::DeleteTableCol {
                section_idx,
                para_idx,
                run_idx,
                col_idx,
                cells: removed,
            });
            stats.table_cols_deleted += 1;
        }
    }

    // Step 2: Row-level Patience + Myers + Move alignment
    let seq_cfg = config.to_sequence_config();
    let seq = diff_table_row_sequences(&cur.rows, &new.rows, &seq_cfg);

    let mut deleted_rows: Vec<usize> = Vec::new();
    let mut inserted_rows: Vec<usize> = Vec::new();
    let mut surviving_rows: Vec<(usize, usize)> = Vec::new();

    for edit in &seq.edits {
        match *edit {
            SeqEdit::Delete { old_idx } => deleted_rows.push(old_idx),
            SeqEdit::Insert { new_idx } => inserted_rows.push(new_idx),
            SeqEdit::Keep { old_idx, new_idx }
            | SeqEdit::Move {
                old_idx, new_idx, ..
            }
            | SeqEdit::Modify {
                old_idx, new_idx, ..
            } => {
                surviving_rows.push((old_idx, new_idx));
            }
        }
    }

    let mut working_ids: Vec<usize> = (0..cur.rows.len()).collect();

    // Delete unmatched rows in descending index order
    deleted_rows.sort_unstable_by(|a, b| b.cmp(a));
    for del_old_row in deleted_rows {
        if let Some(pos) = working_ids.iter().position(|&id| id == del_old_row) {
            working_ids.remove(pos);
            let removed = cur.rows.remove(pos);
            ops.push(PatchOp::DeleteTableRow {
                section_idx,
                para_idx,
                run_idx,
                row_idx: pos,
                row: Box::new(removed),
            });
            stats.table_rows_deleted += 1;
        }
    }

    // Reorder moved rows with minimum MoveTableRow ops using LIS
    surviving_rows.sort_unstable_by_key(|&(_, new_idx)| new_idx);
    let desired_row_ids: Vec<usize> = surviving_rows.iter().map(|&(old_id, _)| old_id).collect();
    for (from_row, to_row) in compute_minimal_moves(&mut working_ids, &desired_row_ids) {
        let row = cur.rows.remove(from_row);
        cur.rows.insert(to_row, row);
        ops.push(PatchOp::MoveTableRow {
            section_idx,
            para_idx,
            run_idx,
            from_row,
            to_row,
        });
        stats.table_rows_moved += 1;
    }

    // Insert unmatched new rows in ascending order
    inserted_rows.sort_unstable();
    for new_row_idx in inserted_rows {
        let row = new.rows[new_row_idx].clone();
        cur.rows.insert(new_row_idx, row.clone());
        ops.push(PatchOp::InsertTableRow {
            section_idx,
            para_idx,
            run_idx,
            row_idx: new_row_idx,
            row: Box::new(row),
        });
        stats.table_rows_inserted += 1;
    }

    // Step 3: Cell-level & Span/Merge diffs for each aligned row
    for row_idx in 0..new.rows.len() {
        if table_rows_equal(&cur.rows[row_idx], &new.rows[row_idx]) {
            continue;
        }
        if cur.rows[row_idx].cells.len() == new.rows[row_idx].cells.len() {
            for cell_idx in 0..new.rows[row_idx].cells.len() {
                let c_old = &mut cur.rows[row_idx].cells[cell_idx];
                let c_new = &new.rows[row_idx].cells[cell_idx];
                if table_cells_equal(c_old, c_new) {
                    continue;
                }
                if c_old.col_span != c_new.col_span || c_old.row_span != c_new.row_span {
                    ops.push(PatchOp::SetTableCellSpan {
                        section_idx,
                        para_idx,
                        run_idx,
                        row_idx,
                        cell_idx,
                        old_col_span: c_old.col_span,
                        new_col_span: c_new.col_span,
                        old_row_span: c_old.row_span,
                        new_row_span: c_new.row_span,
                    });
                    c_old.col_span = c_new.col_span;
                    c_old.row_span = c_new.row_span;
                    stats.table_merges_changed += 1;
                }
                if !table_cells_equal(c_old, c_new) {
                    let old_cell = c_old.clone();
                    *c_old = c_new.clone();
                    ops.push(PatchOp::UpdateTableCell {
                        section_idx,
                        para_idx,
                        run_idx,
                        row_idx,
                        cell_idx,
                        old: Box::new(old_cell),
                        new: Box::new(c_new.clone()),
                    });
                    stats.table_cells_modified += 1;
                }
            }
        } else {
            // Irregular cell count change (e.g., horizontal cell merge or split)
            let old_span_sum: u32 = cur.rows[row_idx]
                .cells
                .iter()
                .map(|c| u32::from(c.col_span) * u32::from(c.row_span))
                .sum();
            let new_span_sum: u32 = new.rows[row_idx]
                .cells
                .iter()
                .map(|c| u32::from(c.col_span) * u32::from(c.row_span))
                .sum();
            if old_span_sum != new_span_sum
                || cur.rows[row_idx].cells.len() != new.rows[row_idx].cells.len()
            {
                stats.table_merges_changed += 1;
            }
            let old_row = cur.rows.remove(row_idx);
            let new_row = new.rows[row_idx].clone();
            cur.rows.insert(row_idx, new_row.clone());
            ops.push(PatchOp::DeleteTableRow {
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                row: Box::new(old_row),
            });
            ops.push(PatchOp::InsertTableRow {
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                row: Box::new(new_row),
            });
            stats.table_cells_modified += 1;
        }
    }

    // Step 4: Table-level properties snapshot
    let cur_props = TablePropsSnapshot::from_table(&cur);
    let new_props = TablePropsSnapshot::from_table(new);
    if cur_props != new_props {
        ops.push(PatchOp::UpdateTableProps {
            section_idx,
            para_idx,
            run_idx,
            old: Box::new(cur_props),
            new: Box::new(new_props),
        });
    }
}

// ── Patch Application Engine ────────────────────────────────────────────────

/// Atomically verify and apply `patch` onto `doc`, enforcing both pre-image and post-image
/// SHA-256 revision hashes.
///
/// Transactional guarantee: if any hash check or operation fails, `doc` is left completely untouched.
pub fn apply_patch(doc: &mut Document, patch: &DocPatch) -> Result<PatchApplyReport, PatchError> {
    apply_patch_with_options(doc, patch, true, true)
}

/// Apply `patch` onto `doc` with explicit control over pre-image and post-image SHA-256 checks.
pub fn apply_patch_with_options(
    doc: &mut Document,
    patch: &DocPatch,
    verify_pre_image: bool,
    verify_post_image: bool,
) -> Result<PatchApplyReport, PatchError> {
    if verify_pre_image {
        let actual = document_revision_hash(doc);
        if actual != patch.base_hash {
            return Err(PatchError::PreImageHashMismatch {
                expected: hash_to_hex(&patch.base_hash),
                actual: hash_to_hex(&actual),
            });
        }
    }

    let mut working = doc.clone();
    for op in &patch.ops {
        apply_single_op(&mut working, op)?;
    }

    let resulting_hash = document_revision_hash(&working);
    if verify_post_image && resulting_hash != patch.target_hash {
        return Err(PatchError::PostImageHashMismatch {
            expected: hash_to_hex(&patch.target_hash),
            actual: hash_to_hex(&resulting_hash),
        });
    }

    *doc = working;
    Ok(PatchApplyReport {
        ops_applied: patch.ops.len(),
        pre_image_verified: verify_pre_image,
        post_image_verified: verify_post_image,
        resulting_hash,
    })
}

fn apply_vec_upsert<T: Clone>(
    vec: &mut Vec<T>,
    table: &'static str,
    index: usize,
    old: &Option<Box<T>>,
    new: &Option<Box<T>>,
) -> Result<(), PatchError> {
    match (old, new) {
        (None, Some(val)) => {
            if index > vec.len() {
                return Err(PatchError::DocInfoOutOfBounds {
                    table,
                    index,
                    len: vec.len(),
                });
            }
            vec.insert(index, (**val).clone());
            Ok(())
        }
        (Some(_), None) => {
            if index >= vec.len() {
                return Err(PatchError::DocInfoOutOfBounds {
                    table,
                    index,
                    len: vec.len(),
                });
            }
            vec.remove(index);
            Ok(())
        }
        (Some(_), Some(val)) => {
            if index >= vec.len() {
                return Err(PatchError::DocInfoOutOfBounds {
                    table,
                    index,
                    len: vec.len(),
                });
            }
            vec[index] = (**val).clone();
            Ok(())
        }
        (None, None) => Ok(()),
    }
}

fn get_table_mut(
    doc: &mut Document,
    section_idx: usize,
    para_idx: usize,
    run_idx: usize,
) -> Result<&mut Table, PatchError> {
    let sec_len = doc.sections.len();
    let sec = doc
        .sections
        .get_mut(section_idx)
        .ok_or(PatchError::SectionOutOfBounds {
            section_idx,
            len: sec_len,
        })?;
    let para_len = sec.paragraphs.len();
    let para = sec
        .paragraphs
        .get_mut(para_idx)
        .ok_or(PatchError::ParagraphOutOfBounds {
            section_idx,
            para_idx,
            len: para_len,
        })?;
    let run_len = para.runs.len();
    let run = para
        .runs
        .get_mut(run_idx)
        .ok_or(PatchError::RunOutOfBounds {
            section_idx,
            para_idx,
            run_idx,
            len: run_len,
        })?;
    match &mut run.control {
        Some(InlineControl::Table(t)) => Ok(t.as_mut()),
        _ => Err(PatchError::TableNotFound {
            section_idx,
            para_idx,
            run_idx,
        }),
    }
}

fn apply_single_op(doc: &mut Document, op: &PatchOp) -> Result<(), PatchError> {
    match op {
        PatchOp::SetDocumentFormat { new, .. } => {
            doc.format = *new;
        }
        PatchOp::SetDocumentVersion { new, .. } => {
            doc.version = *new;
        }
        PatchOp::UpdateMetadataField {
            field, new_value, ..
        } => match field {
            MetadataField::Title => doc.summary.title = new_value.clone(),
            MetadataField::Author => doc.summary.author = new_value.clone(),
            MetadataField::Subject => doc.summary.subject = new_value.clone(),
            MetadataField::Keywords => doc.summary.keywords = new_value.clone(),
            MetadataField::Created => doc.summary.created = new_value.clone(),
            MetadataField::Modified => doc.summary.modified = new_value.clone(),
        },
        PatchOp::SetUnsupportedElements { new, .. } => {
            doc.unsupported_elements = new.clone();
        }
        PatchOp::UpsertFont { index, old, new } => {
            apply_vec_upsert(&mut doc.doc_info.fonts, "fonts", *index, old, new)?;
        }
        PatchOp::UpsertCharShape { index, old, new } => {
            apply_vec_upsert(
                &mut doc.doc_info.char_shapes,
                "char_shapes",
                *index,
                old,
                new,
            )?;
        }
        PatchOp::PatchCharShapeFields { index, changes } => {
            let len = doc.doc_info.char_shapes.len();
            let cs =
                doc.doc_info
                    .char_shapes
                    .get_mut(*index)
                    .ok_or(PatchError::DocInfoOutOfBounds {
                        table: "char_shapes",
                        index: *index,
                        len,
                    })?;
            for delta in changes {
                delta.apply_to(cs);
            }
        }
        PatchOp::UpsertParaShape { index, old, new } => {
            apply_vec_upsert(
                &mut doc.doc_info.para_shapes,
                "para_shapes",
                *index,
                old,
                new,
            )?;
        }
        PatchOp::PatchParaShapeFields { index, changes } => {
            let len = doc.doc_info.para_shapes.len();
            let ps =
                doc.doc_info
                    .para_shapes
                    .get_mut(*index)
                    .ok_or(PatchError::DocInfoOutOfBounds {
                        table: "para_shapes",
                        index: *index,
                        len,
                    })?;
            for delta in changes {
                delta.apply_to(ps);
            }
        }
        PatchOp::UpsertBorderFill { index, old, new } => {
            apply_vec_upsert(
                &mut doc.doc_info.border_fills,
                "border_fills",
                *index,
                old,
                new,
            )?;
        }
        PatchOp::UpsertStyleDef { index, old, new } => {
            apply_vec_upsert(&mut doc.doc_info.styles, "styles", *index, old, new)?;
        }
        PatchOp::UpsertTabDef { index, old, new } => {
            apply_vec_upsert(&mut doc.doc_info.tab_defs, "tab_defs", *index, old, new)?;
        }
        PatchOp::UpsertNumberingDef { index, old, new } => {
            apply_vec_upsert(&mut doc.doc_info.numberings, "numberings", *index, old, new)?;
        }
        PatchOp::UpsertBulletDef { index, old, new } => {
            apply_vec_upsert(&mut doc.doc_info.bullets, "bullets", *index, old, new)?;
        }
        PatchOp::UpsertBinData { index, old, new } => {
            apply_vec_upsert(&mut doc.doc_info.bin_data, "bin_data", *index, old, new)?;
        }
        PatchOp::InsertSection {
            section_idx,
            section,
        } => {
            if *section_idx > doc.sections.len() {
                return Err(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: doc.sections.len(),
                });
            }
            doc.sections.insert(*section_idx, (**section).clone());
        }
        PatchOp::DeleteSection { section_idx, .. } => {
            if *section_idx >= doc.sections.len() {
                return Err(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: doc.sections.len(),
                });
            }
            doc.sections.remove(*section_idx);
        }
        PatchOp::UpdateSectionPageSetup { section_idx, delta } => {
            let len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len,
                })?;
            sec.index = delta.new_index;
            sec.page_def = delta.new_page_def;
            sec.column_def = delta.new_column_def;
            sec.vertical_mode = delta.new_vertical_mode;
        }
        PatchOp::UpdateSectionFurniture { section_idx, delta } => {
            let len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len,
                })?;
            sec.headers = delta.new_headers.clone();
            sec.footers = delta.new_footers.clone();
            sec.master_pages = delta.new_master_pages.clone();
        }
        PatchOp::InsertParagraph {
            section_idx,
            para_idx,
            paragraph,
        } => {
            let sec_len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: sec_len,
                })?;
            if *para_idx > sec.paragraphs.len() {
                return Err(PatchError::ParagraphOutOfBounds {
                    section_idx: *section_idx,
                    para_idx: *para_idx,
                    len: sec.paragraphs.len(),
                });
            }
            sec.paragraphs.insert(*para_idx, (**paragraph).clone());
        }
        PatchOp::DeleteParagraph {
            section_idx,
            para_idx,
            ..
        } => {
            let sec_len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: sec_len,
                })?;
            if *para_idx >= sec.paragraphs.len() {
                return Err(PatchError::ParagraphOutOfBounds {
                    section_idx: *section_idx,
                    para_idx: *para_idx,
                    len: sec.paragraphs.len(),
                });
            }
            sec.paragraphs.remove(*para_idx);
        }
        PatchOp::MoveParagraph {
            section_idx,
            from_idx,
            to_idx,
        } => {
            let sec_len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: sec_len,
                })?;
            let len = sec.paragraphs.len();
            if *from_idx >= len || *to_idx >= len {
                return Err(PatchError::InvalidMove {
                    from: *from_idx,
                    to: *to_idx,
                    len,
                });
            }
            let p = sec.paragraphs.remove(*from_idx);
            sec.paragraphs.insert(*to_idx, p);
        }
        PatchOp::ReplaceParagraph {
            section_idx,
            para_idx,
            new,
            ..
        } => {
            let sec_len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: sec_len,
                })?;
            let p_len = sec.paragraphs.len();
            let slot =
                sec.paragraphs
                    .get_mut(*para_idx)
                    .ok_or(PatchError::ParagraphOutOfBounds {
                        section_idx: *section_idx,
                        para_idx: *para_idx,
                        len: p_len,
                    })?;
            *slot = (**new).clone();
        }
        PatchOp::UpdateParagraphAttrs {
            section_idx,
            para_idx,
            delta,
        } => {
            let sec_len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: sec_len,
                })?;
            let p_len = sec.paragraphs.len();
            let para =
                sec.paragraphs
                    .get_mut(*para_idx)
                    .ok_or(PatchError::ParagraphOutOfBounds {
                        section_idx: *section_idx,
                        para_idx: *para_idx,
                        len: p_len,
                    })?;
            para.id = delta.new_id;
            para.para_shape_id = delta.new_para_shape_id;
            para.style_id = delta.new_style_id;
            para.page_break = delta.new_page_break;
            para.column_break = delta.new_column_break;
            para.line_segs = delta.new_line_segs.clone();
        }
        PatchOp::InsertRun {
            section_idx,
            para_idx,
            run_idx,
            run,
        } => {
            let sec_len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: sec_len,
                })?;
            let p_len = sec.paragraphs.len();
            let para =
                sec.paragraphs
                    .get_mut(*para_idx)
                    .ok_or(PatchError::ParagraphOutOfBounds {
                        section_idx: *section_idx,
                        para_idx: *para_idx,
                        len: p_len,
                    })?;
            if *run_idx > para.runs.len() {
                return Err(PatchError::RunOutOfBounds {
                    section_idx: *section_idx,
                    para_idx: *para_idx,
                    run_idx: *run_idx,
                    len: para.runs.len(),
                });
            }
            para.runs.insert(*run_idx, (**run).clone());
        }
        PatchOp::DeleteRun {
            section_idx,
            para_idx,
            run_idx,
            ..
        } => {
            let sec_len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: sec_len,
                })?;
            let p_len = sec.paragraphs.len();
            let para =
                sec.paragraphs
                    .get_mut(*para_idx)
                    .ok_or(PatchError::ParagraphOutOfBounds {
                        section_idx: *section_idx,
                        para_idx: *para_idx,
                        len: p_len,
                    })?;
            if *run_idx >= para.runs.len() {
                return Err(PatchError::RunOutOfBounds {
                    section_idx: *section_idx,
                    para_idx: *para_idx,
                    run_idx: *run_idx,
                    len: para.runs.len(),
                });
            }
            para.runs.remove(*run_idx);
        }
        PatchOp::ReplaceRun {
            section_idx,
            para_idx,
            run_idx,
            new,
            ..
        } => {
            let sec_len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: sec_len,
                })?;
            let p_len = sec.paragraphs.len();
            let para =
                sec.paragraphs
                    .get_mut(*para_idx)
                    .ok_or(PatchError::ParagraphOutOfBounds {
                        section_idx: *section_idx,
                        para_idx: *para_idx,
                        len: p_len,
                    })?;
            let r_len = para.runs.len();
            let slot = para
                .runs
                .get_mut(*run_idx)
                .ok_or(PatchError::RunOutOfBounds {
                    section_idx: *section_idx,
                    para_idx: *para_idx,
                    run_idx: *run_idx,
                    len: r_len,
                })?;
            *slot = (**new).clone();
        }
        PatchOp::EditRunText {
            section_idx,
            para_idx,
            run_idx,
            byte_offset,
            old_text,
            new_text,
        } => {
            let sec_len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: sec_len,
                })?;
            let p_len = sec.paragraphs.len();
            let para =
                sec.paragraphs
                    .get_mut(*para_idx)
                    .ok_or(PatchError::ParagraphOutOfBounds {
                        section_idx: *section_idx,
                        para_idx: *para_idx,
                        len: p_len,
                    })?;
            let r_len = para.runs.len();
            let run = para
                .runs
                .get_mut(*run_idx)
                .ok_or(PatchError::RunOutOfBounds {
                    section_idx: *section_idx,
                    para_idx: *para_idx,
                    run_idx: *run_idx,
                    len: r_len,
                })?;
            let end = byte_offset.checked_add(old_text.len()).ok_or_else(|| {
                PatchError::InvalidTextSpan {
                    byte_offset: *byte_offset,
                    expected: old_text.clone(),
                    actual: "<overflow>".to_string(),
                }
            })?;
            if end > run.text.len()
                || !run.text.is_char_boundary(*byte_offset)
                || !run.text.is_char_boundary(end)
            {
                return Err(PatchError::InvalidTextSpan {
                    byte_offset: *byte_offset,
                    expected: old_text.clone(),
                    actual: run.text.clone(),
                });
            }
            if &run.text[*byte_offset..end] != old_text.as_str() {
                return Err(PatchError::InvalidTextSpan {
                    byte_offset: *byte_offset,
                    expected: old_text.clone(),
                    actual: run.text[*byte_offset..end].to_string(),
                });
            }
            run.text.replace_range(*byte_offset..end, new_text);
        }
        PatchOp::SetRunCharShape {
            section_idx,
            para_idx,
            run_idx,
            new_char_shape_id,
            ..
        } => {
            let sec_len = doc.sections.len();
            let sec = doc
                .sections
                .get_mut(*section_idx)
                .ok_or(PatchError::SectionOutOfBounds {
                    section_idx: *section_idx,
                    len: sec_len,
                })?;
            let p_len = sec.paragraphs.len();
            let para =
                sec.paragraphs
                    .get_mut(*para_idx)
                    .ok_or(PatchError::ParagraphOutOfBounds {
                        section_idx: *section_idx,
                        para_idx: *para_idx,
                        len: p_len,
                    })?;
            let r_len = para.runs.len();
            let run = para
                .runs
                .get_mut(*run_idx)
                .ok_or(PatchError::RunOutOfBounds {
                    section_idx: *section_idx,
                    para_idx: *para_idx,
                    run_idx: *run_idx,
                    len: r_len,
                })?;
            run.char_shape_id = *new_char_shape_id;
        }
        PatchOp::UpdateTableProps {
            section_idx,
            para_idx,
            run_idx,
            new,
            ..
        } => {
            let table = get_table_mut(doc, *section_idx, *para_idx, *run_idx)?;
            new.apply_to(table);
        }
        PatchOp::InsertTableRow {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            row,
        } => {
            let table = get_table_mut(doc, *section_idx, *para_idx, *run_idx)?;
            if *row_idx > table.rows.len() {
                return Err(PatchError::TableRowOutOfBounds {
                    row_idx: *row_idx,
                    len: table.rows.len(),
                });
            }
            table.rows.insert(*row_idx, (**row).clone());
            table.row_count = table.rows.len() as u16;
        }
        PatchOp::DeleteTableRow {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            ..
        } => {
            let table = get_table_mut(doc, *section_idx, *para_idx, *run_idx)?;
            if *row_idx >= table.rows.len() {
                return Err(PatchError::TableRowOutOfBounds {
                    row_idx: *row_idx,
                    len: table.rows.len(),
                });
            }
            table.rows.remove(*row_idx);
            table.row_count = table.rows.len() as u16;
        }
        PatchOp::MoveTableRow {
            section_idx,
            para_idx,
            run_idx,
            from_row,
            to_row,
        } => {
            let table = get_table_mut(doc, *section_idx, *para_idx, *run_idx)?;
            let len = table.rows.len();
            if *from_row >= len || *to_row >= len {
                return Err(PatchError::InvalidMove {
                    from: *from_row,
                    to: *to_row,
                    len,
                });
            }
            let row = table.rows.remove(*from_row);
            table.rows.insert(*to_row, row);
        }
        PatchOp::InsertTableCol {
            section_idx,
            para_idx,
            run_idx,
            col_idx,
            cells,
        } => {
            let table = get_table_mut(doc, *section_idx, *para_idx, *run_idx)?;
            if cells.len() != table.rows.len() {
                return Err(PatchError::InvalidTableColumnOp {
                    col_idx: *col_idx,
                    reason: format!(
                        "cell count {} does not match table row count {}",
                        cells.len(),
                        table.rows.len()
                    ),
                });
            }
            for (row, cell) in table.rows.iter_mut().zip(cells.iter()) {
                if *col_idx > row.cells.len() {
                    return Err(PatchError::InvalidTableColumnOp {
                        col_idx: *col_idx,
                        reason: format!("col_idx exceeds row len {}", row.cells.len()),
                    });
                }
                row.cells.insert(*col_idx, cell.clone());
            }
            table.col_count = table.col_count.saturating_add(1);
        }
        PatchOp::DeleteTableCol {
            section_idx,
            para_idx,
            run_idx,
            col_idx,
            cells,
        } => {
            let table = get_table_mut(doc, *section_idx, *para_idx, *run_idx)?;
            if cells.len() != table.rows.len() {
                return Err(PatchError::InvalidTableColumnOp {
                    col_idx: *col_idx,
                    reason: format!(
                        "cell count {} does not match table row count {}",
                        cells.len(),
                        table.rows.len()
                    ),
                });
            }
            for row in &mut table.rows {
                if *col_idx >= row.cells.len() {
                    return Err(PatchError::InvalidTableColumnOp {
                        col_idx: *col_idx,
                        reason: format!("col_idx out of bounds for row len {}", row.cells.len()),
                    });
                }
                row.cells.remove(*col_idx);
            }
            table.col_count = table.col_count.saturating_sub(1);
        }
        PatchOp::UpdateTableCell {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            cell_idx,
            new,
            ..
        } => {
            let table = get_table_mut(doc, *section_idx, *para_idx, *run_idx)?;
            let r_len = table.rows.len();
            let row = table
                .rows
                .get_mut(*row_idx)
                .ok_or(PatchError::TableRowOutOfBounds {
                    row_idx: *row_idx,
                    len: r_len,
                })?;
            let c_len = row.cells.len();
            let cell = row
                .cells
                .get_mut(*cell_idx)
                .ok_or(PatchError::TableCellOutOfBounds {
                    row_idx: *row_idx,
                    cell_idx: *cell_idx,
                    len: c_len,
                })?;
            *cell = (**new).clone();
        }
        PatchOp::SetTableCellSpan {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            cell_idx,
            new_col_span,
            new_row_span,
            ..
        } => {
            let table = get_table_mut(doc, *section_idx, *para_idx, *run_idx)?;
            let r_len = table.rows.len();
            let row = table
                .rows
                .get_mut(*row_idx)
                .ok_or(PatchError::TableRowOutOfBounds {
                    row_idx: *row_idx,
                    len: r_len,
                })?;
            let c_len = row.cells.len();
            let cell = row
                .cells
                .get_mut(*cell_idx)
                .ok_or(PatchError::TableCellOutOfBounds {
                    row_idx: *row_idx,
                    cell_idx: *cell_idx,
                    len: c_len,
                })?;
            cell.col_span = *new_col_span;
            cell.row_span = *new_row_span;
        }
    }
    Ok(())
}

// ── Patch Inversion Engine ──────────────────────────────────────────────────

/// Compute the exact algebraic inverse of `patch`.
///
/// Guarantees: for any documents `A` and `B`, if `P = diff_documents(&A, &B)`, then
/// `apply_patch(&mut B_clone, &invert_patch(&P))` yields `A` with exact SHA-256 verification.
pub fn invert_patch(patch: &DocPatch) -> DocPatch {
    let inverted_ops: Vec<PatchOp> = patch.ops.iter().rev().map(invert_op).collect();
    let stats = compute_stats_from_ops(&inverted_ops);
    DocPatch {
        schema_version: patch.schema_version,
        base_hash: patch.target_hash,
        target_hash: patch.base_hash,
        base_semantic_hash: patch.target_semantic_hash,
        target_semantic_hash: patch.base_semantic_hash,
        description: format!("Inverse of: {}", patch.description),
        ops: inverted_ops,
        stats,
    }
}

fn invert_op(op: &PatchOp) -> PatchOp {
    match op {
        PatchOp::SetDocumentFormat { old, new } => PatchOp::SetDocumentFormat {
            old: *new,
            new: *old,
        },
        PatchOp::SetDocumentVersion { old, new } => PatchOp::SetDocumentVersion {
            old: *new,
            new: *old,
        },
        PatchOp::UpdateMetadataField {
            field,
            old_value,
            new_value,
        } => PatchOp::UpdateMetadataField {
            field: *field,
            old_value: new_value.clone(),
            new_value: old_value.clone(),
        },
        PatchOp::SetUnsupportedElements { old, new } => PatchOp::SetUnsupportedElements {
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::UpsertFont { index, old, new } => PatchOp::UpsertFont {
            index: *index,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::UpsertCharShape { index, old, new } => PatchOp::UpsertCharShape {
            index: *index,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::PatchCharShapeFields { index, changes } => PatchOp::PatchCharShapeFields {
            index: *index,
            changes: changes
                .iter()
                .rev()
                .map(CharShapeFieldDelta::invert)
                .collect(),
        },
        PatchOp::UpsertParaShape { index, old, new } => PatchOp::UpsertParaShape {
            index: *index,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::PatchParaShapeFields { index, changes } => PatchOp::PatchParaShapeFields {
            index: *index,
            changes: changes
                .iter()
                .rev()
                .map(ParaShapeFieldDelta::invert)
                .collect(),
        },
        PatchOp::UpsertBorderFill { index, old, new } => PatchOp::UpsertBorderFill {
            index: *index,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::UpsertStyleDef { index, old, new } => PatchOp::UpsertStyleDef {
            index: *index,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::UpsertTabDef { index, old, new } => PatchOp::UpsertTabDef {
            index: *index,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::UpsertNumberingDef { index, old, new } => PatchOp::UpsertNumberingDef {
            index: *index,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::UpsertBulletDef { index, old, new } => PatchOp::UpsertBulletDef {
            index: *index,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::UpsertBinData { index, old, new } => PatchOp::UpsertBinData {
            index: *index,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::InsertSection {
            section_idx,
            section,
        } => PatchOp::DeleteSection {
            section_idx: *section_idx,
            section: section.clone(),
        },
        PatchOp::DeleteSection {
            section_idx,
            section,
        } => PatchOp::InsertSection {
            section_idx: *section_idx,
            section: section.clone(),
        },
        PatchOp::UpdateSectionPageSetup { section_idx, delta } => PatchOp::UpdateSectionPageSetup {
            section_idx: *section_idx,
            delta: Box::new(delta.invert()),
        },
        PatchOp::UpdateSectionFurniture { section_idx, delta } => PatchOp::UpdateSectionFurniture {
            section_idx: *section_idx,
            delta: Box::new(delta.invert()),
        },
        PatchOp::InsertParagraph {
            section_idx,
            para_idx,
            paragraph,
        } => PatchOp::DeleteParagraph {
            section_idx: *section_idx,
            para_idx: *para_idx,
            paragraph: paragraph.clone(),
        },
        PatchOp::DeleteParagraph {
            section_idx,
            para_idx,
            paragraph,
        } => PatchOp::InsertParagraph {
            section_idx: *section_idx,
            para_idx: *para_idx,
            paragraph: paragraph.clone(),
        },
        PatchOp::MoveParagraph {
            section_idx,
            from_idx,
            to_idx,
        } => PatchOp::MoveParagraph {
            section_idx: *section_idx,
            from_idx: *to_idx,
            to_idx: *from_idx,
        },
        PatchOp::ReplaceParagraph {
            section_idx,
            para_idx,
            old,
            new,
        } => PatchOp::ReplaceParagraph {
            section_idx: *section_idx,
            para_idx: *para_idx,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::UpdateParagraphAttrs {
            section_idx,
            para_idx,
            delta,
        } => PatchOp::UpdateParagraphAttrs {
            section_idx: *section_idx,
            para_idx: *para_idx,
            delta: Box::new(delta.invert()),
        },
        PatchOp::InsertRun {
            section_idx,
            para_idx,
            run_idx,
            run,
        } => PatchOp::DeleteRun {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            run: run.clone(),
        },
        PatchOp::DeleteRun {
            section_idx,
            para_idx,
            run_idx,
            run,
        } => PatchOp::InsertRun {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            run: run.clone(),
        },
        PatchOp::ReplaceRun {
            section_idx,
            para_idx,
            run_idx,
            old,
            new,
        } => PatchOp::ReplaceRun {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::EditRunText {
            section_idx,
            para_idx,
            run_idx,
            byte_offset,
            old_text,
            new_text,
        } => PatchOp::EditRunText {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            byte_offset: *byte_offset,
            old_text: new_text.clone(),
            new_text: old_text.clone(),
        },
        PatchOp::SetRunCharShape {
            section_idx,
            para_idx,
            run_idx,
            old_char_shape_id,
            new_char_shape_id,
        } => PatchOp::SetRunCharShape {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            old_char_shape_id: *new_char_shape_id,
            new_char_shape_id: *old_char_shape_id,
        },
        PatchOp::UpdateTableProps {
            section_idx,
            para_idx,
            run_idx,
            old,
            new,
        } => PatchOp::UpdateTableProps {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::InsertTableRow {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            row,
        } => PatchOp::DeleteTableRow {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            row_idx: *row_idx,
            row: row.clone(),
        },
        PatchOp::DeleteTableRow {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            row,
        } => PatchOp::InsertTableRow {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            row_idx: *row_idx,
            row: row.clone(),
        },
        PatchOp::MoveTableRow {
            section_idx,
            para_idx,
            run_idx,
            from_row,
            to_row,
        } => PatchOp::MoveTableRow {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            from_row: *to_row,
            to_row: *from_row,
        },
        PatchOp::InsertTableCol {
            section_idx,
            para_idx,
            run_idx,
            col_idx,
            cells,
        } => PatchOp::DeleteTableCol {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            col_idx: *col_idx,
            cells: cells.clone(),
        },
        PatchOp::DeleteTableCol {
            section_idx,
            para_idx,
            run_idx,
            col_idx,
            cells,
        } => PatchOp::InsertTableCol {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            col_idx: *col_idx,
            cells: cells.clone(),
        },
        PatchOp::UpdateTableCell {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            cell_idx,
            old,
            new,
        } => PatchOp::UpdateTableCell {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            row_idx: *row_idx,
            cell_idx: *cell_idx,
            old: new.clone(),
            new: old.clone(),
        },
        PatchOp::SetTableCellSpan {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            cell_idx,
            old_col_span,
            new_col_span,
            old_row_span,
            new_row_span,
        } => PatchOp::SetTableCellSpan {
            section_idx: *section_idx,
            para_idx: *para_idx,
            run_idx: *run_idx,
            row_idx: *row_idx,
            cell_idx: *cell_idx,
            old_col_span: *new_col_span,
            new_col_span: *old_col_span,
            old_row_span: *new_row_span,
            new_row_span: *old_row_span,
        },
    }
}

fn compute_stats_from_ops(ops: &[PatchOp]) -> DiffStats {
    let mut s = DiffStats {
        total_ops: ops.len(),
        ..DiffStats::default()
    };
    for op in ops {
        match op {
            PatchOp::SetDocumentFormat { .. }
            | PatchOp::SetDocumentVersion { .. }
            | PatchOp::UpdateMetadataField { .. }
            | PatchOp::SetUnsupportedElements { .. } => s.metadata_fields_changed += 1,
            PatchOp::UpsertFont { .. } => s.fonts_upserted += 1,
            PatchOp::UpsertCharShape { .. } | PatchOp::PatchCharShapeFields { .. } => {
                s.char_shapes_upserted += 1
            }
            PatchOp::UpsertParaShape { .. } | PatchOp::PatchParaShapeFields { .. } => {
                s.para_shapes_upserted += 1
            }
            PatchOp::UpsertBorderFill { .. } => s.border_fills_upserted += 1,
            PatchOp::UpsertStyleDef { .. }
            | PatchOp::UpsertTabDef { .. }
            | PatchOp::UpsertNumberingDef { .. }
            | PatchOp::UpsertBulletDef { .. } => s.styles_upserted += 1,
            PatchOp::UpsertBinData { .. } => s.bin_data_upserted += 1,
            PatchOp::InsertSection { .. } => s.sections_added += 1,
            PatchOp::DeleteSection { .. } => s.sections_removed += 1,
            PatchOp::UpdateSectionPageSetup { .. } => s.page_setups_changed += 1,
            PatchOp::UpdateSectionFurniture { .. } => s.headers_footers_changed += 1,
            PatchOp::InsertParagraph { .. } => s.paragraphs_inserted += 1,
            PatchOp::DeleteParagraph { .. } => s.paragraphs_deleted += 1,
            PatchOp::MoveParagraph { .. } => s.paragraphs_moved += 1,
            PatchOp::ReplaceParagraph { .. } => s.paragraphs_replaced += 1,
            PatchOp::UpdateParagraphAttrs { .. } => s.paragraphs_modified += 1,
            PatchOp::InsertRun { .. } => s.runs_inserted += 1,
            PatchOp::DeleteRun { .. } => s.runs_deleted += 1,
            PatchOp::ReplaceRun { .. } => s.runs_replaced += 1,
            PatchOp::EditRunText { .. } => s.runs_text_edited += 1,
            PatchOp::SetRunCharShape { .. } => s.runs_style_changed += 1,
            PatchOp::UpdateTableProps { .. } => s.table_cells_modified += 1,
            PatchOp::InsertTableRow { .. } => s.table_rows_inserted += 1,
            PatchOp::DeleteTableRow { .. } => s.table_rows_deleted += 1,
            PatchOp::MoveTableRow { .. } => s.table_rows_moved += 1,
            PatchOp::InsertTableCol { .. } => s.table_cols_inserted += 1,
            PatchOp::DeleteTableCol { .. } => s.table_cols_deleted += 1,
            PatchOp::UpdateTableCell { .. } => s.table_cells_modified += 1,
            PatchOp::SetTableCellSpan { .. } => s.table_merges_changed += 1,
        }
    }
    s
}
