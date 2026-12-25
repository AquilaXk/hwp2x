//! PDF 1.4–1.7 → Editable HWP/HWPX Document IR importer.
//!
//! Built independently from the public ISO 32000-1 (PDF 1.7) & ISO 32000-2 specifications:
//! - Complete stream filter pipeline (`filters.rs`): `FlateDecode` (zlib + raw deflate +
//!   TIFF Predictor 2 + PNG Predictors 10–15), `LZWDecode` (MSB-first 9–12-bit + `EarlyChange`
//!   0/1 + predictors), `ASCIIHexDecode`, `ASCII85Decode`, `RunLengthDecode`, `DCTDecode`,
//!   and `JPXDecode` passthrough with strict bounded decompression ceilings.
//! - Object graph, classic `xref`, `/XRef` streams, `/ObjStm` compressed object streams,
//!   incremental `/Prev` & `/XRefStm` chains, and lenient full-file recovery (`parser.rs`).
//! - Standard Security Handler R2–R6 (`crypto.rs`): MD5 + RC4 / AES-128-CBC and
//!   SHA-256/384/512 + Algorithm 2.A/2.B + AES-256-CBC with seamless empty-password opening.
//! - Font encoding, CMap, AGL glyph-name, `/Differences`, TrueType `cmap` fallback, and
//!   `/Widths`/`/W`/`/DW` advance engine (`cmap.rs`).
//! - Content stream interpreter (`content.rs`): full graphics & text state stack, vector
//!   paths, Form XObject recursion (with `/Matrix`, `/BBox`, cycle guard), and Image
//!   XObjects + inline images (`DeviceRGB`/`DeviceGray`/`DeviceCMYK`/`Indexed`/`ICCBased`
//!   + `/SMask` RGBA compositing).
//! - Ruled-table & merged-cell (`row_span`/`col_span`) inference, multi-column newspaper
//!   gutter detection, running header/footer extraction, and `Editable`/`Fidelity` Document
//!   IR reconstruction (`tables.rs`, `reconstruct.rs`).

pub mod cmap;
pub mod content;
pub mod crypto;
pub mod filters;
pub mod parser;
pub mod reconstruct;
pub mod tables;

use crate::error::Result;
use crate::model::Document;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

/// Layout reconstruction profile when importing a PDF into Document IR.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ImportProfile {
    /// Reconstruct flowing paragraphs, headings, multi-column layouts, and grid-detected tables for editing.
    #[default]
    Editable,
    /// Preserve exact page MediaBox dimensions and emit structured positioned blocks/tables/shapes/images.
    Fidelity,
}

/// Backward-compatible alias for [`ImportProfile`].
pub type PdfImportMode = ImportProfile;

/// Bounded safety limits protecting against hostile or malformed PDF inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfResourceProfile {
    pub max_pages: usize,
    pub max_stream_bytes: usize,
    pub max_objects: usize,
}

impl Default for PdfResourceProfile {
    fn default() -> Self {
        Self::standard()
    }
}

impl PdfResourceProfile {
    /// Standard desktop/server resource budget (64 MiB max stream, 1,024 pages, 50,000 objects).
    pub fn standard() -> Self {
        Self {
            max_pages: 1_024,
            max_stream_bytes: 64 * 1024 * 1024, // 64 MiB
            max_objects: 50_000,
        }
    }

    /// Constrained budget for WASM and untrusted multi-tenant workloads.
    pub fn constrained() -> Self {
        Self {
            max_pages: 128,
            max_stream_bytes: 16 * 1024 * 1024, // 16 MiB
            max_objects: 15_000,
        }
    }

    /// Overrides the maximum page budget.
    pub fn with_max_pages(mut self, max_pages: usize) -> Self {
        self.max_pages = max_pages;
        self
    }

    /// Overrides the maximum decoded stream size budget in bytes.
    pub fn with_max_stream_bytes(mut self, max_stream_bytes: usize) -> Self {
        self.max_stream_bytes = max_stream_bytes;
        self
    }

    /// Overrides the maximum PDF object count budget.
    pub fn with_max_objects(mut self, max_objects: usize) -> Self {
        self.max_objects = max_objects;
        self
    }
}

/// Options controlling PDF import behavior and resource budgets.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PdfImportOptions {
    pub profile: ImportProfile,
    pub password: Option<String>,
    pub resources: PdfResourceProfile,
}

impl PdfImportOptions {
    /// Creates default [`PdfImportOptions`] (`ImportProfile::Editable`, standard resource budget).
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects the PDF reconstruction profile (`Editable` or `Fidelity`).
    pub fn with_profile(mut self, profile: ImportProfile) -> Self {
        self.profile = profile;
        self
    }

    /// Supplies a decryption password for encrypted PDF inputs.
    pub fn with_password(mut self, password: impl Into<String>) -> Self {
        self.password = Some(password.into());
        self
    }

    /// Sets explicit resource safety ceilings.
    pub fn with_resources(mut self, resources: PdfResourceProfile) -> Self {
        self.resources = resources;
        self
    }
}

/// Quantitative summary of a completed or cancelled PDF import run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfImportStats {
    pub page_count: usize,
    pub imported_pages: usize,
    pub extracted_paragraphs: usize,
    pub detected_tables: usize,
    pub extracted_images: usize,
    pub cancelled: bool,
}

/// Output of importing a PDF into the `Document` IR.
#[derive(Debug, Clone)]
pub struct PdfImportResult {
    pub document: Document,
    pub stats: PdfImportStats,
}

/// Import a PDF 1.4–1.7 byte buffer into `Document` IR.
pub fn import_pdf_bytes(bytes: &[u8], options: &PdfImportOptions) -> Result<PdfImportResult> {
    import_pdf_bytes_with_cancellation(bytes, options, None, None, |_, _| true)
}

/// Import a PDF 1.4–1.7 byte buffer with per-page progress and clean cancellation.
///
/// `on_page(page_index_0_based, total_pages)` is invoked before interpreting each page;
/// returning `false` cancels cleanly with `stats.cancelled = true` and returns the pages
/// imported so far.
pub fn import_pdf_bytes_with_progress<F>(
    bytes: &[u8],
    options: &PdfImportOptions,
    on_page: F,
) -> Result<PdfImportResult>
where
    F: FnMut(usize, usize) -> bool,
{
    import_pdf_bytes_with_cancellation(bytes, options, None, None, on_page)
}

/// Import a PDF 1.4–1.7 byte buffer with optional 0-based inclusive page range
/// `pages: Option<(start_page, end_page)>` and cooperative [`AtomicBool`] cancellation flag.
pub fn import_pdf_bytes_with_options(
    bytes: &[u8],
    options: &PdfImportOptions,
    pages: Option<(usize, usize)>,
    cancel: Option<&AtomicBool>,
) -> Result<PdfImportResult> {
    import_pdf_bytes_with_cancellation(bytes, options, pages, cancel, |_, _| true)
}

/// Import a PDF 1.4–1.7 byte buffer with optional 0-based inclusive page range,
/// cooperative [`AtomicBool`] cancellation flag, and per-page progress callback.
pub fn import_pdf_bytes_with_cancellation<F>(
    bytes: &[u8],
    options: &PdfImportOptions,
    pages: Option<(usize, usize)>,
    cancel: Option<&AtomicBool>,
    mut on_page: F,
) -> Result<PdfImportResult>
where
    F: FnMut(usize, usize) -> bool,
{
    let pdf = parser::PdfDocument::parse_with_password(
        bytes,
        &options.resources,
        options.password.as_deref(),
    )?;

    let declared_total = pdf.total_page_count();
    let max_pages = options.resources.max_pages.max(1);
    let page_specs = pdf.pages_in_range(max_pages, pages)?;
    let page_count = declared_total.max(page_specs.len());
    let metadata = pdf.metadata();

    let mut interpreted_pages = Vec::with_capacity(page_specs.len());
    let mut cancelled = false;

    for (idx, spec) in page_specs.iter().enumerate() {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            cancelled = true;
            break;
        }
        if !on_page(idx, page_count) {
            cancelled = true;
            break;
        }
        interpreted_pages.push(content::interpret_page(&pdf, spec));
    }

    let imported_pages = interpreted_pages.len();
    let (document, counts) =
        reconstruct::reconstruct_document(&interpreted_pages, &metadata, options.profile);

    Ok(PdfImportResult {
        document,
        stats: PdfImportStats {
            page_count,
            imported_pages,
            extracted_paragraphs: counts.extracted_paragraphs,
            detected_tables: counts.detected_tables,
            extracted_images: counts.extracted_images,
            cancelled,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Hwp2xError;
    use crate::model::{
        Alignment, BinDataItem, CharShape, Document, HeadingKind, InlineControl, ParaShape,
        Paragraph, PictureObject, Run, Table, TextWrapMode,
    };
    use crate::paint::build_page_layer_tree;
    use crate::renderer::{pagination, pdf as pdf_renderer};
    use crate::serializer;
    use crate::units::{ColorRef, HwpUnit};
    use flate2::{
        Compression,
        write::{DeflateEncoder, ZlibEncoder},
    };
    use std::io::Write;
    use std::path::PathBuf;

    fn make_test_png() -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, 4, 4);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("png header");
            let data = vec![200u8; 4 * 4 * 3];
            writer.write_image_data(&data).expect("png data");
        }
        out
    }

    fn zlib_compress(raw: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(raw).unwrap();
        enc.finish().unwrap()
    }

    fn build_synthetic_pdf(objects: &[Vec<u8>], extra_trailer: &str, omit_xref: bool) -> Vec<u8> {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = vec![0usize];
        for (i, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            pdf.extend_from_slice(body);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        if !omit_xref {
            let xref_pos = pdf.len();
            pdf.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
            pdf.extend_from_slice(b"0000000000 65535 f \n");
            for off in offsets.iter().skip(1) {
                pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            }
            pdf.extend_from_slice(
                format!(
                    "trailer\n<< /Size {} /Root 1 0 R {extra_trailer} >>\nstartxref\n{xref_pos}\n%%EOF\n",
                    offsets.len()
                )
                .as_bytes(),
            );
        } else {
            pdf.extend_from_slice(
                format!("trailer\n<< /Root 1 0 R {extra_trailer} >>\n%%EOF\n").as_bytes(),
            );
        }
        pdf
    }

    /// MSB-first LZW encoder for verifying both `EarlyChange=1` and `EarlyChange=0`.
    fn lzw_encode_msb(input: &[u8], early_change: bool) -> Vec<u8> {
        let mut bits: Vec<u8> = Vec::new();
        let mut push_code = |code: usize, width: usize| {
            for b in (0..width).rev() {
                bits.push(((code >> b) & 1) as u8);
            }
        };

        let mut dict: std::collections::HashMap<Vec<u8>, usize> = std::collections::HashMap::new();
        let reset = |d: &mut std::collections::HashMap<Vec<u8>, usize>| {
            d.clear();
            for b in 0u8..=255 {
                d.insert(vec![b], usize::from(b));
            }
        };
        reset(&mut dict);
        let mut next_code = 258usize;
        let mut code_size = 9usize;

        push_code(256, code_size); // Clear
        let mut w: Vec<u8> = Vec::new();
        for &byte in input {
            let mut wk = w.clone();
            wk.push(byte);
            if dict.contains_key(&wk) {
                w = wk;
            } else {
                if let Some(&code) = dict.get(&w) {
                    push_code(code, code_size);
                }
                if next_code < 4096 {
                    dict.insert(wk, next_code);
                    next_code += 1;
                    let threshold = (1usize << code_size) + usize::from(!early_change);
                    if next_code == threshold && code_size < 12 {
                        code_size += 1;
                    }
                } else {
                    push_code(256, code_size);
                    reset(&mut dict);
                    next_code = 258;
                    code_size = 9;
                }
                w = vec![byte];
            }
        }
        if !w.is_empty()
            && let Some(&code) = dict.get(&w)
        {
            push_code(code, code_size);
        }
        push_code(257, code_size); // EOD

        let mut out = Vec::with_capacity(bits.len().div_ceil(8));
        for chunk in bits.chunks(8) {
            let mut byte = 0u8;
            for (idx, &bit) in chunk.iter().enumerate() {
                byte |= bit << (7 - idx);
            }
            out.push(byte);
        }
        out
    }

    fn hex_encode(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    // ------------------------------------------------------------------------
    // Existing baseline tests (preserved intact)
    // ------------------------------------------------------------------------

    #[test]
    fn roundtrip_own_renderer_pdf_editable_and_fidelity() {
        let mut doc = Document::new_blank();
        doc.summary.title = "Roundtrip Spec".to_string();
        doc.sections[0].paragraphs.clear();

        let h1_cs = doc.doc_info.push_char_shape(CharShape {
            base_size: HwpUnit::from_pt(18.0),
            bold: true,
            text_color: ColorRef::rgb(20, 45, 90),
            ..CharShape::default()
        });
        let h1_ps = doc.doc_info.push_para_shape(ParaShape {
            alignment: Alignment::Center,
            space_after: HwpUnit::from_pt(8.0),
            ..ParaShape::default()
        });
        doc.sections[0]
            .paragraphs
            .push(Paragraph::styled_text(h1_ps, h1_cs, "Quarterly Report"));

        doc.sections[0].paragraphs.push(Paragraph::from_text(
            "Pure-Rust PDF round-trip test paragraph with clear ASCII text.",
        ));

        let content_w = doc.sections[0].page_def.content_width();
        let mut table = Table::new_grid(1, 3, 3, content_w);
        if let Some(c) = table.cell_mut(0, 0) {
            c.paragraphs = vec![Paragraph::from_text("Item")];
        }
        if let Some(c) = table.cell_mut(0, 1) {
            c.paragraphs = vec![Paragraph::from_text("Qty")];
        }
        if let Some(c) = table.cell_mut(0, 2) {
            c.paragraphs = vec![Paragraph::from_text("Price")];
        }
        if let Some(c) = table.cell_mut(1, 0) {
            c.paragraphs = vec![Paragraph::from_text("Alpha")];
        }
        if let Some(c) = table.cell_mut(1, 1) {
            c.paragraphs = vec![Paragraph::from_text("2")];
        }
        if let Some(c) = table.cell_mut(1, 2) {
            c.paragraphs = vec![Paragraph::from_text("100")];
        }
        if let Some(c) = table.cell_mut(2, 0) {
            c.paragraphs = vec![Paragraph::from_text("Beta")];
        }
        if let Some(c) = table.cell_mut(2, 1) {
            c.paragraphs = vec![Paragraph::from_text("5")];
        }
        if let Some(c) = table.cell_mut(2, 2) {
            c.paragraphs = vec![Paragraph::from_text("250")];
        }
        doc.sections[0]
            .paragraphs
            .push(Paragraph::with_table(table));

        let png_bytes = make_test_png();
        doc.doc_info.bin_data.push(BinDataItem {
            id: 1,
            name: "BIN0001.png".to_string(),
            ext: "png".to_string(),
            data: png_bytes,
        });
        doc.sections[0].paragraphs.push(Paragraph {
            runs: vec![Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: 1,
                    width: HwpUnit::from_pt(80.0),
                    height: HwpUnit::from_pt(60.0),
                    treat_as_char: true,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    alt_text: "chart".to_string(),
                }),
            )],
            ..Paragraph::default()
        });

        let pages = pagination::paginate_document(&doc);
        let trees: Vec<_> = pages.iter().map(|p| build_page_layer_tree(p, 1)).collect();
        let pdf_bytes = pdf_renderer::render_pdf_bytes(&trees);

        let editable = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default())
            .expect("editable PDF import must succeed");
        assert_eq!(editable.stats.page_count, 1);
        assert_eq!(editable.stats.imported_pages, 1);
        assert!(!editable.stats.cancelled);
        assert!(editable.stats.extracted_paragraphs >= 2);
        assert_eq!(editable.stats.detected_tables, 1);
        assert_eq!(editable.stats.extracted_images, 1);
        assert_eq!(editable.document.doc_info.bin_data.len(), 1);
        assert!(
            editable.document.doc_info.bin_data[0]
                .data
                .starts_with(b"\x89PNG\r\n\x1a\n")
        );

        let all_text: String = editable.document.sections[0]
            .paragraphs
            .iter()
            .map(Paragraph::plain_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all_text.contains("Quarterly Report"), "got: {all_text}");
        assert!(
            all_text.contains("Pure-Rust PDF round-trip"),
            "got: {all_text}"
        );

        let has_heading = editable.document.sections[0].paragraphs.iter().any(|p| {
            p.plain_text().contains("Quarterly Report")
                && editable
                    .document
                    .doc_info
                    .para_shape(p.para_shape_id)
                    .heading_kind
                    == HeadingKind::Outline
        });
        assert!(
            has_heading,
            "18pt title should be detected as an outline heading"
        );

        let tbl = editable.document.sections[0]
            .paragraphs
            .iter()
            .flat_map(Paragraph::tables)
            .next()
            .expect("table should be present in Editable IR");
        assert_eq!(tbl.row_count, 3);
        assert_eq!(tbl.col_count, 3);
        assert!(tbl.cell(0, 0).unwrap().plain_text().contains("Item"));
        assert!(tbl.cell(1, 0).unwrap().plain_text().contains("Alpha"));
        assert!(tbl.cell(2, 2).unwrap().plain_text().contains("250"));

        let hwp5_bytes = serializer::hwp5::serialize_hwp5(&editable.document)
            .expect("serialize imported doc to HWP5");
        let hwpx_bytes = serializer::hwpx::serialize_hwpx(&editable.document)
            .expect("serialize imported doc to HWPX");
        assert!(!hwp5_bytes.is_empty());
        assert!(!hwpx_bytes.is_empty());

        let fidelity = import_pdf_bytes(
            &pdf_bytes,
            &PdfImportOptions {
                profile: ImportProfile::Fidelity,
                ..PdfImportOptions::default()
            },
        )
        .expect("fidelity PDF import must succeed");
        assert_eq!(fidelity.stats.detected_tables, 1);
        assert_eq!(fidelity.stats.extracted_images, 1);
        let fid_has_textbox = fidelity.document.sections[0].paragraphs.iter().any(|p| {
            p.runs
                .iter()
                .any(|r| matches!(r.control, Some(InlineControl::TextBox(_))))
        });
        assert!(
            fid_has_textbox,
            "Fidelity profile should emit TextBox blocks"
        );
        let fid_text: String = fidelity.document.sections[0]
            .paragraphs
            .iter()
            .map(Paragraph::plain_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(fid_text.contains("Quarterly Report"));
    }

    #[test]
    fn tounicode_cmap_decodes_korean_hangul_bfchar_and_bfrange() {
        let cmap_body = b"\
/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
2 beginbfchar
<0001> <D55C>
<0002> <AE00>
endbfchar
1 beginbfrange
<0010> <0012> <AC00>
endbfrange
endcmap
end
end";
        let cmap_flate = zlib_compress(cmap_body);

        let mut cmap_obj = format!(
            "<< /Filter /FlateDecode /Length {} >>\nstream\n",
            cmap_flate.len()
        )
        .into_bytes();
        cmap_obj.extend_from_slice(&cmap_flate);
        cmap_obj.extend_from_slice(b"\nendstream");

        let content = b"BT /F1 12 Tf 72 720 Td <00010002001000110012> Tj ET";
        let mut content_obj = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        content_obj.extend_from_slice(content);
        content_obj.extend_from_slice(b"\nendstream");

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 6 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type0 /BaseFont /NanumGothic-Bold /Encoding /Identity-H /ToUnicode 5 0 R >>".to_vec(),
            cmap_obj,
            content_obj,
        ];
        let pdf_bytes = build_synthetic_pdf(&objects, "", false);

        let res = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default())
            .expect("ToUnicode Korean PDF import");
        let text = res.document.sections[0].paragraphs[0].plain_text();
        assert_eq!(text, "한글가각갂");
        let cs = res
            .document
            .doc_info
            .char_shape(res.document.sections[0].paragraphs[0].runs[0].char_shape_id);
        assert!(cs.bold);
    }

    #[test]
    fn ascii_hex_ascii85_and_literal_string_escapes() {
        let plain = b"BT /F1 11 Tf 72 700 Td (Hello \\(PDF\\) \\101\\\\B) Tj ET";
        let hex: String = plain.iter().map(|b| format!("{b:02X}")).collect();
        let hex_stream = format!("{hex}>");
        let content_obj = format!(
            "<< /Filter /ASCIIHexDecode /Length {} >>\nstream\n{hex_stream}\nendstream",
            hex_stream.len()
        )
        .into_bytes();

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            content_obj,
        ];
        let pdf_bytes = build_synthetic_pdf(&objects, "", false);

        let res = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default()).unwrap();
        let text = res.document.sections[0].paragraphs[0].plain_text();
        assert_eq!(text, "Hello (PDF) A\\B");

        let a85 = parser::decode_ascii85(b"9jqo^~>", 1024).unwrap();
        assert_eq!(a85, b"Man ");
    }

    #[test]
    fn encrypted_pdf_returns_unsupported() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [] /Count 0 >>".to_vec(),
            b"<< /Filter /Standard /V 2 /R 3 /Length 128 >>".to_vec(),
        ];
        let pdf_bytes = build_synthetic_pdf(&objects, "/Encrypt 3 0 R", false);

        let err = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default()).unwrap_err();
        assert!(
            matches!(err.root_cause(), Hwp2xError::Unsupported(_)),
            "expected Unsupported for encrypted PDF, got {err:?}"
        );
    }

    #[test]
    fn progress_callback_cancels_cleanly_mid_document() {
        let mut objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 5 0 R 7 0 R 9 0 R] /Count 4 >>".to_vec(),
        ];
        for p in 1..=4 {
            let content_id = 2 + p * 2;
            objects.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 11 0 R >> >> /Contents {content_id} 0 R >>"
                )
                .into_bytes(),
            );
            let stream = format!("BT /F1 11 Tf 72 720 Td (Page {p} Content) Tj ET");
            objects.push(
                format!(
                    "<< /Length {} >>\nstream\n{stream}\nendstream",
                    stream.len()
                )
                .into_bytes(),
            );
        }
        objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
        let pdf_bytes = build_synthetic_pdf(&objects, "", false);

        let mut visited = Vec::new();
        let res = import_pdf_bytes_with_progress(
            &pdf_bytes,
            &PdfImportOptions::default(),
            |idx, total| {
                visited.push((idx, total));
                idx < 2
            },
        )
        .expect("cancelled import should return Ok partial result");

        assert_eq!(res.stats.page_count, 4);
        assert_eq!(res.stats.imported_pages, 2);
        assert!(res.stats.cancelled);
        assert_eq!(visited, vec![(0, 4), (1, 4), (2, 4)]);

        let all_text: String = res.document.sections[0]
            .paragraphs
            .iter()
            .map(Paragraph::plain_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all_text.contains("Page 1 Content"));
        assert!(all_text.contains("Page 2 Content"));
        assert!(!all_text.contains("Page 3 Content"));

        let immediate =
            import_pdf_bytes_with_progress(&pdf_bytes, &PdfImportOptions::default(), |_, _| false)
                .unwrap();
        assert!(immediate.stats.cancelled);
        assert_eq!(immediate.stats.imported_pages, 0);
        assert_eq!(immediate.document.sections.len(), 1);
    }

    #[test]
    fn fallback_scan_without_xref_and_invalid_header_rejection() {
        let stream = b"BT /F1 12 Tf 72 700 Td [(Fallback) -260 (Scan) -260 (OK)] TJ ET";
        let mut content_obj = format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
        content_obj.extend_from_slice(stream);
        content_obj.extend_from_slice(b"\nendstream");

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            content_obj,
        ];
        let pdf_bytes = build_synthetic_pdf(&objects, "", true);
        let res = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default()).unwrap();
        assert_eq!(
            res.document.sections[0].paragraphs[0].plain_text(),
            "Fallback Scan OK"
        );

        let bad = import_pdf_bytes(b"NOT A PDF", &PdfImportOptions::default()).unwrap_err();
        assert!(matches!(bad.root_cause(), Hwp2xError::InvalidFormat(_)));
    }

    // ------------------------------------------------------------------------
    // Deep Wave 6A Tests: Filters, Predictors, LZW, RunLength, ASCII85/Hex
    // ------------------------------------------------------------------------

    #[test]
    fn filter_flate_png_all_5_predictors_raw_deflate_and_zip_bomb_guard() {
        // 5 rows x 6 bytes (Colors=3, Columns=2, bpc=8 -> bpp=3, row_bytes=6)
        let orig_rows: [[u8; 6]; 5] = [
            [10, 20, 30, 40, 50, 60],   // row 0: None (0)
            [15, 25, 35, 55, 75, 95],   // row 1: Sub (1)
            [25, 35, 45, 65, 85, 105],  // row 2: Up (2)
            [30, 40, 50, 80, 100, 120], // row 3: Average (3)
            [42, 18, 99, 100, 210, 15], // row 4: Paeth (4)
        ];

        let mut encoded = Vec::new();
        let mut prev = [0u8; 6];
        let bpp = 3usize;
        for (r_idx, row) in orig_rows.iter().enumerate() {
            let ftype = r_idx as u8;
            encoded.push(ftype);
            for i in 0..6 {
                let left = if i >= bpp { row[i - bpp] } else { 0 };
                let up = prev[i];
                let up_left = if i >= bpp { prev[i - bpp] } else { 0 };
                let pred = match ftype {
                    0 => 0,
                    1 => left,
                    2 => up,
                    3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                    4 => {
                        let (a, b, c) = (i32::from(left), i32::from(up), i32::from(up_left));
                        let p = a + b - c;
                        let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                        if pa <= pb && pa <= pc {
                            left
                        } else if pb <= pc {
                            up
                        } else {
                            up_left
                        }
                    }
                    _ => 0,
                };
                encoded.push(row[i].wrapping_sub(pred));
            }
            prev = *row;
        }

        let flat_orig: Vec<u8> = orig_rows.iter().flat_map(|r| r.iter().copied()).collect();
        let recovered = filters::apply_png_predictor(&encoded, 2, 3, 8, 1024).unwrap();
        assert_eq!(recovered, flat_orig);

        // Raw deflate (no zlib header) fallback
        let mut raw_enc = DeflateEncoder::new(Vec::new(), Compression::default());
        raw_enc.write_all(b"RawDeflatePayload12345").unwrap();
        let raw_deflated = raw_enc.finish().unwrap();
        let dec = filters::decode_flate(&raw_deflated, 1024).unwrap();
        assert_eq!(dec, b"RawDeflatePayload12345");

        // Bounded decompression zip-bomb ceiling enforcement
        let big = vec![b'A'; 4096];
        let zbig = zlib_compress(&big);
        let bomb_err = filters::decode_flate(&zbig, 256).unwrap_err();
        assert!(matches!(
            bomb_err.root_cause(),
            Hwp2xError::InvalidFormat(_)
        ));
    }

    #[test]
    fn filter_tiff_predictor_2_rgb_16bit_and_4bit() {
        // 8-bit RGB, 3 columns -> 9 bytes per row
        let orig = vec![10u8, 20, 30, 15, 25, 40, 25, 30, 50];
        let diff = vec![10u8, 20, 30, 5, 5, 10, 10, 5, 10];
        let dec = filters::apply_tiff_predictor_2(diff, 3, 3, 8, 1024).unwrap();
        assert_eq!(dec, orig);

        // 4-bit Grayscale, 4 columns -> 2 bytes: samples [2, 5, 9, 12] -> diffs [2, 3, 4, 3]
        let diff4 = vec![(2 << 4) | 3, (4 << 4) | 3];
        let dec4 = filters::apply_tiff_predictor_2(diff4, 4, 1, 4, 1024).unwrap();
        assert_eq!(dec4, vec![(2 << 4) | 5, (9 << 4) | 12]);
    }

    #[test]
    fn filter_lzw_early_change_1_and_0_across_bit_width_transitions() {
        // Build >1500 byte semi-random + repetitive payload to force 9->10->11-bit transitions
        let mut payload = Vec::new();
        for i in 0..1600usize {
            payload.push(((i * 37 + (i / 13) * 19) & 0xFF) as u8);
            if i % 17 == 0 {
                payload.extend_from_slice(b"ABCDABCD");
            }
        }

        let enc_early1 = lzw_encode_msb(&payload, true);
        let dec_early1 = filters::decode_lzw(&enc_early1, true, 64 * 1024).unwrap();
        assert_eq!(dec_early1, payload);

        let enc_early0 = lzw_encode_msb(&payload, false);
        let dec_early0 = filters::decode_lzw(&enc_early0, false, 64 * 1024).unwrap();
        assert_eq!(dec_early0, payload);

        // Zip-bomb limit check
        assert!(filters::decode_lzw(&enc_early1, true, 64).is_err());
    }

    #[test]
    fn filter_ascii85_z_shorthand_runlength_and_chained_filter_array() {
        // ASCII85 `z` shorthand + partial 3-char tail
        assert_eq!(
            filters::decode_ascii85(b"z 9jqo^ ~>", 1024).unwrap(),
            b"\x00\x00\x00\x00Man "
        );
        // RunLengthDecode: copy 3 bytes "ABC", repeat 'X' 5 times (257-5=252), EOD 128
        let rl_in = [2u8, b'A', b'B', b'C', 252, b'X', 128, 0, b'Z'];
        assert_eq!(
            filters::decode_run_length(&rl_in, 1024).unwrap(),
            b"ABCXXXXX"
        );
        // ASCIIHex odd trailing nibble ("414" -> 0x41, 0x40)
        assert_eq!(filters::decode_ascii_hex(b"41 4>", 1024).unwrap(), b"A@");

        // Chained filter array [/ASCIIHexDecode /RunLengthDecode] inside an actual PDF stream
        let content_plain = b"BT /F1 12 Tf 72 720 Td (Chained Filter OK) Tj ET";
        let mut rl_buf = Vec::new();
        rl_buf.push((content_plain.len() - 1) as u8);
        rl_buf.extend_from_slice(content_plain);
        rl_buf.push(128);
        let hex_rl = format!("{}>", hex_encode(&rl_buf));

        let content_obj = format!(
            "<< /Filter [/ASCIIHexDecode /RunLengthDecode] /Length {} >>\nstream\n{hex_rl}\nendstream",
            hex_rl.len()
        )
        .into_bytes();

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            content_obj,
        ];
        let pdf_bytes = build_synthetic_pdf(&objects, "", false);
        let res = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default()).unwrap();
        assert_eq!(
            res.document.sections[0].paragraphs[0].plain_text(),
            "Chained Filter OK"
        );
    }

    // ------------------------------------------------------------------------
    // Deep Wave 6A Tests: /XRef Streams + /ObjStm Compressed Object Streams
    // ------------------------------------------------------------------------

    #[test]
    fn xref_stream_with_png_predictor_and_objstm_unpacking() {
        // Build a PDF 1.5 file where Catalog (1), Pages (2), and Font (4) live inside
        // ObjStm (6), while Page (3) and Content (5) are uncompressed, indexed solely by
        // an Flate+PNG-Up-predicted /XRef stream (7)!
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");

        // Obj 3: Page
        let off3 = pdf.len();
        pdf.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        );

        // Obj 5: Content stream
        let off5 = pdf.len();
        let cs = b"BT /F1 12 Tf 72 720 Td (From PDF 1.5 ObjStm!) Tj ET";
        pdf.extend_from_slice(format!("5 0 obj\n<< /Length {} >>\nstream\n", cs.len()).as_bytes());
        pdf.extend_from_slice(cs);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        // Obj 6: ObjStm containing objects 1, 2, and 4
        let body1 = b"<< /Type /Catalog /Pages 2 0 R >>";
        let body2 = b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>";
        let body4 = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
        let mut bodies = Vec::new();
        let o1 = 0usize;
        bodies.extend_from_slice(body1);
        bodies.push(b' ');
        let o2 = bodies.len();
        bodies.extend_from_slice(body2);
        bodies.push(b' ');
        let o4 = bodies.len();
        bodies.extend_from_slice(body4);

        let header = format!("1 {o1} 2 {o2} 4 {o4} ");
        let first = header.len();
        let mut objstm_raw = header.into_bytes();
        objstm_raw.extend_from_slice(&bodies);
        let objstm_flate = zlib_compress(&objstm_raw);

        let off6 = pdf.len();
        pdf.extend_from_slice(
            format!(
                "6 0 obj\n<< /Type /ObjStm /N 3 /First {first} /Filter /FlateDecode /Length {} >>\nstream\n",
                objstm_flate.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&objstm_flate);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        // Obj 7: /XRef stream with /W [1 2 1] and PNG Up predictor (Predictor 12, Columns 4)
        let off7 = pdf.len();
        let rows: [[u8; 4]; 8] = [
            [0, 0, 0, 255],                                 // 0: free
            [2, 0, 6, 0],                                   // 1: in ObjStm 6, idx 0
            [2, 0, 6, 1],                                   // 2: in ObjStm 6, idx 1
            [1, (off3 >> 8) as u8, (off3 & 0xFF) as u8, 0], // 3: uncompressed
            [2, 0, 6, 2],                                   // 4: in ObjStm 6, idx 2
            [1, (off5 >> 8) as u8, (off5 & 0xFF) as u8, 0], // 5: uncompressed
            [1, (off6 >> 8) as u8, (off6 & 0xFF) as u8, 0], // 6: ObjStm
            [1, (off7 >> 8) as u8, (off7 & 0xFF) as u8, 0], // 7: XRef itself
        ];
        // Apply PNG Up filter (type 2) to each 4-byte row
        let mut pred_buf = Vec::new();
        let mut prev = [0u8; 4];
        for row in &rows {
            pred_buf.push(2); // PNG Up
            for i in 0..4 {
                pred_buf.push(row[i].wrapping_sub(prev[i]));
            }
            prev = *row;
        }
        let xref_flate = zlib_compress(&pred_buf);
        pdf.extend_from_slice(
            format!(
                "7 0 obj\n<< /Type /XRef /Size 8 /Root 1 0 R /W [1 2 1] /Index [0 8] /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 4 >> /Length {} >>\nstream\n",
                xref_flate.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&xref_flate);
        pdf.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{off7}\n%%EOF\n").as_bytes(),
        );

        let res = import_pdf_bytes(&pdf, &PdfImportOptions::default())
            .expect("PDF 1.5 XRef stream + ObjStm must import cleanly");
        assert_eq!(res.stats.imported_pages, 1);
        assert_eq!(
            res.document.sections[0].paragraphs[0].plain_text(),
            "From PDF 1.5 ObjStm!"
        );
    }

    // ------------------------------------------------------------------------
    // Deep Wave 6A Tests: Crypto Primitives & Standard Security Handler R3/R4/R5/R6
    // ------------------------------------------------------------------------

    #[test]
    fn crypto_primitives_match_rfc1321_and_fips180_4_vectors() {
        assert_eq!(
            hex_encode(&crypto::md5(b"abc")),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            hex_encode(&crypto::sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex_encode(&crypto::sha384(b"abc")),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
        );
        assert_eq!(
            hex_encode(&crypto::sha512(b"abc")),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }

    fn build_r3_r4_encrypted_pdf(user_pwd: &str, use_aes128: bool, plain_text: &str) -> Vec<u8> {
        let file_id = b"0123456789ABCDEF";
        let o_bytes = [0x5Au8; 32];
        let p_val: i32 = -4;
        let rev = if use_aes128 { 4 } else { 3 };
        let key_len = 16usize;

        let file_key = crypto::compute_file_key_r2_r4(
            user_pwd.as_bytes(),
            &o_bytes,
            p_val,
            file_id,
            rev,
            key_len,
            true,
        );
        let u_bytes = crypto::compute_user_entry_r2_r4(&file_key, file_id, rev);

        let content_plain = format!("BT /F1 12 Tf 72 720 Td ({plain_text}) Tj ET");
        // Content stream will be object #5, gen 0
        let obj_key = crypto::derive_object_key(&file_key, 5, 0, use_aes128);
        let encrypted_stream = if use_aes128 {
            let iv = [0x11u8; 16];
            let k16: [u8; 16] = obj_key[..16].try_into().unwrap();
            let mut buf = iv.to_vec();
            buf.extend_from_slice(&crypto::aes_128_cbc_encrypt_pkcs7(
                &k16,
                &iv,
                content_plain.as_bytes(),
            ));
            buf
        } else {
            crypto::rc4(&obj_key, content_plain.as_bytes())
        };

        let mut content_obj =
            format!("<< /Length {} >>\nstream\n", encrypted_stream.len()).into_bytes();
        content_obj.extend_from_slice(&encrypted_stream);
        content_obj.extend_from_slice(b"\nendstream");

        let enc_dict = if use_aes128 {
            format!(
                "<< /Filter /Standard /V 4 /R 4 /Length 128 /P {p_val} /O <{}> /U <{}> /CF << /StdCF << /CFM /AESV2 /Length 16 >> >> /StmF /StdCF /StrF /StdCF >>",
                hex_encode(&o_bytes),
                hex_encode(&u_bytes),
            )
        } else {
            format!(
                "<< /Filter /Standard /V 2 /R 3 /Length 128 /P {p_val} /O <{}> /U <{}> >>",
                hex_encode(&o_bytes),
                hex_encode(&u_bytes),
            )
        };

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            content_obj,
            enc_dict.into_bytes(),
        ];
        let extra = format!(
            "/Encrypt 6 0 R /ID [<{}> <{}>]",
            hex_encode(file_id),
            hex_encode(file_id)
        );
        build_synthetic_pdf(&objects, &extra, false)
    }

    #[test]
    fn encrypted_pdf_r3_rc4_and_r4_aes128_seamless_empty_and_password_protected() {
        // 1. R3 RC4 encrypted with EMPTY user password opens seamlessly with password: None
        let empty_pdf = build_r3_r4_encrypted_pdf("", false, "Seamless Empty Password");
        let res = import_pdf_bytes(&empty_pdf, &PdfImportOptions::default())
            .expect("empty-password encrypted PDF should open seamlessly");
        assert_eq!(
            res.document.sections[0].paragraphs[0].plain_text(),
            "Seamless Empty Password"
        );

        // 2. R4 AES-128-CBC encrypted with user password "open-sesame"
        let aes_pdf = build_r3_r4_encrypted_pdf("open-sesame", true, "AES128 Decrypted OK");

        // Missing password -> PasswordRequired
        let err_req = import_pdf_bytes(&aes_pdf, &PdfImportOptions::default()).unwrap_err();
        assert!(err_req.to_string().contains("PasswordRequired"));

        // Wrong password -> WrongPassword
        let err_wrong = import_pdf_bytes(
            &aes_pdf,
            &PdfImportOptions {
                password: Some("wrong-pw".to_string()),
                ..PdfImportOptions::default()
            },
        )
        .unwrap_err();
        assert!(err_wrong.to_string().contains("WrongPassword"));

        // Correct password -> succeeds!
        let ok = import_pdf_bytes(
            &aes_pdf,
            &PdfImportOptions {
                password: Some("open-sesame".to_string()),
                ..PdfImportOptions::default()
            },
        )
        .expect("AES-128-CBC R4 PDF must decrypt with correct password");
        assert_eq!(
            ok.document.sections[0].paragraphs[0].plain_text(),
            "AES128 Decrypted OK"
        );
    }

    #[test]
    fn encrypted_pdf_r5_and_r6_aes256_cbc_decryption() {
        for is_r6 in [false, true] {
            let pwd = if is_r6 {
                b"r6-hardened" as &[u8]
            } else {
                b"r5-secret"
            };
            let file_key = [0x42u8; 32];
            let u_val_salt = [0x10u8; 8];
            let u_key_salt = [0x20u8; 8];
            let zero_iv = [0u8; 16];

            let (u_hash, inter_key) = if is_r6 {
                (
                    crypto::compute_r6_hash(pwd, &u_val_salt, &[]),
                    crypto::compute_r6_hash(pwd, &u_key_salt, &[]),
                )
            } else {
                let mut b1 = pwd.to_vec();
                b1.extend_from_slice(&u_val_salt);
                let mut b2 = pwd.to_vec();
                b2.extend_from_slice(&u_key_salt);
                (crypto::sha256(&b1), crypto::sha256(&b2))
            };

            let mut u_entry = Vec::with_capacity(48);
            u_entry.extend_from_slice(&u_hash);
            u_entry.extend_from_slice(&u_val_salt);
            u_entry.extend_from_slice(&u_key_salt);
            let ue_entry = crypto::aes_256_cbc_encrypt_nopad(&inter_key, &zero_iv, &file_key);
            let o_entry = [0x77u8; 48];
            let oe_entry = [0x88u8; 32];

            let label = if is_r6 {
                "R6 AES256 OK"
            } else {
                "R5 AES256 OK"
            };
            let content_plain = format!("BT /F1 12 Tf 72 720 Td ({label}) Tj ET");
            let iv = [0x33u8; 16];
            let mut enc_stream = iv.to_vec();
            enc_stream.extend_from_slice(&crypto::aes_256_cbc_encrypt_pkcs7(
                &file_key,
                &iv,
                content_plain.as_bytes(),
            ));
            let mut content_obj =
                format!("<< /Length {} >>\nstream\n", enc_stream.len()).into_bytes();
            content_obj.extend_from_slice(&enc_stream);
            content_obj.extend_from_slice(b"\nendstream");

            let r_num = if is_r6 { 6 } else { 5 };
            let enc_dict = format!(
                "<< /Filter /Standard /V 5 /R {r_num} /Length 256 /P -4 /O <{}> /U <{}> /OE <{}> /UE <{}> /CF << /StdCF << /CFM /AESV3 /Length 32 >> >> /StmF /StdCF /StrF /StdCF >>",
                hex_encode(&o_entry),
                hex_encode(&u_entry),
                hex_encode(&oe_entry),
                hex_encode(&ue_entry),
            );
            let objects = vec![
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
                b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
                content_obj,
                enc_dict.into_bytes(),
            ];
            let pdf_bytes = build_synthetic_pdf(&objects, "/Encrypt 6 0 R", false);

            let res = import_pdf_bytes(
                &pdf_bytes,
                &PdfImportOptions {
                    password: Some(std::str::from_utf8(pwd).unwrap().to_string()),
                    ..PdfImportOptions::default()
                },
            )
            .expect("R5/R6 AES-256-CBC decryption must succeed");
            assert_eq!(res.document.sections[0].paragraphs[0].plain_text(), label);
        }
    }

    // ------------------------------------------------------------------------
    // Deep Wave 6A Tests: AGL, /Differences, Variable-Width CMap, /W Widths
    // ------------------------------------------------------------------------

    #[test]
    fn cmap_bfrange_array_surrogate_pair_and_mixed_codespace() {
        let cmap_data = b"\
begincmap
2 begincodespacerange
<00> <7F>
<8000> <FFFF>
endcodespacerange
1 beginbfchar
<41> <0041>
endbfchar
2 beginbfrange
<8001> <8002> [<00660069> <0066006C>]
<8010> <8011> <D83DDE00>
endbfrange
endcmap";
        let cmap = cmap::ToUnicodeCMap::parse(cmap_data);
        // 1-byte <41> ('A') + 2-byte <8001> ("fi") + <8002> ("fl") + <8010> ("😀") + <8011> ("😁")
        let decoded = cmap.decode(&[0x41, 0x80, 0x01, 0x80, 0x02, 0x80, 0x10, 0x80, 0x11]);
        assert_eq!(decoded, "Afifl\u{1F600}\u{1F601}");
    }

    #[test]
    fn font_encodings_agl_differences_and_cidfont_widths() {
        // AGL ligatures, Greek, math, uniXXXX, uXXXXX, variant suffix
        assert_eq!(cmap::glyph_name_to_unicode("fi").as_deref(), Some("fi"));
        assert_eq!(cmap::glyph_name_to_unicode("ffi").as_deref(), Some("ffi"));
        assert_eq!(
            cmap::glyph_name_to_unicode("f_l.liga").as_deref(),
            Some("fl")
        );
        assert_eq!(
            cmap::glyph_name_to_unicode("uniD55C").as_deref(),
            Some("한")
        );
        assert_eq!(cmap::glyph_name_to_unicode("u1F600").as_deref(), Some("😀"));
        assert_eq!(cmap::glyph_name_to_unicode("alpha").as_deref(), Some("α"));
        assert_eq!(
            cmap::glyph_name_to_unicode("summation").as_deref(),
            Some("∑")
        );

        // Standard encodings
        assert_eq!(cmap::mac_roman_decode(0x8E), 'é');
        assert_eq!(cmap::standard_encoding_decode(0xAE), '\u{FB01}');
        assert_eq!(cmap::symbol_encoding_decode(0x70), 'π');
        assert_eq!(cmap::zapf_dingbats_decode(0x33), '\u{2713}'); // checkmark

        // Full PDF with /Differences (ligatures + Greek) AND Type0 CIDFont /W + /DW
        let content = b"BT /F1 12 Tf 72 720 Td <010203> Tj ET";
        let mut content_obj = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        content_obj.extend_from_slice(content);
        content_obj.extend_from_slice(b"\nendstream");

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R /F2 6 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman /Encoding << /BaseEncoding /WinAnsiEncoding /Differences [1 /fi /alpha /uni0021] >> >>".to_vec(),
            content_obj,
            b"<< /Type /Font /Subtype /Type0 /BaseFont /NotoSansKR /Encoding /Identity-H /DescendantFonts [7 0 R] >>".to_vec(),
            b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /NotoSansKR /DW 1000 /W [1 [500 600] 10 20 750] >>".to_vec(),
        ];
        let pdf_bytes = build_synthetic_pdf(&objects, "", false);
        let parsed =
            parser::PdfDocument::parse(&pdf_bytes, &PdfResourceProfile::default()).unwrap();
        let f2 = parsed.load_font_info(&parser::PdfObj::Ref(6, 0));
        assert_eq!(f2.widths.lookup_width(1), Some(500.0));
        assert_eq!(f2.widths.lookup_width(2), Some(600.0));
        assert_eq!(f2.widths.lookup_width(15), Some(750.0));
        assert_eq!(f2.widths.lookup_width(999), Some(1000.0));

        let res = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default()).unwrap();
        assert_eq!(res.document.sections[0].paragraphs[0].plain_text(), "fiα!");
    }

    // ------------------------------------------------------------------------
    // Deep Wave 6A Tests: Form XObjects, Image XObjects (Indexed/SMask/JPX)
    // ------------------------------------------------------------------------

    #[test]
    fn form_xobject_matrix_bbox_and_cycle_guard() {
        // Main page invokes Form XObject /Fm1 twice: once normal, and /Fm1 tries to invoke itself (cycle!)
        let page_cs = b"q 1 0 0 1 10 20 cm /Fm1 Do Q";
        let mut page_cs_obj = format!("<< /Length {} >>\nstream\n", page_cs.len()).into_bytes();
        page_cs_obj.extend_from_slice(page_cs);
        page_cs_obj.extend_from_slice(b"\nendstream");

        let form_cs = b"BT /F1 12 Tf 0 0 Td (Inside Form XObject) Tj ET /Fm1 Do";
        let mut form_obj = format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 200 100] /Matrix [1 0 0 1 60 700] /Resources << /Font << /F1 4 0 R >> /XObject << /Fm1 6 0 R >> >> /Length {} >>\nstream\n",
            form_cs.len()
        )
        .into_bytes();
        form_obj.extend_from_slice(form_cs);
        form_obj.extend_from_slice(b"\nendstream");

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> /XObject << /Fm1 6 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            page_cs_obj,
            form_obj,
        ];
        let pdf_bytes = build_synthetic_pdf(&objects, "", false);
        let res = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default()).unwrap();
        // Cycle guard ensures the text is emitted exactly once without infinite recursion!
        assert_eq!(res.document.sections[0].paragraphs.len(), 1);
        assert_eq!(
            res.document.sections[0].paragraphs[0].plain_text(),
            "Inside Form XObject"
        );
    }

    #[test]
    fn image_xobject_indexed_palette_smask_and_jpx_passthrough() {
        // 2x2 Indexed image (2 palette colors: red, blue) with 2x2 /SMask alpha + 2nd JPX image
        let img_data = vec![0u8, 1, 1, 0];
        let smask_data = vec![255u8, 128, 64, 0];
        let jpx_data = vec![0x00, 0x00, 0x00, 0x0C, b'j', b'P', b' ', b' '];

        let cs = b"q 50 0 0 50 72 600 cm /Im1 Do Q q 40 0 0 40 200 600 cm /Im2 Do Q";
        let mut cs_obj = format!("<< /Length {} >>\nstream\n", cs.len()).into_bytes();
        cs_obj.extend_from_slice(cs);
        cs_obj.extend_from_slice(b"\nendstream");

        let mut im1 = format!(
            "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /BitsPerComponent 8 /ColorSpace [/Indexed /DeviceRGB 1 <FF00000000FF>] /SMask 7 0 R /Length {} >>\nstream\n",
            img_data.len()
        )
        .into_bytes();
        im1.extend_from_slice(&img_data);
        im1.extend_from_slice(b"\nendstream");

        let mut smask = format!(
            "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /BitsPerComponent 8 /ColorSpace /DeviceGray /Length {} >>\nstream\n",
            smask_data.len()
        )
        .into_bytes();
        smask.extend_from_slice(&smask_data);
        smask.extend_from_slice(b"\nendstream");

        let mut im2 = format!(
            "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /Filter /JPXDecode /Length {} >>\nstream\n",
            jpx_data.len()
        )
        .into_bytes();
        im2.extend_from_slice(&jpx_data);
        im2.extend_from_slice(b"\nendstream");

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /XObject << /Im1 5 0 R /Im2 6 0 R >> >> /Contents 4 0 R >>".to_vec(),
            cs_obj,
            im1,
            im2,
            smask,
        ];
        let pdf_bytes = build_synthetic_pdf(&objects, "", false);
        let res = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default()).unwrap();
        assert_eq!(res.stats.extracted_images, 2);
        assert_eq!(res.document.doc_info.bin_data.len(), 2);
        assert_eq!(res.document.doc_info.bin_data[0].ext, "png");
        assert!(
            res.document.doc_info.bin_data[0]
                .data
                .starts_with(b"\x89PNG\r\n\x1a\n")
        );
        assert_eq!(res.document.doc_info.bin_data[1].ext, "jp2");
        assert_eq!(res.document.doc_info.bin_data[1].data, jpx_data);
    }

    // ------------------------------------------------------------------------
    // Deep Wave 6A Tests: Merged-Cell Table, Multi-Column, Page Range & AtomicBool
    // ------------------------------------------------------------------------

    #[test]
    fn ruled_table_detects_colspan_rowspan_and_cell_fill() {
        // Draw a 3-row x 3-col table in PDF coordinates (y increases upward, MediaBox 0..595 x 0..842):
        // X edges: 100, 200, 300, 400
        // Y edges (PDF): 700 (top), 670 (row 0/1), 640 (row 1/2), 610 (bottom)
        // Row 0 is merged across all 3 columns (col_span=3) with light-gray fill!
        // Col 0 in Rows 1..=2 is merged vertically (row_span=2) by omitting H line at y=640 from x=100..200!
        let cs = b"\
0.9 0.9 0.9 rg
100 670 300 30 re f
0 0 0 RG 1 w
100 700 m 400 700 l
100 670 m 400 670 l
200 640 m 400 640 l
100 610 m 400 610 l
100 700 m 100 610 l
200 670 m 200 610 l
300 670 m 300 610 l
400 700 m 400 610 l
S
0 0 0 rg
BT /F1 11 Tf 210 680 Td (Merged Title) Tj ET
BT /F1 11 Tf 120 635 Td (Group A) Tj ET
BT /F1 11 Tf 220 650 Td (R1C1) Tj ET
BT /F1 11 Tf 320 650 Td (R1C2) Tj ET
BT /F1 11 Tf 220 620 Td (R2C1) Tj ET
BT /F1 11 Tf 320 620 Td (R2C2) Tj ET";

        let mut cs_obj = format!("<< /Length {} >>\nstream\n", cs.len()).into_bytes();
        cs_obj.extend_from_slice(cs);
        cs_obj.extend_from_slice(b"\nendstream");

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            cs_obj,
        ];
        let pdf_bytes = build_synthetic_pdf(&objects, "", false);
        let res = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default()).unwrap();
        assert_eq!(res.stats.detected_tables, 1);

        let tbl = res.document.sections[0]
            .paragraphs
            .iter()
            .flat_map(Paragraph::tables)
            .next()
            .expect("merged-cell table must be reconstructed");

        assert_eq!(tbl.row_count, 3);
        assert_eq!(tbl.col_count, 3);

        // Row 0: single cell spanning 3 columns with gray fill
        assert_eq!(tbl.rows[0].cells.len(), 1);
        let hdr = &tbl.rows[0].cells[0];
        assert_eq!(hdr.col_span, 3);
        assert_eq!(hdr.row_span, 1);
        assert!(hdr.plain_text().contains("Merged Title"));
        let hdr_bf = res.document.doc_info.border_fill(hdr.border_fill_id);
        assert!(hdr_bf.background_color.is_some());

        // Row 1: cell (1,0) spans 2 rows, plus (1,1) and (1,2)
        let grp = tbl.cell(1, 0).expect("row 1 col 0 anchor");
        assert_eq!(grp.row_span, 2);
        assert_eq!(grp.col_span, 1);
        assert!(grp.plain_text().contains("Group A"));
        assert!(tbl.cell(1, 1).unwrap().plain_text().contains("R1C1"));
        assert!(tbl.cell(1, 2).unwrap().plain_text().contains("R1C2"));

        // Row 2: col 0 is covered by (1,0), so row 2 emits col 1 and col 2
        assert_eq!(tbl.rows[2].cells.len(), 2);
        assert!(tbl.cell(2, 1).unwrap().plain_text().contains("R2C1"));
        assert!(tbl.cell(2, 2).unwrap().plain_text().contains("R2C2"));

        // Must serialize cleanly to HWP5 and HWPX
        assert!(
            !serializer::hwp5::serialize_hwp5(&res.document)
                .unwrap()
                .is_empty()
        );
        assert!(
            !serializer::hwpx::serialize_hwpx(&res.document)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn multi_column_newspaper_layout_reflows_in_reading_order() {
        // Full-width headline + 2 side-by-side columns separated by a 40pt vertical gutter
        let cs = b"\
BT /F1 18 Tf 72 780 Td (Daily Gazette Headline Across Both Columns) Tj ET
BT /F1 10 Tf 72 730 Td (Left column paragraph one line one.) Tj ET
BT /F1 10 Tf 72 714 Td (Left column paragraph one line two.) Tj ET
BT /F1 10 Tf 72 698 Td (Left column paragraph one line three.) Tj ET
BT /F1 10 Tf 320 730 Td (Right column paragraph two line one.) Tj ET
BT /F1 10 Tf 320 714 Td (Right column paragraph two line two.) Tj ET
BT /F1 10 Tf 320 698 Td (Right column paragraph two line three.) Tj ET";

        let mut cs_obj = format!("<< /Length {} >>\nstream\n", cs.len()).into_bytes();
        cs_obj.extend_from_slice(cs);
        cs_obj.extend_from_slice(b"\nendstream");

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            cs_obj,
        ];
        let pdf_bytes = build_synthetic_pdf(&objects, "", false);
        let res = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default()).unwrap();

        assert_eq!(res.document.sections[0].column_def.count, 2);
        let full_text: String = res.document.sections[0]
            .paragraphs
            .iter()
            .map(Paragraph::plain_text)
            .collect::<Vec<_>>()
            .join("\n");

        let pos_head = full_text.find("Daily Gazette").expect("headline present");
        let pos_l1 = full_text
            .find("Left column paragraph one line one")
            .expect("L1");
        let pos_l3 = full_text
            .find("Left column paragraph one line three")
            .expect("L3");
        let pos_r1 = full_text
            .find("Right column paragraph two line one")
            .expect("R1");
        let pos_r3 = full_text
            .find("Right column paragraph two line three")
            .expect("R3");

        assert!(pos_head < pos_l1, "headline before left col:\n{full_text}");
        assert!(pos_l1 < pos_l3, "left col top-down:\n{full_text}");
        assert!(
            pos_l3 < pos_r1,
            "entire left col before right col:\n{full_text}"
        );
        assert!(pos_r1 < pos_r3, "right col top-down:\n{full_text}");
    }

    #[test]
    fn page_range_selection_and_atomic_bool_cancellation() {
        let mut objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 5 0 R 7 0 R 9 0 R] /Count 4 >>".to_vec(),
        ];
        for p in 1..=4 {
            let content_id = 2 + p * 2;
            objects.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 11 0 R >> >> /Contents {content_id} 0 R >>"
                )
                .into_bytes(),
            );
            let stream = format!("BT /F1 11 Tf 72 720 Td (MarkerPage{p}) Tj ET");
            objects.push(
                format!(
                    "<< /Length {} >>\nstream\n{stream}\nendstream",
                    stream.len()
                )
                .into_bytes(),
            );
        }
        objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
        let pdf_bytes = build_synthetic_pdf(&objects, "", false);

        // Select 0-based inclusive pages 1..=2 (i.e. Page 2 and Page 3)
        let ranged = import_pdf_bytes_with_options(
            &pdf_bytes,
            &PdfImportOptions::default(),
            Some((1, 2)),
            None,
        )
        .unwrap();
        assert_eq!(ranged.stats.imported_pages, 2);
        let txt: String = ranged.document.sections[0]
            .paragraphs
            .iter()
            .map(Paragraph::plain_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!txt.contains("MarkerPage1"));
        assert!(txt.contains("MarkerPage2"));
        assert!(txt.contains("MarkerPage3"));
        assert!(!txt.contains("MarkerPage4"));

        // Pre-set AtomicBool cancels immediately
        let cancel_flag = AtomicBool::new(true);
        let cancelled = import_pdf_bytes_with_options(
            &pdf_bytes,
            &PdfImportOptions::default(),
            None,
            Some(&cancel_flag),
        )
        .unwrap();
        assert!(cancelled.stats.cancelled);
        assert_eq!(cancelled.stats.imported_pages, 0);
    }

    #[test]
    fn real_sample_pdfs_import_and_serialize_cleanly() {
        let Some(samples_root) = std::env::var_os("HWP2X_SAMPLES_DIR")
            .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
            .map(PathBuf::from)
        else {
            return;
        };
        let sample_dir = samples_root.join("hml");
        if !sample_dir.exists() {
            return;
        }
        let samples = [
            "aligns-hancom-viewer-macos.pdf",
            "formatting-table-hancom-viewer-macos.pdf",
            "exambank_math_equations_min-2024.pdf",
        ];
        for name in samples {
            let path = sample_dir.join(name);
            if !path.exists() {
                continue;
            }
            let bytes = std::fs::read(&path).expect("read sample pdf");
            let editable = import_pdf_bytes(&bytes, &PdfImportOptions::default())
                .unwrap_or_else(|e| panic!("Editable import failed for {name}: {e}"));
            assert!(
                editable.stats.imported_pages >= 1,
                "{name}: expected >= 1 imported page"
            );
            let fidelity = import_pdf_bytes(
                &bytes,
                &PdfImportOptions {
                    profile: ImportProfile::Fidelity,
                    ..PdfImportOptions::default()
                },
            )
            .unwrap_or_else(|e| panic!("Fidelity import failed for {name}: {e}"));
            assert_eq!(fidelity.stats.imported_pages, editable.stats.imported_pages);

            // Round-trip serialization to HWP5 and HWPX must succeed cleanly
            assert!(
                !serializer::hwp5::serialize_hwp5(&editable.document)
                    .unwrap_or_else(|e| panic!("HWP5 serialize failed for {name}: {e}"))
                    .is_empty()
            );
            assert!(
                !serializer::hwpx::serialize_hwpx(&editable.document)
                    .unwrap_or_else(|e| panic!("HWPX serialize failed for {name}: {e}"))
                    .is_empty()
            );
        }
    }
}
