//! Reversible Structural Delta Patch Format (`H2DP`).
//!
//! Computes compact, deterministic, forward-and-reverse structural patches between two
//! [`Document`] states with strict SHA-256 pre-state and post-state preconditions so a patch
//! can **never** apply silently to the wrong document version.
//!
//! ## Binary Wire Format (`H2DP`)
//! ```text
//! [0..4]     Magic:             b"H2DP"
//! [4..6]     Schema version:    u16 LE (currently 1)
//! [6..8]     Flags:             u16 LE (bit 0 = raw-deflate compressed H2AST body)
//! [8..40]    Pre-state SHA-256  ([u8; 32])
//! [40..72]   Post-state SHA-256 ([u8; 32])
//! [72..N-4]  Body:              H2AST-encoded `DeltaPatch` payload
//! [N-4..N]   CRC32:             u32 LE (IEEE 802.3 over bytes [0..N-4])
//! ```
//!
//! 100% clean-room, WASM-safe, and byte-deterministic.

use crate::error::{Hwp2xError, Result};
use crate::model::{
    BinDataItem, BorderFill, BulletDef, CharShape, ColumnDef, Document, DocumentFormat,
    DocumentSummary, DocumentVersion, FontFace, HeaderFooter, InlineControl, LineSeg, MasterPage,
    NumberingDef, PageDef, ParaShape, Paragraph, Run, Section, StyleDef, TabDef, TableCell,
    TablePageBreak, TextWrapMode, VerticalTextMode,
};
use crate::serializer::office_pro::canonicalizer::document_exact_sha256;
use crate::serializer::pro::ast_codec::{H2astOptions, decode_value_binary, encode_value_binary};
use crate::serializer::pro::{crc32_ieee, hex_encode_32};
use crate::units::{HwpUnit, Margins};
use serde::{Deserialize, Serialize};

/// 4-byte `H2DP` delta patch binary magic header.
pub const H2DP_MAGIC: [u8; 4] = *b"H2DP";

/// Current `H2DP` wire schema version.
pub const H2DP_SCHEMA_VERSION: u16 = 1;

/// Flag bit indicating the inner `H2AST` body is deflate-compressed.
pub const H2DP_FLAG_DEFLATE: u16 = 1 << 0;

const H2DP_HEADER_LEN: usize = 72; // 4 magic + 2 ver + 2 flags + 32 pre + 32 post
const H2DP_TRAILER_LEN: usize = 4; // 4 CRC32
const H2DP_MIN_FRAME_LEN: usize = H2DP_HEADER_LEN + H2DP_TRAILER_LEN;
const KNOWN_FLAGS_MASK: u16 = H2DP_FLAG_DEFLATE;

/// Options controlling `H2DP` binary encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeltaPatchOptions {
    /// Deflate-compress the inner H2AST-encoded patch body (default: `true`).
    pub compress: bool,
}

impl Default for DeltaPatchOptions {
    fn default() -> Self {
        Self { compress: true }
    }
}

/// Decoded header metadata from an `H2DP` binary envelope (without decoding the patch ops).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct H2dpHeader {
    pub magic: [u8; 4],
    pub schema_version: u16,
    pub flags: u16,
    pub pre_state_sha256: [u8; 32],
    pub post_state_sha256: [u8; 32],
    pub body_len: usize,
    pub crc32: u32,
}

impl H2dpHeader {
    #[inline]
    pub const fn is_compressed(&self) -> bool {
        (self.flags & H2DP_FLAG_DEFLATE) != 0
    }
}

/// Complete reversible structural delta patch with cryptographic pre/post state preconditions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeltaPatch {
    pub schema_version: u16,
    #[serde(with = "hex_32")]
    pub pre_state_sha256: [u8; 32],
    #[serde(with = "hex_32")]
    pub post_state_sha256: [u8; 32],
    pub ops: Vec<DeltaOp>,
}

impl DeltaPatch {
    /// Returns `true` when the patch contains zero operations (identity transition).
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Number of top-level structural operations in this patch.
    pub fn op_count(&self) -> usize {
        self.ops.len()
    }

    /// Lowercase 64-character hex string of `pre_state_sha256`.
    pub fn pre_state_hex(&self) -> String {
        hex_encode_32(&self.pre_state_sha256)
    }

    /// Lowercase 64-character hex string of `post_state_sha256`.
    pub fn post_state_hex(&self) -> String {
        hex_encode_32(&self.post_state_sha256)
    }

    /// Produce the exact algebraic inverse patch mapping `new -> old`.
    pub fn invert(&self) -> Self {
        invert_delta_patch(self)
    }
}

/// Generic reversible vector splice/replace operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum VecDeltaOp<T> {
    Replace { index: usize, old: T, new: T },
    Insert { index: usize, items: Vec<T> },
    Delete { index: usize, items: Vec<T> },
}

/// Section-level metadata excluding `paragraphs` (diffed separately).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SectionMeta {
    pub index: usize,
    pub page_def: PageDef,
    pub column_def: ColumnDef,
    pub vertical_mode: VerticalTextMode,
    pub headers: Vec<HeaderFooter>,
    pub footers: Vec<HeaderFooter>,
    pub master_pages: Vec<MasterPage>,
}

impl SectionMeta {
    fn from_section(sec: &Section) -> Self {
        Self {
            index: sec.index,
            page_def: sec.page_def,
            column_def: sec.column_def,
            vertical_mode: sec.vertical_mode,
            headers: sec.headers.clone(),
            footers: sec.footers.clone(),
            master_pages: sec.master_pages.clone(),
        }
    }

    fn apply_to(&self, sec: &mut Section) {
        sec.index = self.index;
        sec.page_def = self.page_def;
        sec.column_def = self.column_def;
        sec.vertical_mode = self.vertical_mode;
        sec.headers = self.headers.clone();
        sec.footers = self.footers.clone();
        sec.master_pages = self.master_pages.clone();
    }
}

/// Paragraph-level metadata excluding `runs` and `line_segs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParagraphMeta {
    pub id: u32,
    pub para_shape_id: u16,
    pub style_id: u16,
    pub page_break: bool,
    pub column_break: bool,
}

impl ParagraphMeta {
    fn from_para(p: &Paragraph) -> Self {
        Self {
            id: p.id,
            para_shape_id: p.para_shape_id,
            style_id: p.style_id,
            page_break: p.page_break,
            column_break: p.column_break,
        }
    }

    fn apply_to(&self, p: &mut Paragraph) {
        p.id = self.id;
        p.para_shape_id = self.para_shape_id;
        p.style_id = self.style_id;
        p.page_break = self.page_break;
        p.column_break = self.column_break;
    }
}

/// Table-level metadata excluding `rows`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableMeta {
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

impl TableMeta {
    fn from_table(t: &crate::model::Table) -> Self {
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

    fn apply_to(&self, t: &mut crate::model::Table) {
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

/// Granular reversible table edit operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TableDeltaOp {
    SetMeta {
        old: TableMeta,
        new: TableMeta,
    },
    PatchRowCells {
        row_index: usize,
        ops: Vec<VecDeltaOp<TableCell>>,
    },
}

/// Granular reversible paragraph edit operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ParaDeltaOp {
    SetMeta {
        old: ParagraphMeta,
        new: ParagraphMeta,
    },
    SetLineSegs {
        old: Vec<LineSeg>,
        new: Vec<LineSeg>,
    },
    PatchRunText {
        run_index: usize,
        byte_offset: usize,
        old_text: String,
        new_text: String,
    },
    PatchTable {
        run_index: usize,
        ops: Vec<TableDeltaOp>,
    },
    ReplaceRun {
        index: usize,
        old: Box<Run>,
        new: Box<Run>,
    },
    InsertRuns {
        index: usize,
        runs: Vec<Run>,
    },
    DeleteRuns {
        index: usize,
        runs: Vec<Run>,
    },
}

/// Top-level reversible structural document operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DeltaOp {
    SetFormat {
        old: DocumentFormat,
        new: DocumentFormat,
    },
    SetVersion {
        old: DocumentVersion,
        new: DocumentVersion,
    },
    SetSummary {
        old: DocumentSummary,
        new: DocumentSummary,
    },
    SetUnsupportedElements {
        old: Vec<String>,
        new: Vec<String>,
    },
    PatchFonts(Vec<VecDeltaOp<FontFace>>),
    PatchCharShapes(Vec<VecDeltaOp<CharShape>>),
    PatchParaShapes(Vec<VecDeltaOp<ParaShape>>),
    PatchTabDefs(Vec<VecDeltaOp<TabDef>>),
    PatchBorderFills(Vec<VecDeltaOp<BorderFill>>),
    PatchStyles(Vec<VecDeltaOp<StyleDef>>),
    PatchNumberings(Vec<VecDeltaOp<NumberingDef>>),
    PatchBullets(Vec<VecDeltaOp<BulletDef>>),
    PatchBinData(Vec<VecDeltaOp<BinDataItem>>),
    InsertSections {
        index: usize,
        sections: Vec<Section>,
    },
    DeleteSections {
        index: usize,
        sections: Vec<Section>,
    },
    SetSectionMeta {
        section_index: usize,
        old: SectionMeta,
        new: SectionMeta,
    },
    InsertParagraphs {
        section_index: usize,
        index: usize,
        paragraphs: Vec<Paragraph>,
    },
    DeleteParagraphs {
        section_index: usize,
        index: usize,
        paragraphs: Vec<Paragraph>,
    },
    ModifyParagraph {
        section_index: usize,
        para_index: usize,
        ops: Vec<ParaDeltaOp>,
    },
}

/// Compute the deterministic exact-state SHA-256 digest of `doc` (no normalization).
pub fn document_state_sha256(doc: &Document) -> [u8; 32] {
    document_exact_sha256(doc)
}

/// Exact structural equality check between two `Document` instances (using deterministic `H2AST`).
pub fn documents_exact_equal(a: &Document, b: &Document) -> bool {
    value_exact_equal(a, b)
}

/// Compute a compact, reversible [`DeltaPatch`] transforming `old` into `new`.
pub fn compute_delta_patch(old: &Document, new: &Document) -> DeltaPatch {
    let pre_state_sha256 = document_state_sha256(old);
    let post_state_sha256 = document_state_sha256(new);

    let mut ops = Vec::new();
    if pre_state_sha256 == post_state_sha256 && documents_exact_equal(old, new) {
        return DeltaPatch {
            schema_version: H2DP_SCHEMA_VERSION,
            pre_state_sha256,
            post_state_sha256,
            ops,
        };
    }

    if old.format != new.format {
        ops.push(DeltaOp::SetFormat {
            old: old.format,
            new: new.format,
        });
    }
    if old.version != new.version {
        ops.push(DeltaOp::SetVersion {
            old: old.version,
            new: new.version,
        });
    }
    if !value_exact_equal(&old.summary, &new.summary) {
        ops.push(DeltaOp::SetSummary {
            old: old.summary.clone(),
            new: new.summary.clone(),
        });
    }
    if old.unsupported_elements != new.unsupported_elements {
        ops.push(DeltaOp::SetUnsupportedElements {
            old: old.unsupported_elements.clone(),
            new: new.unsupported_elements.clone(),
        });
    }

    // DocInfo tables (fine-grained per-table vector diffs).
    push_vec_op(
        &old.doc_info.fonts,
        &new.doc_info.fonts,
        DeltaOp::PatchFonts,
        &mut ops,
    );
    push_vec_op(
        &old.doc_info.char_shapes,
        &new.doc_info.char_shapes,
        DeltaOp::PatchCharShapes,
        &mut ops,
    );
    push_vec_op(
        &old.doc_info.para_shapes,
        &new.doc_info.para_shapes,
        DeltaOp::PatchParaShapes,
        &mut ops,
    );
    push_vec_op(
        &old.doc_info.tab_defs,
        &new.doc_info.tab_defs,
        DeltaOp::PatchTabDefs,
        &mut ops,
    );
    push_vec_op(
        &old.doc_info.border_fills,
        &new.doc_info.border_fills,
        DeltaOp::PatchBorderFills,
        &mut ops,
    );
    push_vec_op(
        &old.doc_info.styles,
        &new.doc_info.styles,
        DeltaOp::PatchStyles,
        &mut ops,
    );
    push_vec_op(
        &old.doc_info.numberings,
        &new.doc_info.numberings,
        DeltaOp::PatchNumberings,
        &mut ops,
    );
    push_vec_op(
        &old.doc_info.bullets,
        &new.doc_info.bullets,
        DeltaOp::PatchBullets,
        &mut ops,
    );
    push_vec_op(
        &old.doc_info.bin_data,
        &new.doc_info.bin_data,
        DeltaOp::PatchBinData,
        &mut ops,
    );

    // Sections (common prefix/suffix matching + granular paragraph/run/table diffing).
    diff_sections(&old.sections, &new.sections, &mut ops);

    DeltaPatch {
        schema_version: H2DP_SCHEMA_VERSION,
        pre_state_sha256,
        post_state_sha256,
        ops,
    }
}

/// Apply `patch` to `doc`, returning a new [`Document`] on success.
///
/// Enforces:
/// 1. `patch.schema_version == H2DP_SCHEMA_VERSION`.
/// 2. `document_state_sha256(doc) == patch.pre_state_sha256` BEFORE any edit.
/// 3. Per-operation local precondition checks (every replaced/deleted slice must match).
/// 4. `document_state_sha256(&result) == patch.post_state_sha256` AFTER all edits.
pub fn apply_delta_patch(doc: &Document, patch: &DeltaPatch) -> Result<Document> {
    let mut out = doc.clone();
    apply_delta_patch_in_place(&mut out, patch)?;
    Ok(out)
}

/// Atomically apply `patch` to `doc` in-place (on any error, `doc` is left untouched).
pub fn apply_delta_patch_in_place(doc: &mut Document, patch: &DeltaPatch) -> Result<()> {
    if patch.schema_version != H2DP_SCHEMA_VERSION {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Unsupported H2DP delta patch schema version {} (expected {})",
            patch.schema_version, H2DP_SCHEMA_VERSION
        )));
    }

    let actual_pre = document_state_sha256(doc);
    if actual_pre != patch.pre_state_sha256 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "H2DP pre-state SHA-256 precondition mismatch: expected {}, actual {}",
            hex_encode_32(&patch.pre_state_sha256),
            hex_encode_32(&actual_pre)
        )));
    }

    // Apply atomically on a working clone so a mid-patch error never leaves partial mutations.
    let mut work = doc.clone();
    for (idx, op) in patch.ops.iter().enumerate() {
        apply_op(&mut work, op)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("H2DP op[{idx}] failed: {e}")))?;
    }

    let actual_post = document_state_sha256(&work);
    if actual_post != patch.post_state_sha256 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "H2DP post-state SHA-256 verification failed: expected {}, actual {}",
            hex_encode_32(&patch.post_state_sha256),
            hex_encode_32(&actual_post)
        )));
    }

    *doc = work;
    Ok(())
}

/// Compute the exact inverse [`DeltaPatch`] (`new -> old`).
pub fn invert_delta_patch(patch: &DeltaPatch) -> DeltaPatch {
    DeltaPatch {
        schema_version: patch.schema_version,
        pre_state_sha256: patch.post_state_sha256,
        post_state_sha256: patch.pre_state_sha256,
        ops: patch.ops.iter().rev().map(invert_op).collect(),
    }
}

/// Encode a [`DeltaPatch`] into the compact `H2DP` binary wire format (compressed by default).
pub fn encode_delta_patch_binary(patch: &DeltaPatch) -> Result<Vec<u8>> {
    encode_delta_patch_binary_with_options(patch, &DeltaPatchOptions::default())
}

/// Encode a [`DeltaPatch`] into the `H2DP` binary wire format with explicit options.
pub fn encode_delta_patch_binary_with_options(
    patch: &DeltaPatch,
    opts: &DeltaPatchOptions,
) -> Result<Vec<u8>> {
    let body = encode_value_binary(
        patch,
        &H2astOptions {
            compress: opts.compress,
        },
    )?;
    let flags: u16 = if opts.compress { H2DP_FLAG_DEFLATE } else { 0 };

    let mut out = Vec::with_capacity(H2DP_HEADER_LEN + body.len() + H2DP_TRAILER_LEN);
    out.extend_from_slice(&H2DP_MAGIC);
    out.extend_from_slice(&patch.schema_version.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&patch.pre_state_sha256);
    out.extend_from_slice(&patch.post_state_sha256);
    out.extend_from_slice(&body);

    let crc = crc32_ieee(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    Ok(out)
}

/// Inspect and CRC-verify the header of an `H2DP` binary payload without decoding operations.
pub fn inspect_delta_patch_binary(bytes: &[u8]) -> Result<H2dpHeader> {
    if bytes.len() < H2DP_MIN_FRAME_LEN {
        return Err(Hwp2xError::InvalidFormat(format!(
            "H2DP binary payload truncated: {} bytes (minimum {H2DP_MIN_FRAME_LEN})",
            bytes.len()
        )));
    }
    if bytes[0..4] != H2DP_MAGIC {
        return Err(Hwp2xError::InvalidFormat(
            "Invalid H2DP magic header (expected 'H2DP')".to_string(),
        ));
    }

    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != H2DP_SCHEMA_VERSION {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Unsupported H2DP schema version {version} (expected {H2DP_SCHEMA_VERSION})"
        )));
    }
    let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
    if (flags & !KNOWN_FLAGS_MASK) != 0 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Unknown H2DP header flags: 0x{flags:04x}"
        )));
    }

    let payload_end = bytes.len() - H2DP_TRAILER_LEN;
    let stored_crc = u32::from_le_bytes([
        bytes[payload_end],
        bytes[payload_end + 1],
        bytes[payload_end + 2],
        bytes[payload_end + 3],
    ]);
    let computed_crc = crc32_ieee(&bytes[..payload_end]);
    if stored_crc != computed_crc {
        return Err(Hwp2xError::InvalidFormat(format!(
            "H2DP CRC32 checksum mismatch: stored=0x{stored_crc:08x}, computed=0x{computed_crc:08x}"
        )));
    }

    let mut pre = [0u8; 32];
    let mut post = [0u8; 32];
    pre.copy_from_slice(&bytes[8..40]);
    post.copy_from_slice(&bytes[40..72]);

    Ok(H2dpHeader {
        magic: H2DP_MAGIC,
        schema_version: version,
        flags,
        pre_state_sha256: pre,
        post_state_sha256: post,
        body_len: payload_end - H2DP_HEADER_LEN,
        crc32: stored_crc,
    })
}

/// Decode and integrity-verify a [`DeltaPatch`] from an `H2DP` binary payload.
pub fn decode_delta_patch_binary(bytes: &[u8]) -> Result<DeltaPatch> {
    let header = inspect_delta_patch_binary(bytes)?;
    let body = &bytes[H2DP_HEADER_LEN..bytes.len() - H2DP_TRAILER_LEN];
    let patch: DeltaPatch = decode_value_binary(body)?;
    if patch.pre_state_sha256 != header.pre_state_sha256
        || patch.post_state_sha256 != header.post_state_sha256
    {
        return Err(Hwp2xError::InvalidFormat(
            "H2DP envelope SHA-256 header disagrees with decoded patch body".to_string(),
        ));
    }
    Ok(patch)
}

/// Serialize a [`DeltaPatch`] to deterministic pretty JSON.
pub fn encode_delta_patch_json(patch: &DeltaPatch) -> Result<String> {
    serde_json::to_string_pretty(patch)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("H2DP JSON encode failed: {e}")))
}

/// Deserialize a [`DeltaPatch`] from JSON.
pub fn decode_delta_patch_json(json: &str) -> Result<DeltaPatch> {
    serde_json::from_str(json)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("H2DP JSON decode failed: {e}")))
}

// ── Diffing Internals ───────────────────────────────────────────────────────

fn value_exact_equal<T: Serialize>(a: &T, b: &T) -> bool {
    let opts = H2astOptions { compress: false };
    match (encode_value_binary(a, &opts), encode_value_binary(b, &opts)) {
        (Ok(ba), Ok(bb)) => ba == bb,
        _ => false,
    }
}

fn diff_vec<T: Clone + Serialize>(old: &[T], new: &[T]) -> Vec<VecDeltaOp<T>> {
    let prefix = common_prefix_len(old, new);
    let old_rem = &old[prefix..];
    let new_rem = &new[prefix..];
    let suffix = common_suffix_len(old_rem, new_rem);

    let old_mid = &old_rem[..old_rem.len() - suffix];
    let new_mid = &new_rem[..new_rem.len() - suffix];

    let mut ops = Vec::new();
    let paired = old_mid.len().min(new_mid.len());
    for i in 0..paired {
        if !value_exact_equal(&old_mid[i], &new_mid[i]) {
            ops.push(VecDeltaOp::Replace {
                index: prefix + i,
                old: old_mid[i].clone(),
                new: new_mid[i].clone(),
            });
        }
    }
    if old_mid.len() > paired {
        ops.push(VecDeltaOp::Delete {
            index: prefix + paired,
            items: old_mid[paired..].to_vec(),
        });
    } else if new_mid.len() > paired {
        ops.push(VecDeltaOp::Insert {
            index: prefix + paired,
            items: new_mid[paired..].to_vec(),
        });
    }
    ops
}

fn push_vec_op<T: Clone + Serialize>(
    old: &[T],
    new: &[T],
    wrap: fn(Vec<VecDeltaOp<T>>) -> DeltaOp,
    out: &mut Vec<DeltaOp>,
) {
    let vops = diff_vec(old, new);
    if !vops.is_empty() {
        out.push(wrap(vops));
    }
}

fn diff_sections(old: &[Section], new: &[Section], out: &mut Vec<DeltaOp>) {
    let prefix = common_prefix_len(old, new);
    let old_rem = &old[prefix..];
    let new_rem = &new[prefix..];
    let suffix = common_suffix_len(old_rem, new_rem);

    let old_mid = &old_rem[..old_rem.len() - suffix];
    let new_mid = &new_rem[..new_rem.len() - suffix];

    let paired = old_mid.len().min(new_mid.len());
    for i in 0..paired {
        let sec_idx = prefix + i;
        let osec = &old_mid[i];
        let nsec = &new_mid[i];

        let ometa = SectionMeta::from_section(osec);
        let nmeta = SectionMeta::from_section(nsec);
        if !value_exact_equal(&ometa, &nmeta) {
            out.push(DeltaOp::SetSectionMeta {
                section_index: sec_idx,
                old: ometa,
                new: nmeta,
            });
        }

        diff_paragraphs(sec_idx, &osec.paragraphs, &nsec.paragraphs, out);
    }

    if old_mid.len() > paired {
        out.push(DeltaOp::DeleteSections {
            index: prefix + paired,
            sections: old_mid[paired..].to_vec(),
        });
    } else if new_mid.len() > paired {
        out.push(DeltaOp::InsertSections {
            index: prefix + paired,
            sections: new_mid[paired..].to_vec(),
        });
    }
}

fn diff_paragraphs(
    section_index: usize,
    old: &[Paragraph],
    new: &[Paragraph],
    out: &mut Vec<DeltaOp>,
) {
    let prefix = common_prefix_len(old, new);
    let old_rem = &old[prefix..];
    let new_rem = &new[prefix..];
    let suffix = common_suffix_len(old_rem, new_rem);

    let old_mid = &old_rem[..old_rem.len() - suffix];
    let new_mid = &new_rem[..new_rem.len() - suffix];

    let paired = old_mid.len().min(new_mid.len());
    for i in 0..paired {
        let para_index = prefix + i;
        let pops = diff_single_paragraph(&old_mid[i], &new_mid[i]);
        if !pops.is_empty() {
            out.push(DeltaOp::ModifyParagraph {
                section_index,
                para_index,
                ops: pops,
            });
        }
    }

    if old_mid.len() > paired {
        out.push(DeltaOp::DeleteParagraphs {
            section_index,
            index: prefix + paired,
            paragraphs: old_mid[paired..].to_vec(),
        });
    } else if new_mid.len() > paired {
        out.push(DeltaOp::InsertParagraphs {
            section_index,
            index: prefix + paired,
            paragraphs: new_mid[paired..].to_vec(),
        });
    }
}

fn diff_single_paragraph(old: &Paragraph, new: &Paragraph) -> Vec<ParaDeltaOp> {
    let mut ops = Vec::new();
    let ometa = ParagraphMeta::from_para(old);
    let nmeta = ParagraphMeta::from_para(new);
    if ometa != nmeta {
        ops.push(ParaDeltaOp::SetMeta {
            old: ometa,
            new: nmeta,
        });
    }
    if old.line_segs != new.line_segs {
        ops.push(ParaDeltaOp::SetLineSegs {
            old: old.line_segs.clone(),
            new: new.line_segs.clone(),
        });
    }

    let prefix = common_prefix_len(&old.runs, &new.runs);
    let old_rem = &old.runs[prefix..];
    let new_rem = &new.runs[prefix..];
    let suffix = common_suffix_len(old_rem, new_rem);

    let old_mid = &old_rem[..old_rem.len() - suffix];
    let new_mid = &new_rem[..new_rem.len() - suffix];

    let paired = old_mid.len().min(new_mid.len());
    for i in 0..paired {
        let run_idx = prefix + i;
        let orun = &old_mid[i];
        let nrun = &new_mid[i];
        if value_exact_equal(orun, nrun) {
            continue;
        }
        if orun.char_shape_id == nrun.char_shape_id
            && orun.control.is_none()
            && nrun.control.is_none()
        {
            let (byte_offset, old_text, new_text) = diff_utf8_string(&orun.text, &nrun.text);
            ops.push(ParaDeltaOp::PatchRunText {
                run_index: run_idx,
                byte_offset,
                old_text,
                new_text,
            });
        } else if orun.char_shape_id == nrun.char_shape_id
            && orun.text == nrun.text
            && let (Some(InlineControl::Table(ot)), Some(InlineControl::Table(nt))) =
                (&orun.control, &nrun.control)
            && ot.rows.len() == nt.rows.len()
        {
            let tops = diff_table(ot, nt);
            if !tops.is_empty() {
                ops.push(ParaDeltaOp::PatchTable {
                    run_index: run_idx,
                    ops: tops,
                });
            }
        } else {
            ops.push(ParaDeltaOp::ReplaceRun {
                index: run_idx,
                old: Box::new(orun.clone()),
                new: Box::new(nrun.clone()),
            });
        }
    }

    if old_mid.len() > paired {
        ops.push(ParaDeltaOp::DeleteRuns {
            index: prefix + paired,
            runs: old_mid[paired..].to_vec(),
        });
    } else if new_mid.len() > paired {
        ops.push(ParaDeltaOp::InsertRuns {
            index: prefix + paired,
            runs: new_mid[paired..].to_vec(),
        });
    }

    ops
}

fn diff_table(old: &crate::model::Table, new: &crate::model::Table) -> Vec<TableDeltaOp> {
    let mut ops = Vec::new();
    let ometa = TableMeta::from_table(old);
    let nmeta = TableMeta::from_table(new);
    if ometa != nmeta {
        ops.push(TableDeltaOp::SetMeta {
            old: ometa,
            new: nmeta,
        });
    }
    for (row_idx, (orow, nrow)) in old.rows.iter().zip(new.rows.iter()).enumerate() {
        let cell_ops = diff_vec(&orow.cells, &nrow.cells);
        if !cell_ops.is_empty() {
            ops.push(TableDeltaOp::PatchRowCells {
                row_index: row_idx,
                ops: cell_ops,
            });
        }
    }
    ops
}

/// Compute a UTF-8 char-boundary-aligned minimal prefix/suffix splice `(byte_offset, old_sub, new_sub)`.
fn diff_utf8_string(old: &str, new: &str) -> (usize, String, String) {
    let mut prefix = 0usize;
    for (oc, nc) in old.chars().zip(new.chars()) {
        if oc != nc {
            break;
        }
        prefix += oc.len_utf8();
    }
    let old_tail = &old[prefix..];
    let new_tail = &new[prefix..];

    let mut suffix = 0usize;
    for (oc, nc) in old_tail.chars().rev().zip(new_tail.chars().rev()) {
        if oc != nc {
            break;
        }
        suffix += oc.len_utf8();
    }

    let old_mid = &old_tail[..old_tail.len() - suffix];
    let new_mid = &new_tail[..new_tail.len() - suffix];
    (prefix, old_mid.to_string(), new_mid.to_string())
}

fn common_prefix_len<T: Serialize>(a: &[T], b: &[T]) -> usize {
    a.iter()
        .zip(b.iter())
        .take_while(|(x, y)| value_exact_equal(*x, *y))
        .count()
}

fn common_suffix_len<T: Serialize>(a: &[T], b: &[T]) -> usize {
    a.iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| value_exact_equal(*x, *y))
        .count()
}

// ── Apply & Invert Internals ────────────────────────────────────────────────

fn apply_vec_ops<T: Clone + Serialize>(
    target: &mut Vec<T>,
    ops: &[VecDeltaOp<T>],
    label: &str,
) -> Result<()> {
    for op in ops {
        match op {
            VecDeltaOp::Replace { index, old, new } => {
                let len = target.len();
                let slot = target.get_mut(*index).ok_or_else(|| {
                    Hwp2xError::InvalidFormat(format!(
                        "{label}: replace index {index} out of bounds (len={len})"
                    ))
                })?;
                if !value_exact_equal(slot, old) {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "{label}: replace precondition mismatch at index {index}"
                    )));
                }
                *slot = new.clone();
            }
            VecDeltaOp::Insert { index, items } => {
                if *index > target.len() {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "{label}: insert index {index} out of bounds (len={})",
                        target.len()
                    )));
                }
                target.splice(*index..*index, items.iter().cloned());
            }
            VecDeltaOp::Delete { index, items } => {
                let end = index.saturating_add(items.len());
                if end > target.len() {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "{label}: delete range {index}..{end} out of bounds (len={})",
                        target.len()
                    )));
                }
                for (offset, expected) in items.iter().enumerate() {
                    if !value_exact_equal(&target[*index + offset], expected) {
                        return Err(Hwp2xError::InvalidFormat(format!(
                            "{label}: delete precondition mismatch at index {}",
                            *index + offset
                        )));
                    }
                }
                target.drain(*index..end);
            }
        }
    }
    Ok(())
}

fn apply_op(doc: &mut Document, op: &DeltaOp) -> Result<()> {
    match op {
        DeltaOp::SetFormat { old, new } => {
            if doc.format != *old {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "SetFormat precondition mismatch: expected {old:?}, got {:?}",
                    doc.format
                )));
            }
            doc.format = *new;
        }
        DeltaOp::SetVersion { old, new } => {
            if doc.version != *old {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "SetVersion precondition mismatch: expected {old}, got {}",
                    doc.version
                )));
            }
            doc.version = *new;
        }
        DeltaOp::SetSummary { old, new } => {
            if !value_exact_equal(&doc.summary, old) {
                return Err(Hwp2xError::InvalidFormat(
                    "SetSummary precondition mismatch".to_string(),
                ));
            }
            doc.summary = new.clone();
        }
        DeltaOp::SetUnsupportedElements { old, new } => {
            if doc.unsupported_elements != *old {
                return Err(Hwp2xError::InvalidFormat(
                    "SetUnsupportedElements precondition mismatch".to_string(),
                ));
            }
            doc.unsupported_elements = new.clone();
        }
        DeltaOp::PatchFonts(vops) => apply_vec_ops(&mut doc.doc_info.fonts, vops, "fonts")?,
        DeltaOp::PatchCharShapes(vops) => {
            apply_vec_ops(&mut doc.doc_info.char_shapes, vops, "char_shapes")?;
        }
        DeltaOp::PatchParaShapes(vops) => {
            apply_vec_ops(&mut doc.doc_info.para_shapes, vops, "para_shapes")?;
        }
        DeltaOp::PatchTabDefs(vops) => {
            apply_vec_ops(&mut doc.doc_info.tab_defs, vops, "tab_defs")?;
        }
        DeltaOp::PatchBorderFills(vops) => {
            apply_vec_ops(&mut doc.doc_info.border_fills, vops, "border_fills")?;
        }
        DeltaOp::PatchStyles(vops) => apply_vec_ops(&mut doc.doc_info.styles, vops, "styles")?,
        DeltaOp::PatchNumberings(vops) => {
            apply_vec_ops(&mut doc.doc_info.numberings, vops, "numberings")?;
        }
        DeltaOp::PatchBullets(vops) => apply_vec_ops(&mut doc.doc_info.bullets, vops, "bullets")?,
        DeltaOp::PatchBinData(vops) => {
            apply_vec_ops(&mut doc.doc_info.bin_data, vops, "bin_data")?;
        }
        DeltaOp::InsertSections { index, sections } => {
            if *index > doc.sections.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "InsertSections index {index} out of bounds (len={})",
                    doc.sections.len()
                )));
            }
            doc.sections
                .splice(*index..*index, sections.iter().cloned());
        }
        DeltaOp::DeleteSections { index, sections } => {
            let end = index.saturating_add(sections.len());
            if end > doc.sections.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "DeleteSections range {index}..{end} out of bounds (len={})",
                    doc.sections.len()
                )));
            }
            for (offset, expected) in sections.iter().enumerate() {
                if !value_exact_equal(&doc.sections[*index + offset], expected) {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "DeleteSections precondition mismatch at index {}",
                        *index + offset
                    )));
                }
            }
            doc.sections.drain(*index..end);
        }
        DeltaOp::SetSectionMeta {
            section_index,
            old,
            new,
        } => {
            let sec = doc.sections.get_mut(*section_index).ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!(
                    "SetSectionMeta section index {section_index} out of bounds"
                ))
            })?;
            let current = SectionMeta::from_section(sec);
            if !value_exact_equal(&current, old) {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "SetSectionMeta precondition mismatch at section {section_index}"
                )));
            }
            new.apply_to(sec);
        }
        DeltaOp::InsertParagraphs {
            section_index,
            index,
            paragraphs,
        } => {
            let sec = doc.sections.get_mut(*section_index).ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!(
                    "InsertParagraphs section index {section_index} out of bounds"
                ))
            })?;
            if *index > sec.paragraphs.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "InsertParagraphs index {index} out of bounds (len={})",
                    sec.paragraphs.len()
                )));
            }
            sec.paragraphs
                .splice(*index..*index, paragraphs.iter().cloned());
        }
        DeltaOp::DeleteParagraphs {
            section_index,
            index,
            paragraphs,
        } => {
            let sec = doc.sections.get_mut(*section_index).ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!(
                    "DeleteParagraphs section index {section_index} out of bounds"
                ))
            })?;
            let end = index.saturating_add(paragraphs.len());
            if end > sec.paragraphs.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "DeleteParagraphs range {index}..{end} out of bounds (len={})",
                    sec.paragraphs.len()
                )));
            }
            for (offset, expected) in paragraphs.iter().enumerate() {
                if !value_exact_equal(&sec.paragraphs[*index + offset], expected) {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "DeleteParagraphs precondition mismatch at section {section_index} para {}",
                        *index + offset
                    )));
                }
            }
            sec.paragraphs.drain(*index..end);
        }
        DeltaOp::ModifyParagraph {
            section_index,
            para_index,
            ops,
        } => {
            let sec = doc.sections.get_mut(*section_index).ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!(
                    "ModifyParagraph section index {section_index} out of bounds"
                ))
            })?;
            let para_len = sec.paragraphs.len();
            let para = sec.paragraphs.get_mut(*para_index).ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!(
                    "ModifyParagraph para index {para_index} out of bounds (len={para_len})"
                ))
            })?;
            for pop in ops {
                apply_para_op(para, pop)?;
            }
        }
    }
    Ok(())
}

fn apply_para_op(para: &mut Paragraph, op: &ParaDeltaOp) -> Result<()> {
    match op {
        ParaDeltaOp::SetMeta { old, new } => {
            if ParagraphMeta::from_para(para) != *old {
                return Err(Hwp2xError::InvalidFormat(
                    "Paragraph SetMeta precondition mismatch".to_string(),
                ));
            }
            new.apply_to(para);
        }
        ParaDeltaOp::SetLineSegs { old, new } => {
            if para.line_segs != *old {
                return Err(Hwp2xError::InvalidFormat(
                    "Paragraph SetLineSegs precondition mismatch".to_string(),
                ));
            }
            para.line_segs = new.clone();
        }
        ParaDeltaOp::PatchRunText {
            run_index,
            byte_offset,
            old_text,
            new_text,
        } => {
            let run = para.runs.get_mut(*run_index).ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!(
                    "PatchRunText run index {run_index} out of bounds"
                ))
            })?;
            let end = byte_offset.saturating_add(old_text.len());
            if end > run.text.len()
                || !run.text.is_char_boundary(*byte_offset)
                || !run.text.is_char_boundary(end)
                || &run.text[*byte_offset..end] != old_text.as_str()
            {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "PatchRunText precondition mismatch at run {run_index} offset {byte_offset}"
                )));
            }
            run.text.replace_range(*byte_offset..end, new_text);
        }
        ParaDeltaOp::PatchTable { run_index, ops } => {
            let run = para.runs.get_mut(*run_index).ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!("PatchTable run index {run_index} out of bounds"))
            })?;
            let Some(InlineControl::Table(tbl)) = &mut run.control else {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "PatchTable target run {run_index} does not contain a Table"
                )));
            };
            for top in ops {
                match top {
                    TableDeltaOp::SetMeta { old, new } => {
                        if TableMeta::from_table(tbl) != *old {
                            return Err(Hwp2xError::InvalidFormat(
                                "Table SetMeta precondition mismatch".to_string(),
                            ));
                        }
                        new.apply_to(tbl);
                    }
                    TableDeltaOp::PatchRowCells { row_index, ops } => {
                        let row = tbl.rows.get_mut(*row_index).ok_or_else(|| {
                            Hwp2xError::InvalidFormat(format!(
                                "PatchRowCells row index {row_index} out of bounds"
                            ))
                        })?;
                        apply_vec_ops(&mut row.cells, ops, "table_cells")?;
                    }
                }
            }
        }
        ParaDeltaOp::ReplaceRun { index, old, new } => {
            let run = para.runs.get_mut(*index).ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!("ReplaceRun index {index} out of bounds"))
            })?;
            if !value_exact_equal(run, old.as_ref()) {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "ReplaceRun precondition mismatch at index {index}"
                )));
            }
            *run = new.as_ref().clone();
        }
        ParaDeltaOp::InsertRuns { index, runs } => {
            if *index > para.runs.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "InsertRuns index {index} out of bounds (len={})",
                    para.runs.len()
                )));
            }
            para.runs.splice(*index..*index, runs.iter().cloned());
        }
        ParaDeltaOp::DeleteRuns { index, runs } => {
            let end = index.saturating_add(runs.len());
            if end > para.runs.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "DeleteRuns range {index}..{end} out of bounds (len={})",
                    para.runs.len()
                )));
            }
            for (offset, expected) in runs.iter().enumerate() {
                if !value_exact_equal(&para.runs[*index + offset], expected) {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "DeleteRuns precondition mismatch at index {}",
                        *index + offset
                    )));
                }
            }
            para.runs.drain(*index..end);
        }
    }
    Ok(())
}

fn invert_vec_ops<T: Clone>(ops: &[VecDeltaOp<T>]) -> Vec<VecDeltaOp<T>> {
    ops.iter()
        .rev()
        .map(|op| match op {
            VecDeltaOp::Replace { index, old, new } => VecDeltaOp::Replace {
                index: *index,
                old: new.clone(),
                new: old.clone(),
            },
            VecDeltaOp::Insert { index, items } => VecDeltaOp::Delete {
                index: *index,
                items: items.clone(),
            },
            VecDeltaOp::Delete { index, items } => VecDeltaOp::Insert {
                index: *index,
                items: items.clone(),
            },
        })
        .collect()
}

fn invert_op(op: &DeltaOp) -> DeltaOp {
    match op {
        DeltaOp::SetFormat { old, new } => DeltaOp::SetFormat {
            old: *new,
            new: *old,
        },
        DeltaOp::SetVersion { old, new } => DeltaOp::SetVersion {
            old: *new,
            new: *old,
        },
        DeltaOp::SetSummary { old, new } => DeltaOp::SetSummary {
            old: new.clone(),
            new: old.clone(),
        },
        DeltaOp::SetUnsupportedElements { old, new } => DeltaOp::SetUnsupportedElements {
            old: new.clone(),
            new: old.clone(),
        },
        DeltaOp::PatchFonts(v) => DeltaOp::PatchFonts(invert_vec_ops(v)),
        DeltaOp::PatchCharShapes(v) => DeltaOp::PatchCharShapes(invert_vec_ops(v)),
        DeltaOp::PatchParaShapes(v) => DeltaOp::PatchParaShapes(invert_vec_ops(v)),
        DeltaOp::PatchTabDefs(v) => DeltaOp::PatchTabDefs(invert_vec_ops(v)),
        DeltaOp::PatchBorderFills(v) => DeltaOp::PatchBorderFills(invert_vec_ops(v)),
        DeltaOp::PatchStyles(v) => DeltaOp::PatchStyles(invert_vec_ops(v)),
        DeltaOp::PatchNumberings(v) => DeltaOp::PatchNumberings(invert_vec_ops(v)),
        DeltaOp::PatchBullets(v) => DeltaOp::PatchBullets(invert_vec_ops(v)),
        DeltaOp::PatchBinData(v) => DeltaOp::PatchBinData(invert_vec_ops(v)),
        DeltaOp::InsertSections { index, sections } => DeltaOp::DeleteSections {
            index: *index,
            sections: sections.clone(),
        },
        DeltaOp::DeleteSections { index, sections } => DeltaOp::InsertSections {
            index: *index,
            sections: sections.clone(),
        },
        DeltaOp::SetSectionMeta {
            section_index,
            old,
            new,
        } => DeltaOp::SetSectionMeta {
            section_index: *section_index,
            old: new.clone(),
            new: old.clone(),
        },
        DeltaOp::InsertParagraphs {
            section_index,
            index,
            paragraphs,
        } => DeltaOp::DeleteParagraphs {
            section_index: *section_index,
            index: *index,
            paragraphs: paragraphs.clone(),
        },
        DeltaOp::DeleteParagraphs {
            section_index,
            index,
            paragraphs,
        } => DeltaOp::InsertParagraphs {
            section_index: *section_index,
            index: *index,
            paragraphs: paragraphs.clone(),
        },
        DeltaOp::ModifyParagraph {
            section_index,
            para_index,
            ops,
        } => DeltaOp::ModifyParagraph {
            section_index: *section_index,
            para_index: *para_index,
            ops: ops.iter().rev().map(invert_para_op).collect(),
        },
    }
}

fn invert_para_op(op: &ParaDeltaOp) -> ParaDeltaOp {
    match op {
        ParaDeltaOp::SetMeta { old, new } => ParaDeltaOp::SetMeta {
            old: new.clone(),
            new: old.clone(),
        },
        ParaDeltaOp::SetLineSegs { old, new } => ParaDeltaOp::SetLineSegs {
            old: new.clone(),
            new: old.clone(),
        },
        ParaDeltaOp::PatchRunText {
            run_index,
            byte_offset,
            old_text,
            new_text,
        } => ParaDeltaOp::PatchRunText {
            run_index: *run_index,
            byte_offset: *byte_offset,
            old_text: new_text.clone(),
            new_text: old_text.clone(),
        },
        ParaDeltaOp::PatchTable { run_index, ops } => ParaDeltaOp::PatchTable {
            run_index: *run_index,
            ops: ops
                .iter()
                .rev()
                .map(|top| match top {
                    TableDeltaOp::SetMeta { old, new } => TableDeltaOp::SetMeta {
                        old: new.clone(),
                        new: old.clone(),
                    },
                    TableDeltaOp::PatchRowCells { row_index, ops } => TableDeltaOp::PatchRowCells {
                        row_index: *row_index,
                        ops: invert_vec_ops(ops),
                    },
                })
                .collect(),
        },
        ParaDeltaOp::ReplaceRun { index, old, new } => ParaDeltaOp::ReplaceRun {
            index: *index,
            old: new.clone(),
            new: old.clone(),
        },
        ParaDeltaOp::InsertRuns { index, runs } => ParaDeltaOp::DeleteRuns {
            index: *index,
            runs: runs.clone(),
        },
        ParaDeltaOp::DeleteRuns { index, runs } => ParaDeltaOp::InsertRuns {
            index: *index,
            runs: runs.clone(),
        },
    }
}

/// Custom serde module encoding `[u8; 32]` as a 64-char hex string in JSON and compact bytes/str in H2AST.
mod hex_32 {
    use crate::serializer::pro::hex_encode_32;
    use serde::{Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(val: &[u8; 32], ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&hex_encode_32(val))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<[u8; 32], D::Error> {
        let s: String = serde::Deserialize::deserialize(de)?;
        let bytes = s.as_bytes();
        if bytes.len() != 64 {
            return Err(de::Error::custom(format!(
                "expected 64-character hex SHA-256 string, got {} bytes",
                bytes.len()
            )));
        }
        let mut out = [0u8; 32];
        for i in 0..32 {
            let hi = hex_nibble(bytes[i * 2])
                .ok_or_else(|| de::Error::custom("invalid hex digit in SHA-256"))?;
            let lo = hex_nibble(bytes[i * 2 + 1])
                .ok_or_else(|| de::Error::custom("invalid hex digit in SHA-256"))?;
            out[i] = (hi << 4) | lo;
        }
        Ok(out)
    }

    fn hex_nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
}
