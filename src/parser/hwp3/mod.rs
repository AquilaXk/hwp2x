//! Hancom HWP 3.x (V3.00) binary document parser.
//!
//! Modularized into:
//! - [`hanja_table`]: 4,888-entry KS X 1001 / KSC 5601 Hanja lookup & reverse encoder (`0x4000..=0x5317`).
//! - [`johab`]: Full 15-bit Johab Hangul (modern syllables + Old Hangul / Araea Jamo sequences),
//!   extended symbols (`0x2000..=0x3FFF`), KSC 5601 Hanja, KSSM font/style string codec, and `encode_hnchar_string`.
//! - [`records`]: 128-byte Document Information block, 1008-byte Document Summary, optional pre-body
//!   Info Blocks, 7-script Font Table, 238-byte Style Table, 31-byte `CharShape`, 187-byte `ParaShape`,
//!   43-byte `ParaHeader`, 14-byte `LineSeg`, and trailing Additional Info Blocks (embedded images, OLE CFB, hypertext).
//! - [`controls`]: Full HWP 3.x paragraph stream & special control codes (`0..=31`), merged-cell tables,
//!   pictures, drawing object trees, equations, headers/footers, footnotes/endnotes, and post-linking.

pub mod controls;
pub mod hanja_table;
pub mod johab;
pub mod records;

pub use johab::encode_hnchar_string;
pub use records::Hwp3PageSetup;

use crate::error::{DiagnosticContext, Hwp2xError, Result};
use crate::model::{
    ApplyPageTarget, DocInfo, DocInfoExt, Document, DocumentFormat, DocumentLossless,
    DocumentVersion, HeaderFooter, InlineControl, Paragraph, ParagraphExt, RichHeaderFooter,
    RichTable, Run, Section, SectionDef, SourceFormat, SourceProvenance, Table,
    UnknownPreservation,
};
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use std::collections::BTreeMap;
use std::io::{Read, Write};

use controls::{Hwp3BodyContext, flush_text_run, link_trailing_binaries, parse_hwp3_para_list};
use johab::{decode_hnchar_u16s, push_hnchar, write_hnchar_field};
use records::{
    DOC_INFO_LEN, Hwp3CharShapeRaw, Hwp3DocInfoHeader, PARA_HEADER_LEN, SUMMARY_INFO_LEN,
    intern_char_shape, parse_document_summary, parse_font_tables, parse_pre_body_info_blocks,
    parse_style_table, parse_trailing_info_blocks, read_u16_le,
};

/// Standard HWP 3.00 file signature (30 bytes).
pub const HWP3_SIGNATURE: &[u8; 30] = b"HWP Document File V3.00 \x1A\x01\x02\x03\x04\x05";

const MAX_HWP3_BODY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_HWP3_INFLATE_RATIO: u64 = 256;

/// Parser for legacy Hancom HWP 3.x binary documents.
pub fn parse_hwp3(bytes: &[u8]) -> Result<Document> {
    parse_hwp3_with_password(bytes, None)
}

/// Parse an HWP 3.x document with an optional decryption password.
pub fn parse_hwp3_with_password(bytes: &[u8], password: Option<&str>) -> Result<Document> {
    parse_hwp3_lossless(bytes, password).map(|l| l.document)
}

/// Parse an HWP 3.x document into the full lossless [`DocumentLossless`] IR envelope,
/// retaining 7-script fonts, rich styles, `SectionDef`, `ParagraphExt`, `RichTable`,
/// embedded binary assets, OLE root CLSIDs, and unknown/trailing info blocks.
pub fn parse_hwp3_lossless(bytes: &[u8], password: Option<&str>) -> Result<DocumentLossless> {
    parse_hwp3_lossless_with_limits(bytes, password, &crate::parser::ParseLimits::standard())
}

/// Parse an HWP 3.x document into [`DocumentLossless`] with explicit fail-closed
/// [`crate::parser::ParseLimits`].
pub fn parse_hwp3_lossless_with_limits(
    bytes: &[u8],
    password: Option<&str>,
    limits: &crate::parser::ParseLimits,
) -> Result<DocumentLossless> {
    if bytes.len() > limits.max_input_bytes {
        return Err(Hwp2xError::LimitExceeded(format!(
            "HWP 3.x input ({} bytes) exceeds maximum allowed limit ({} bytes)",
            bytes.len(),
            limits.max_input_bytes
        )));
    }
    if bytes.len() < 30 + DOC_INFO_LEN || &bytes[..30] != HWP3_SIGNATURE {
        return Err(Hwp2xError::InvalidFormat(
            "Invalid HWP 3.x signature or truncated header".to_string(),
        ));
    }

    let doc_info_slice = &bytes[30..30 + DOC_INFO_LEN];
    let doc_hdr = Hwp3DocInfoHeader::parse(doc_info_slice).ok_or_else(|| {
        Hwp2xError::InvalidFormat(
            "Failed to parse 128-byte HWP 3.x Document Info block".to_string(),
        )
    })?;

    let mut pos = 30 + DOC_INFO_LEN;

    // 1008-byte Document Summary (unencrypted even on password-protected files)
    let (summary, summary_info) = if pos + SUMMARY_INFO_LEN <= bytes.len() {
        let res = parse_document_summary(&bytes[pos..pos + SUMMARY_INFO_LEN]);
        pos += SUMMARY_INFO_LEN;
        res
    } else {
        Default::default()
    };

    // Optional pre-body Info Block (bookmarks, printer settings, hypertext, outline, unknown)
    let mut preservation = UnknownPreservation::default();
    if doc_hdr.info_block_len > 0 {
        if pos.saturating_add(doc_hdr.info_block_len) > bytes.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Truncated HWP 3.x pre-body info block (declared {} bytes, remaining {})",
                doc_hdr.info_block_len,
                bytes.len().saturating_sub(pos)
            ))
            .with_context(DiagnosticContext::new().with_offset(pos)));
        }
        let pre_blocks = parse_pre_body_info_blocks(&bytes[pos..pos + doc_hdr.info_block_len]);
        preservation.raw_records.extend(pre_blocks.raw_blocks);
        pos += doc_hdr.info_block_len;
    }

    // Encrypted HWP 3.x detection & clear PasswordRequired / WrongPassword / Unsupported handling
    if doc_hdr.encryption_mode != 0 {
        return match password.filter(|p| !p.is_empty()) {
            None => Err(Hwp2xError::Unsupported(format!(
                "PasswordRequired: HWP 3.x document is password-protected (encryption mode {}); supply a password or decrypt the file first",
                doc_hdr.encryption_mode
            ))
            .with_context(
                DiagnosticContext::new()
                    .with_offset(30 + 96)
                    .with_hint("HWP 3.x DocInfo+96 encryption flag is non-zero."),
            )),
            Some(_) => Err(Hwp2xError::Unsupported(format!(
                "WrongPassword / Unsupported: legacy HWP 3.x proprietary body encryption (mode={}) is not supported for decryption",
                doc_hdr.encryption_mode
            ))
            .with_context(
                DiagnosticContext::new()
                    .with_offset(pos)
                    .with_hint("Re-save the HWP 3.x document without password or as HWP 5.0/HWPX in Hancom Office."),
            )),
        };
    }

    // Bounded raw-deflate decompression or raw uncompressed body
    let max_body_bytes = (limits
        .max_entry_bytes
        .min(limits.max_total_uncompressed_bytes) as u64)
        .min(MAX_HWP3_BODY_BYTES);
    let body_raw = if doc_hdr.compressed {
        if pos >= bytes.len() {
            return Err(Hwp2xError::InvalidFormat(
                "Truncated HWP 3.x compressed body stream (0 compressed bytes)".to_string(),
            )
            .with_context(DiagnosticContext::new().with_offset(pos)));
        }
        let compressed_slice = &bytes[pos..];
        let dec = DeflateDecoder::new(compressed_slice);
        let mut limited = dec.take(max_body_bytes.saturating_add(1));
        let mut out = Vec::new();
        let read_res = limited.read_to_end(&mut out);
        if (out.len() as u64) > max_body_bytes {
            return Err(Hwp2xError::LimitExceeded(format!(
                "Inflated HWP 3.x body exceeds {max_body_bytes}-byte safety limit"
            ))
            .with_context(DiagnosticContext::new().with_offset(pos)));
        }
        read_res.map_err(|e| {
            Hwp2xError::InvalidFormat(format!("Failed to inflate HWP 3.x body stream: {e}"))
                .with_context(DiagnosticContext::new().with_offset(pos))
        })?;
        // Zip-bomb ratio guard for large inflated outputs
        let comp_len = (compressed_slice.len() as u64).max(1);
        if out.len() > 1024 * 1024 && (out.len() as u64) / comp_len > MAX_HWP3_INFLATE_RATIO {
            return Err(Hwp2xError::LimitExceeded(format!(
                "Inflated HWP 3.x body exceeds maximum decompression ratio ({MAX_HWP3_INFLATE_RATIO}x)"
            ))
            .with_context(DiagnosticContext::new().with_offset(pos)));
        }
        out
    } else if pos < bytes.len() {
        let raw_len = (bytes.len() - pos) as u64;
        if raw_len > max_body_bytes {
            return Err(Hwp2xError::LimitExceeded(format!(
                "Uncompressed HWP 3.x body ({raw_len} bytes) exceeds {max_body_bytes}-byte safety limit"
            ))
            .with_context(DiagnosticContext::new().with_offset(pos)));
        }
        bytes[pos..].to_vec()
    } else {
        Vec::new()
    };

    let mut doc_info = DocInfo::default();
    let mut doc_info_ext = DocInfoExt::default();
    let mut sec = Section::new(0);
    let mut sec_def = SectionDef::default();
    doc_hdr.apply_to_section(&mut sec, &mut sec_def);

    let mut paragraph_exts: BTreeMap<(usize, usize), ParagraphExt> = BTreeMap::new();
    let mut rich_tables: BTreeMap<u32, RichTable> = BTreeMap::new();

    // Try full structured HWP 3.00 body parser (7-script fonts + style table + 43B ParaHeader stream
    // + trailing Additional Info Blocks); fall back to minimal synthetic stream decoder if not structured.
    if let Some(parsed) = parse_structured_hwp3_body(
        &body_raw,
        &mut doc_info,
        &mut doc_info_ext,
        &mut sec,
        &mut sec_def,
        &mut paragraph_exts,
        &mut rich_tables,
        &mut preservation,
    ) {
        sec.paragraphs = parsed;
    } else {
        let paragraphs =
            decode_hwp3_minimal_paragraphs(&body_raw, &mut doc_info, &mut sec, &mut sec_def);
        sec.paragraphs = paragraphs;
        doc_info_ext.fonts_by_script = crate::model::ScriptFontTable::from_flat(&doc_info.fonts);
    }

    if sec.paragraphs.is_empty() {
        sec.paragraphs.push(Paragraph::default());
    }

    let version = DocumentVersion {
        major: 3,
        minor: 0,
        build: 0,
        revision: doc_hdr.sub_revision,
    };

    let document = Document {
        format: DocumentFormat::Hwp3,
        version,
        summary,
        doc_info,
        sections: vec![sec],
        unsupported_elements: Vec::new(),
    };

    let mut section_defs = BTreeMap::new();
    section_defs.insert(0, sec_def);

    Ok(DocumentLossless {
        document,
        file_header: doc_hdr.to_file_header(),
        doc_properties: doc_hdr.to_doc_properties(),
        summary_info,
        preview: None,
        doc_info_ext,
        section_defs,
        paragraph_exts,
        rich_tables,
        provenance: SourceProvenance {
            original_format: SourceFormat::Hwp3,
            container_lineage: vec![SourceFormat::Hwp3],
            originating_version: Some(version),
            layout_compatibility: None,
        },
        preservation,
    })
}

/// Build a valid HWP 3.00 binary for testing & legacy interop.
pub fn encode_hwp3_minimal(
    title: &str,
    author: &str,
    paragraphs: &[&str],
    compress: bool,
) -> Result<Vec<u8>> {
    encode_hwp3_with_page_setup(title, author, paragraphs, None, compress)
}

/// Build an HWP 3.00 binary with optional explicit page margins & orientation in the 128-byte DocInfo.
pub fn encode_hwp3_with_page_setup(
    title: &str,
    author: &str,
    paragraphs: &[&str],
    page_setup: Option<Hwp3PageSetup>,
    compress: bool,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(HWP3_SIGNATURE);

    let mut doc_info = [0u8; DOC_INFO_LEN];
    if let Some(ps) = page_setup {
        doc_info[4] = ps.paper_kind;
        doc_info[5] = u8::from(ps.landscape);
        doc_info[6..8].copy_from_slice(&ps.paper_height_hwp3.to_le_bytes());
        doc_info[8..10].copy_from_slice(&ps.paper_width_hwp3.to_le_bytes());
        doc_info[10..12].copy_from_slice(&ps.margin_top_hwp3.to_le_bytes());
        doc_info[12..14].copy_from_slice(&ps.margin_bottom_hwp3.to_le_bytes());
        doc_info[14..16].copy_from_slice(&ps.margin_left_hwp3.to_le_bytes());
        doc_info[16..18].copy_from_slice(&ps.margin_right_hwp3.to_le_bytes());
        doc_info[18..20].copy_from_slice(&ps.margin_header_hwp3.to_le_bytes());
        doc_info[20..22].copy_from_slice(&ps.margin_footer_hwp3.to_le_bytes());
        doc_info[22..24].copy_from_slice(&ps.gutter_hwp3.to_le_bytes());
    }
    doc_info[124] = if compress { 1 } else { 0 };
    out.extend_from_slice(&doc_info);

    let mut summary = [0u8; SUMMARY_INFO_LEN];
    write_hnchar_field(&mut summary[0..112], title);
    write_hnchar_field(&mut summary[224..336], author);
    out.extend_from_slice(&summary);

    // Simple paragraph stream: each paragraph is UTF-16LE / HNChar units terminated by 0x000D,
    // prefixed by 2-byte count of u16 units.
    let mut body = Vec::new();
    for p in paragraphs {
        let units = encode_hnchar_string(p);
        body.extend_from_slice(&(units.len() as u16).to_le_bytes());
        for u in units {
            body.extend_from_slice(&u.to_le_bytes());
        }
        body.extend_from_slice(&0x000Du16.to_le_bytes());
    }
    // End-of-paragraphs sentinel (0 length)
    body.extend_from_slice(&0u16.to_le_bytes());

    if compress {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&body)?;
        out.extend_from_slice(&enc.finish()?);
    } else {
        out.extend_from_slice(&body);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn parse_structured_hwp3_body(
    body: &[u8],
    doc_info: &mut DocInfo,
    doc_info_ext: &mut DocInfoExt,
    sec: &mut Section,
    sec_def: &mut SectionDef,
    paragraph_exts: &mut BTreeMap<(usize, usize), ParagraphExt>,
    rich_tables: &mut BTreeMap<u32, RichTable>,
    preservation: &mut UnknownPreservation,
) -> Option<Vec<Paragraph>> {
    let mut pos = 0usize;

    // 1. 7-script font name tables
    parse_font_tables(body, &mut pos, doc_info, doc_info_ext)?;

    // 2. Style table (238 bytes per style)
    parse_style_table(body, &mut pos, doc_info, doc_info_ext)?;

    // Must have at least one 43-byte paragraph header after styles to be a real HWP 3.00 stream
    if pos + PARA_HEADER_LEN > body.len() {
        return None;
    }

    // 3. Paragraph stream
    let mut ctx = Hwp3BodyContext {
        doc_info,
        doc_info_ext,
        sec,
        sec_def,
        paragraph_exts,
        rich_tables,
        cur_ps_id: 0,
        next_table_id: 1,
    };
    let paras = parse_hwp3_para_list(body, &mut pos, &mut ctx, 0);
    if paras.is_empty() {
        return None;
    }

    // 4. Trailing Additional Info Blocks (embedded images, OLE CFB, hypertext, outline, unknown)
    if pos < body.len() {
        let trailing =
            parse_trailing_info_blocks(body, pos, ctx.doc_info, ctx.doc_info_ext, preservation);
        // Put paras temporarily into sec so post-linking updates both body & headers/footers uniformly
        ctx.sec.paragraphs = paras;
        link_trailing_binaries(ctx.sec, ctx.sec_def, ctx.paragraph_exts, &trailing);
        return Some(std::mem::take(&mut ctx.sec.paragraphs));
    }

    Some(paras)
}

// ============================================================================
// Minimal / Control-Token HWP 3.x Decoder (Backward-Compatible & Token-Rich)
// ============================================================================

fn decode_hwp3_minimal_paragraphs(
    body: &[u8],
    doc_info: &mut DocInfo,
    sec: &mut Section,
    sec_def: &mut SectionDef,
) -> Vec<Paragraph> {
    let mut paras = Vec::new();
    let mut pos = 0usize;
    while pos + 2 <= body.len() {
        let count = read_u16_le(body, pos) as usize;
        pos += 2;
        if count == 0 {
            break;
        }
        let byte_len = count * 2;
        if pos + byte_len > body.len() {
            break;
        }
        let slice = &body[pos..pos + byte_len];
        pos += byte_len;
        if pos + 2 <= body.len() && read_u16_le(body, pos) == 0x000D {
            pos += 2;
        }

        let u16s: Vec<u16> = slice
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();

        let para =
            decode_hnchar_tokens_to_paragraph(&u16s, paras.len() as u32, doc_info, sec, sec_def);
        paras.push(para);
    }
    paras
}

fn decode_hnchar_tokens_to_paragraph(
    codes: &[u16],
    para_id: u32,
    doc_info: &mut DocInfo,
    sec: &mut Section,
    sec_def: &mut SectionDef,
) -> Paragraph {
    let mut para = Paragraph {
        id: para_id,
        ..Paragraph::default()
    };
    let mut cur_cs_id = 0u16;
    let mut text_buf = String::new();
    let mut i = 0usize;

    while i < codes.len() {
        let code = codes[i];
        i += 1;
        match code {
            0x0000 | 0x000D => {}
            0x0009 => {
                flush_text_run(&mut para, &mut text_buf, cur_cs_id);
                para.runs.push(Run::control(cur_cs_id, InlineControl::Tab));
            }
            0x001E => {
                text_buf.push('-');
            }
            0x001F => {
                text_buf.push('\u{00A0}');
            }
            0x001B if i + 1 < codes.len() => {
                // CharShape hint: [size_hwp3, attr] (attr bit 0=italic, bit 1=bold, bit 2=underline)
                let size_hwp3 = codes[i];
                let attr = codes[i + 1];
                i += 2;
                let raw_cs = Hwp3CharShapeRaw::from_minimal_hint(size_hwp3, attr);
                let next_cs = intern_char_shape(doc_info, raw_cs);
                if next_cs != cur_cs_id {
                    flush_text_run(&mut para, &mut text_buf, cur_cs_id);
                    cur_cs_id = next_cs;
                }
            }
            0x000A if i + 1 < codes.len() => {
                // Inline minimal table marker: [rows, cols, (cell_len, cell_u16s...)...]
                flush_text_run(&mut para, &mut text_buf, cur_cs_id);
                let rows = (codes[i] as usize).clamp(1, 64);
                let cols = (codes[i + 1] as usize).clamp(1, 32);
                i += 2;
                let mut table =
                    Table::new_grid(1, rows as u16, cols as u16, sec.page_def.content_width());
                for r in 0..rows {
                    for c in 0..cols {
                        if i >= codes.len() {
                            break;
                        }
                        let clen = codes[i] as usize;
                        i += 1;
                        let end = (i + clen).min(codes.len());
                        let cell_text = decode_hnchar_u16s(&codes[i..end]);
                        i = end;
                        if let Some(cell) = table.cell_mut(r, c) {
                            cell.paragraphs = vec![Paragraph::from_text(cell_text)];
                        }
                    }
                }
                para.runs.push(Run::control(
                    cur_cs_id,
                    InlineControl::Table(Box::new(table)),
                ));
            }
            0x0010 if i + 1 < codes.len() => {
                // Inline header/footer marker: [is_footer, len, hnchars...]
                let is_footer = codes[i] != 0;
                let hlen = codes[i + 1] as usize;
                i += 2;
                let end = (i + hlen).min(codes.len());
                let hf_text = decode_hnchar_u16s(&codes[i..end]);
                i = end;
                let hf = HeaderFooter {
                    is_footer,
                    target: ApplyPageTarget::Both,
                    paragraphs: vec![Paragraph::from_text(hf_text)],
                };
                let rich_hf = RichHeaderFooter::from(&hf);
                if is_footer {
                    sec.footers.push(hf);
                    sec_def.footers.push(rich_hf);
                } else {
                    sec.headers.push(hf);
                    sec_def.headers.push(rich_hf);
                }
            }
            other => {
                push_hnchar(&mut text_buf, other);
            }
        }
    }

    flush_text_run(&mut para, &mut text_buf, cur_cs_id);
    para
}

#[cfg(test)]
mod tests;
