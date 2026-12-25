use super::*;
use crate::model::{
    Document, DocumentLossless, HiddenComment, MarkpenMark, MemoEntry, Paragraph, ParagraphExt,
    RichFieldControl, RichFieldKind, RichInlineControl,
};
use crate::paint::text_source::{LogicalPos, TextSourceTable};
use crate::parser::hwpx::parse_hwpx;
use crate::pdf_import::cmap::decode_pdf_text_string;
use crate::pdf_import::crypto::md5;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::pdf_import::{PdfImportOptions, PdfResourceProfile, import_pdf_bytes};
use crate::renderer::pdf_pro::{
    PdfEncryptionOptions, PdfEncryptionRevision, PdfObjectWriter, PdfPermissions, TaggedPdfOptions,
    build_stream_object, encrypt_pdf_bytes, export_tagged_pdf,
};
use crate::serializer::serialize_hwpx;
use crate::units::ColorRef;
use std::collections::BTreeMap;

/// Build a simple valid 1-page uncompressed PDF for annotation / signature / preflight tests.
fn build_minimal_test_pdf() -> Vec<u8> {
    let mut w = PdfObjectWriter::with_capacity(8);
    let catalog_id = w.reserve();
    let pages_id = w.reserve();
    let font_id = w.alloc(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    let stream_data = b"BT /F1 12 Tf 72 750 Td (Hello Advanced PDF Suite) Tj ET\n";
    let content_dict = format!("<< /Length {} >>", stream_data.len());
    let content_id = w.alloc(build_stream_object(&content_dict, stream_data));
    let page_id = w.alloc(
        format!(
            "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 595.28 841.89] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {content_id} 0 R >>"
        )
        .into_bytes(),
    );
    w.set(
        pages_id,
        format!("<< /Type /Pages /Kids [{page_id} 0 R] /Count 1 >>").into_bytes(),
    );
    w.set(
        catalog_id,
        format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes(),
    );
    w.finish("1.7", catalog_id, None, &BTreeMap::new(), true)
}

/// Build a synthetic DER-encoded CMS SignedData-like payload for testing PAdES injection.
fn build_synthetic_cms_der(digest: &[u8; 32]) -> Vec<u8> {
    // Valid ASN.1 DER SEQUENCE tag + length + OID for signedData (1.2.840.113549.1.7.2) + digest payload
    let mut payload = Vec::with_capacity(64);
    payload.extend_from_slice(&[
        0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02,
    ]);
    payload.push(0x04); // OCTET STRING
    payload.push(32);
    payload.extend_from_slice(digest);

    let mut der = Vec::with_capacity(payload.len() + 2);
    der.push(0x30); // SEQUENCE
    der.push(payload.len() as u8);
    der.extend_from_slice(&payload);
    der
}

#[test]
fn annotations_all_six_types_inject_and_parse_roundtrip() {
    let base_pdf = build_minimal_test_pdf();
    let attachment_bytes = b"quarter,revenue\nQ1,120000\nQ2,185000\n".to_vec();

    let mut builder = AnnotationBuilder::new();
    builder
        .add_sticky_note(
            0,
            [520.0, 740.0, 540.0, 760.0],
            "Reviewer",
            "Please verify totals on page 1.",
        )
        .add_text_markup_quads(
            0,
            TextMarkupKind::Highlight,
            vec![[72.0, 762.0, 210.0, 762.0, 72.0, 748.0, 210.0, 748.0]],
            AnnotColor::YELLOW,
            Some("Reviewer"),
            "Key heading",
        )
        .add_text_markup_quads(
            0,
            TextMarkupKind::Underline,
            vec![[72.0, 730.0, 180.0, 730.0, 72.0, 718.0, 180.0, 718.0]],
            AnnotColor::BLUE,
            None,
            "Important clause",
        )
        .add_text_markup_quads(
            0,
            TextMarkupKind::Squiggly,
            vec![[72.0, 700.0, 150.0, 700.0, 72.0, 688.0, 150.0, 688.0]],
            AnnotColor::RED,
            None,
            "Typo check",
        )
        .add_text_markup_quads(
            0,
            TextMarkupKind::StrikeOut,
            vec![[72.0, 670.0, 190.0, 670.0, 72.0, 658.0, 190.0, 658.0]],
            AnnotColor::RED,
            None,
            "Removed paragraph",
        )
        .add_freetext_callout(
            0,
            [300.0, 620.0, 460.0, 660.0],
            vec![(210.0, 650.0), (260.0, 640.0), (300.0, 640.0)],
            "Callout explanation",
            AnnotColor::BLUE,
        )
        .add_ink(
            0,
            vec![
                vec![(100.0, 500.0), (130.0, 520.0), (165.0, 505.0)],
                vec![(100.0, 480.0), (165.0, 480.0)],
            ],
            AnnotColor::RED,
            2.0,
            "Handwritten signature flourish",
        )
        .add_stamp(
            0,
            [360.0, 720.0, 510.0, 765.0],
            StampName::Confidential,
            AnnotColor::RED,
        )
        .add_stamp(
            0,
            [360.0, 665.0, 480.0, 705.0],
            StampName::Draft,
            AnnotColor::ORANGE,
        )
        .add_stamp(
            0,
            [360.0, 610.0, 490.0, 650.0],
            StampName::Approved,
            AnnotColor::GREEN,
        )
        .add_file_attachment(
            0,
            [72.0, 580.0, 92.0, 600.0],
            "metrics.csv",
            "text/csv",
            attachment_bytes.clone(),
            "Quarterly metrics data",
        );

    let annotated_pdf = builder.inject_into_pdf(&base_pdf).unwrap();
    let parsed = PdfDocument::parse(&annotated_pdf, &PdfResourceProfile::standard()).unwrap();
    let page_ids = collect_page_object_ids(&parsed);
    assert_eq!(page_ids.len(), 1);

    let annots = parsed
        .get_obj(page_ids[0])
        .and_then(PdfObj::as_dict)
        .and_then(|d| d.get("Annots"))
        .and_then(|v| parsed.resolve(v))
        .and_then(PdfObj::as_array)
        .expect("page should have /Annots array");
    assert_eq!(annots.len(), 11);

    let mut subtypes = Vec::new();
    let mut stamp_names = Vec::new();
    let mut found_callout = false;
    let mut found_ink = false;
    let mut found_attachment_payload = None;

    for a_ref in annots {
        let d = parsed.resolve(a_ref).and_then(PdfObj::as_dict).unwrap();
        let st = d.get("Subtype").and_then(PdfObj::as_name).unwrap();
        subtypes.push(st.to_string());
        match st {
            "FreeText" => {
                assert_eq!(
                    d.get("IT").and_then(PdfObj::as_name),
                    Some("FreeTextCallout")
                );
                let cl = d.get("CL").and_then(PdfObj::as_array).unwrap();
                assert_eq!(cl.len(), 6);
                assert!(d.contains_key("AP"));
                found_callout = true;
            }
            "Ink" => {
                let ink_list = d.get("InkList").and_then(PdfObj::as_array).unwrap();
                assert_eq!(ink_list.len(), 2);
                assert!(d.contains_key("AP"));
                found_ink = true;
            }
            "Stamp" => {
                let nm = d.get("Name").and_then(PdfObj::as_name).unwrap().to_string();
                stamp_names.push(nm);
                assert!(d.contains_key("AP"));
            }
            "FileAttachment" => {
                let fs = d
                    .get("FS")
                    .and_then(|v| parsed.resolve(v))
                    .and_then(PdfObj::as_dict)
                    .unwrap();
                let ef_stream = fs
                    .get("EF")
                    .and_then(|v| parsed.resolve(v))
                    .and_then(PdfObj::as_dict)
                    .and_then(|ef| ef.get("F"))
                    .and_then(|v| parsed.resolve(v))
                    .unwrap();
                let decoded = parsed.decode_stream_obj(ef_stream).unwrap();
                found_attachment_payload = Some(decoded);
            }
            _ => {}
        }
    }

    assert!(subtypes.contains(&"Text".to_string()));
    assert!(subtypes.contains(&"Highlight".to_string()));
    assert!(subtypes.contains(&"Underline".to_string()));
    assert!(subtypes.contains(&"Squiggly".to_string()));
    assert!(subtypes.contains(&"StrikeOut".to_string()));
    assert!(found_callout);
    assert!(found_ink);
    assert_eq!(stamp_names, vec!["Confidential", "Draft", "Approved"]);
    assert_eq!(found_attachment_payload, Some(attachment_bytes));
}

#[test]
fn annotations_quadpoints_from_text_source_table_multiline() {
    let mut table = TextSourceTable::new();
    // Two lines in paragraph (0, 0) on page 0 (CSS px at 96 DPI)
    table.insert_run(
        LogicalPos::new(0, 0, 0),
        0,
        96.0,
        100.0,
        200.0,
        20.0,
        116.0,
        "First line ",
    );
    table.insert_run(
        LogicalPos::new(0, 0, 11),
        0,
        96.0,
        128.0,
        180.0,
        20.0,
        144.0,
        "Second line",
    );

    let page_heights = [841.89];
    let mut builder = AnnotationBuilder::new();
    let created = builder.add_text_markup_from_table(
        &table,
        LogicalPos::new(0, 0, 0),
        LogicalPos::new(0, 0, 22),
        &page_heights,
        TextMarkupKind::Highlight,
        AnnotColor::YELLOW,
        Some("QA"),
        "Multi-line highlight",
    );
    assert_eq!(created, 1);

    let annot = &builder.annotations()[0];
    let AnnotationKind::TextMarkup { kind, quad_points } = &annot.kind else {
        panic!("expected TextMarkup");
    };
    assert_eq!(*kind, TextMarkupKind::Highlight);
    assert_eq!(quad_points.len(), 2);

    // Line 1: x=96px -> 72pt, w=200px -> 150pt (x2=222pt); y=100..120px -> 75..90pt from top
    let q0 = quad_points[0];
    assert!((q0[0] - 72.0).abs() < 1e-6); // UL.x
    assert!((q0[2] - 222.0).abs() < 1e-6); // UR.x
    assert!((q0[1] - (841.89 - 75.0)).abs() < 1e-6); // UL.y (top)
    assert!((q0[5] - (841.89 - 90.0)).abs() < 1e-6); // LL.y (bottom)
    assert!(q0[1] > q0[5]); // PDF top > bottom

    // Bounding rect encloses both lines tightly
    assert!((annot.rect[0] - 72.0).abs() < 1e-6);
    assert!((annot.rect[2] - 222.0).abs() < 1e-6);
    assert!((annot.rect[3] - q0[1]).abs() < 1e-6);
    assert!((annot.rect[1] - quad_points[1][5]).abs() < 1e-6);
}

#[test]
fn annotations_extract_hwp_memos_hidden_comments_and_markpen() {
    let mut lossless = DocumentLossless::from_document(Document::sample_demo());
    let mut ext = ParagraphExt::default();
    ext.rich_controls
        .push(RichInlineControl::Memo(Box::new(MemoEntry {
            memo_shape_id: 1,
            author: "김철수".to_string(),
            timestamp: "2026-05-15T09:30:00Z".to_string(),
            number: 1,
            paragraphs: vec![Paragraph::from_text("예산 검토 의견입니다.")],
            raw_data: None,
        })));
    ext.rich_controls
        .push(RichInlineControl::HiddenComment(Box::new(HiddenComment {
            paragraphs: vec![Paragraph::from_text("Internal editor note")],
            raw_data: None,
        })));
    ext.rich_controls
        .push(RichInlineControl::Field(Box::new(RichFieldControl {
            kind: RichFieldKind::Memo,
            name: "FieldReviewer".to_string(),
            memo_paragraphs: vec![Paragraph::from_text("Field memo content")],
            ..RichFieldControl::default()
        })));
    ext.markpen_marks.push(MarkpenMark {
        start: 0,
        end: 10,
        color: ColorRef::rgb(255, 255, 0),
    });
    lossless.paragraph_exts.insert((0, 0), ext);

    let mut table = TextSourceTable::new();
    table.insert_run(
        LogicalPos::new(0, 0, 0),
        0,
        96.0,
        120.0,
        300.0,
        24.0,
        138.0,
        "공공 문서 표준 보고서",
    );

    let mut builder = AnnotationBuilder::new();
    let count = builder.add_from_hwp_lossless(&lossless, Some(&table), &[841.89]);
    assert_eq!(count, 4); // Memo + HiddenComment + Field Memo + Markpen Highlight

    let base_pdf = build_minimal_test_pdf();
    let out_pdf = builder.inject_into_pdf(&base_pdf).unwrap();
    let parsed = PdfDocument::parse(&out_pdf, &PdfResourceProfile::standard()).unwrap();
    let page_ids = collect_page_object_ids(&parsed);
    let annots = parsed
        .get_obj(page_ids[0])
        .and_then(PdfObj::as_dict)
        .and_then(|d| d.get("Annots"))
        .and_then(|v| parsed.resolve(v))
        .and_then(PdfObj::as_array)
        .unwrap();
    assert_eq!(annots.len(), 4);

    let mut saw_korean_memo = false;
    let mut saw_highlight = false;
    for a_ref in annots {
        let d = parsed.resolve(a_ref).and_then(PdfObj::as_dict).unwrap();
        let st = d.get("Subtype").and_then(PdfObj::as_name).unwrap();
        if st == "Text"
            && let Some(author) = d
                .get("T")
                .and_then(PdfObj::as_bytes)
                .map(decode_pdf_text_string)
            && author == "김철수"
        {
            let contents = d
                .get("Contents")
                .and_then(PdfObj::as_bytes)
                .map(decode_pdf_text_string)
                .unwrap_or_default();
            assert_eq!(contents, "예산 검토 의견입니다.");
            assert_eq!(
                d.get("M").and_then(PdfObj::as_bytes),
                Some(b"D:20260515093000Z".as_slice())
            );
            saw_korean_memo = true;
        }
        if st == "Highlight" {
            let qp = d.get("QuadPoints").and_then(PdfObj::as_array).unwrap();
            assert_eq!(qp.len(), 8);
            saw_highlight = true;
        }
    }
    assert!(saw_korean_memo);
    assert!(saw_highlight);
}

#[test]
fn hybrid_pdfa3_exports_and_extracts_original_hwpx_verbatim() {
    let doc = Document::sample_demo();
    let original_hwpx = serialize_hwpx(&doc).unwrap();
    assert!(original_hwpx.starts_with(b"PK\x03\x04"));

    let opts = PdfA3HybridOptions {
        source_filename: Some("report_2026.hwpx".to_string()),
        ..PdfA3HybridOptions::default()
    };
    let hybrid_pdf = export_pdfa3_hybrid(&doc, &original_hwpx, &opts).unwrap();

    // Verify raw PDF/A-3b structural markers
    let pdf_str = String::from_utf8_lossy(&hybrid_pdf);
    assert!(pdf_str.starts_with("%PDF-1.7"));
    assert!(pdf_str.contains("<pdfaid:part>3</pdfaid:part>"));
    assert!(pdf_str.contains("<pdfaid:conformance>B</pdfaid:conformance>"));
    assert!(pdf_str.contains("/AFRelationship /Source"));
    assert!(pdf_str.contains("/Subtype /application#2Fhaansofthwpx"));
    assert!(pdf_str.contains("/EmbeddedFiles"));

    // Extract original HWPX source back from PDF and verify bit-for-bit equality + MD5 checksum
    let extracted = extract_hybrid_source(&hybrid_pdf)
        .unwrap()
        .expect("hybrid PDF must contain /AFRelationship /Source attachment");
    assert_eq!(extracted.filename, "report_2026.hwpx");
    assert_eq!(extracted.mime_type.as_deref(), Some(MIME_HWPX));
    assert_eq!(extracted.relationship.as_deref(), Some("Source"));
    assert_eq!(extracted.size_param, Some(original_hwpx.len()));
    assert_eq!(extracted.checksum_md5, Some(md5(&original_hwpx)));
    assert!(extracted.checksum_verified);
    assert_eq!(extracted.data, original_hwpx);

    // Re-parse the extracted HWPX bytes back into editable Document IR!
    let roundtripped_doc = parse_hwpx(&extracted.data).unwrap();
    assert!(!roundtripped_doc.sections.is_empty());
    let text: String = roundtripped_doc.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("공공 문서 표준 보고서"));
}

#[test]
fn hybrid_pdfa3_autodetects_hwp5_and_hml_and_extra_attachments() {
    let doc = Document::new_blank();

    // 1. HWP 5.0 OLE2 magic bytes
    let mut fake_hwp5 = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    fake_hwp5.extend_from_slice(b"HWP5_PAYLOAD_DATA_123456");
    let opts_hwp5 = PdfA3HybridOptions {
        extra_attachments: vec![HybridAttachment {
            filename: "metadata.json".to_string(),
            mime_type: "application/json".to_string(),
            description: "Structured extraction metadata".to_string(),
            relationship: AfRelationship::Data,
            data: br#"{"engine":"hwp2x","wave":17}"#.to_vec(),
        }],
        ..PdfA3HybridOptions::default()
    };
    let pdf_hwp5 = export_pdfa3_hybrid(&doc, &fake_hwp5, &opts_hwp5).unwrap();
    let files = extract_embedded_files(&pdf_hwp5).unwrap();
    assert_eq!(files.len(), 2);

    let src = files
        .iter()
        .find(|f| f.relationship.as_deref() == Some("Source"))
        .unwrap();
    assert_eq!(src.filename, "document.hwp");
    assert_eq!(src.mime_type.as_deref(), Some(MIME_HWP5));
    assert!(src.checksum_verified);
    assert_eq!(src.data, fake_hwp5);

    let meta = files
        .iter()
        .find(|f| f.relationship.as_deref() == Some("Data"))
        .unwrap();
    assert_eq!(meta.filename, "metadata.json");
    assert_eq!(meta.mime_type.as_deref(), Some("application/json"));
    assert!(meta.checksum_verified);

    // 2. HML XML magic bytes
    let fake_hml = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><HWPML Version=\"2.91\"/>";
    let pdf_hml = export_pdfa3_hybrid(&doc, fake_hml, &PdfA3HybridOptions::default()).unwrap();
    let src_hml = extract_hybrid_source(&pdf_hml).unwrap().unwrap();
    assert_eq!(src_hml.filename, "document.hml");
    assert_eq!(src_hml.mime_type.as_deref(), Some(MIME_HML));
    assert!(src_hml.checksum_verified);
    assert_eq!(src_hml.data, fake_hml);
}

#[test]
fn hybrid_pdfa3_passes_strict_pdfa3b_and_pdfua1_preflight() {
    let doc = Document::sample_demo();
    let hwpx = serialize_hwpx(&doc).unwrap();
    let hybrid_pdf = export_pdfa3_hybrid(&doc, &hwpx, &PdfA3HybridOptions::default()).unwrap();

    let report = preflight_pdf(&hybrid_pdf, PreflightProfile::PdfA3bAndUA1);
    assert!(
        report.compliant,
        "PDF/A-3b + PDF/UA-1 preflight errors: {:?}",
        report.errors()
    );
    assert_eq!(report.error_count(), 0);
    assert!(report.summary.has_binary_header_comment);
    assert!(!report.summary.is_encrypted);
    assert!(report.summary.has_xmp_metadata);
    assert!(report.summary.xmp_uncompressed);
    assert_eq!(report.summary.xmp_pdfa_part, Some(3));
    assert_eq!(report.summary.xmp_pdfa_conformance.as_deref(), Some("B"));
    assert_eq!(report.summary.xmp_pdfua_part, Some(1));
    assert!(report.summary.has_output_intent_pdfa);
    assert!(report.summary.has_struct_tree_root);
    assert!(report.summary.has_mark_info_marked);
    assert_eq!(report.summary.lang.as_deref(), Some("ko-KR"));
    assert!(report.summary.display_doc_title);
    assert!(report.summary.unembedded_fonts.is_empty());
    assert!(report.summary.has_catalog_af);
    assert_eq!(report.summary.embedded_file_count, 1);
}

#[test]
fn pades_signature_prep_byterange_digest_and_cms_injection() {
    let base_pdf = build_minimal_test_pdf();
    let opts = PadesSignatureOptions {
        field_name: "ApprovalSig1".to_string(),
        signer_name: "홍길동 (Chief Archivist)".to_string(),
        reason: "Official Korean public document approval".to_string(),
        location: "Seoul, Republic of Korea".to_string(),
        contents_reserve_bytes: 2048,
        ..PadesSignatureOptions::default()
    };

    let prepared = prepare_pades_signature(&base_pdf, &opts).unwrap();
    assert_eq!(prepared.byte_range[0], 0);
    assert_eq!(
        prepared.byte_range[2] + prepared.byte_range[3],
        prepared.pdf_bytes.len()
    );
    assert_eq!(prepared.contents_hex_len, 4096);
    assert_eq!(prepared.sha256_hex.len(), 64);

    // 1. Verify prepared PDF BEFORE CMS injection
    let pre_check = verify_byterange_integrity(&prepared.pdf_bytes).unwrap();
    assert!(pre_check.valid, "issues: {:?}", pre_check.issues);
    assert!(pre_check.covers_whole_document);
    assert!(!pre_check.signature_present);
    assert_eq!(pre_check.contents_byte_len, 2048);
    assert_eq!(pre_check.non_zero_cms_len, 0);
    assert_eq!(pre_check.filter.as_deref(), Some("Adobe.PPKLite"));
    assert_eq!(pre_check.sub_filter.as_deref(), Some("ETSI.CAdES.detached"));
    assert_eq!(pre_check.sha256_digest, prepared.sha256_digest);
    assert_eq!(
        pre_check.signer_name.as_deref(),
        Some("홍길동 (Chief Archivist)")
    );

    // 2. Inject synthetic CMS DER signature and verify SHA-256 digest is invariant!
    let cms_der = build_synthetic_cms_der(&prepared.sha256_digest);
    let signed_pdf = inject_cms_signature(&prepared.pdf_bytes, &cms_der).unwrap();
    assert_eq!(signed_pdf.len(), prepared.pdf_bytes.len());

    let post_check = verify_byterange_integrity(&signed_pdf).unwrap();
    assert!(post_check.valid, "issues: {:?}", post_check.issues);
    assert!(post_check.covers_whole_document);
    assert!(post_check.signature_present);
    assert_eq!(post_check.non_zero_cms_len, cms_der.len());
    assert_eq!(post_check.sha256_digest, prepared.sha256_digest);
    assert_eq!(post_check.sha256_hex, prepared.sha256_hex);
}

#[test]
fn pades_signature_detects_tampering_trailing_bytes_and_oversized_cms() {
    let base_pdf = build_minimal_test_pdf();
    let opts = PadesSignatureOptions {
        contents_reserve_bytes: 256,
        ..PadesSignatureOptions::default()
    };
    let prepared = prepare_pades_signature(&base_pdf, &opts).unwrap();
    let cms_der = build_synthetic_cms_der(&prepared.sha256_digest);
    let signed_pdf = inject_cms_signature(&prepared.pdf_bytes, &cms_der).unwrap();

    // 1. Oversized CMS payload must be rejected cleanly
    let oversized = vec![0xAB; 300];
    assert!(inject_cms_signature(&prepared.pdf_bytes, &oversized).is_err());

    // 2. Empty CMS payload must be rejected
    assert!(inject_cms_signature(&prepared.pdf_bytes, &[]).is_err());

    // 3. Tampering with a single byte inside the signed range changes the SHA-256 digest!
    let mut tampered = signed_pdf.clone();
    let needle = b"Hello Advanced PDF Suite";
    let pos = tampered
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap();
    tampered[pos] = b'X';
    let tampered_check = verify_byterange_integrity(&tampered).unwrap();
    assert_ne!(tampered_check.sha256_digest, prepared.sha256_digest);

    // 4. Appending unsigned trailing bytes invalidates full-document coverage
    let mut appended = signed_pdf;
    appended.extend_from_slice(b"% unsigned trailing garbage\n");
    let appended_check = verify_byterange_integrity(&appended).unwrap();
    assert!(!appended_check.covers_whole_document);
    assert!(!appended_check.valid);
}

#[test]
fn pades_signature_visible_widget_and_docmdp_certification() {
    let base_pdf = build_minimal_test_pdf();
    let opts = PadesSignatureOptions {
        field_name: "CertSig".to_string(),
        signer_name: "Certification Authority".to_string(),
        reason: "Certified archival document".to_string(),
        rect: [36.0, 36.0, 236.0, 86.0],
        certify_mdp: Some(MdpPermission::FormFillAndSign),
        contents_reserve_bytes: 512,
        ..PadesSignatureOptions::default()
    };
    let prepared = prepare_pades_signature(&base_pdf, &opts).unwrap();
    let parsed = PdfDocument::parse(&prepared.pdf_bytes, &PdfResourceProfile::standard()).unwrap();

    let widget = parsed
        .get_obj(prepared.widget_obj_id)
        .and_then(PdfObj::as_dict)
        .unwrap();
    assert_eq!(widget.get("FT").and_then(PdfObj::as_name), Some("Sig"));
    assert!(widget.contains_key("AP"));

    let sig = parsed
        .get_obj(prepared.sig_obj_id)
        .and_then(PdfObj::as_dict)
        .unwrap();
    assert!(sig.contains_key("Reference"));

    let catalog = parsed
        .trailer
        .get("Root")
        .and_then(|r| parsed.resolve(r))
        .and_then(PdfObj::as_dict)
        .unwrap();
    let acroform = catalog
        .get("AcroForm")
        .and_then(|v| parsed.resolve(v))
        .and_then(PdfObj::as_dict)
        .unwrap();
    assert_eq!(acroform.get("SigFlags").and_then(PdfObj::as_i64), Some(3));
    assert!(catalog.contains_key("Perms"));
}

#[test]
fn object_streams_compress_tagged_pdf_and_roundtrip_via_pdf_import() {
    let doc = Document::sample_demo();
    let tagged_pdf = export_tagged_pdf(
        &doc,
        &TaggedPdfOptions {
            compress_streams: false,
            ..TaggedPdfOptions::default()
        },
    )
    .unwrap();

    let compressed =
        compress_pdf_with_object_streams(&tagged_pdf, &ObjectStreamOptions::default()).unwrap();

    assert!(compressed.stats.objstm_count >= 1);
    assert!(compressed.stats.packed_objects >= 10);
    assert!(
        compressed.stats.size_reduction_ratio >= 0.25,
        "expected >=25% size reduction, got {:.1}% ({} -> {} bytes)",
        compressed.stats.size_reduction_ratio * 100.0,
        compressed.stats.original_bytes,
        compressed.stats.compressed_bytes
    );

    let raw_str = String::from_utf8_lossy(&compressed.pdf_bytes);
    assert!(raw_str.starts_with("%PDF-1.5"));
    assert!(raw_str.contains("/Type /ObjStm"));
    assert!(raw_str.contains("/Type /XRef"));
    assert!(!raw_str.contains("\nxref\n"));

    // Round-trip verify through our own `crate::pdf_import::parser::PdfDocument`!
    let orig_parsed = PdfDocument::parse(&tagged_pdf, &PdfResourceProfile::standard()).unwrap();
    let comp_parsed =
        PdfDocument::parse(&compressed.pdf_bytes, &PdfResourceProfile::standard()).unwrap();
    assert_eq!(
        comp_parsed.total_page_count(),
        orig_parsed.total_page_count()
    );

    // Every original non-structural object must be unpacked at its original object ID
    for (&id, orig_obj) in &orig_parsed.objects {
        if !matches!(orig_obj, PdfObj::Stream { .. }) {
            assert!(
                comp_parsed.get_obj(id).is_some(),
                "packed object {id} missing after /ObjStm round-trip"
            );
        }
    }

    // Full PDF import pipeline must also succeed cleanly
    let imported = import_pdf_bytes(&compressed.pdf_bytes, &PdfImportOptions::default()).unwrap();
    assert_eq!(
        imported.stats.imported_pages,
        orig_parsed.total_page_count()
    );
}

#[test]
fn object_streams_preserve_uncompressed_xmp_metadata() {
    let doc = Document::sample_demo();
    let tagged_pdf = export_tagged_pdf(&doc, &TaggedPdfOptions::default()).unwrap();
    let compressed =
        compress_pdf_with_object_streams(&tagged_pdf, &ObjectStreamOptions::default()).unwrap();

    let parsed =
        PdfDocument::parse(&compressed.pdf_bytes, &PdfResourceProfile::standard()).unwrap();
    let catalog = parsed
        .trailer
        .get("Root")
        .and_then(|r| parsed.resolve(r))
        .and_then(PdfObj::as_dict)
        .unwrap();
    let meta = catalog
        .get("Metadata")
        .and_then(|v| parsed.resolve(v))
        .unwrap();
    let PdfObj::Stream { dict, data } = meta else {
        panic!("expected /Metadata stream");
    };
    assert!(
        !dict.contains_key("Filter"),
        "XMP /Metadata stream must remain uncompressed for PDF/A compliance"
    );
    assert!(String::from_utf8_lossy(data).contains("<?xpacket"));
}

#[test]
fn object_streams_direct_writer_multiple_buckets_roundtrip() {
    let mut writer = Pdf15ObjectStreamWriter::new();
    let catalog_id = writer.reserve();
    let pages_id = writer.reserve();
    let page_id = writer.reserve();

    let mut content_dict = BTreeMap::new();
    content_dict.insert("Length".to_string(), PdfObj::Int(0));
    let content_id = writer.alloc_obj(PdfObj::Stream {
        dict: content_dict,
        data: b"BT ET".to_vec(),
    });

    // Allocate 12 extra non-stream dictionary objects so objects_per_stream=4 creates multiple buckets
    let mut extra_ids = Vec::new();
    for i in 0..12 {
        let mut d = BTreeMap::new();
        d.insert("Type".to_string(), PdfObj::Name("CustomNote".to_string()));
        d.insert("Index".to_string(), PdfObj::Int(i));
        d.insert(
            "Label".to_string(),
            PdfObj::String(format!("BucketItem-{i:02}").into_bytes()),
        );
        extra_ids.push(writer.alloc_obj(PdfObj::Dict(d)));
    }

    let mut page_dict = BTreeMap::new();
    page_dict.insert("Type".to_string(), PdfObj::Name("Page".to_string()));
    page_dict.insert("Parent".to_string(), PdfObj::Ref(pages_id, 0));
    page_dict.insert(
        "MediaBox".to_string(),
        PdfObj::Array(vec![
            PdfObj::Int(0),
            PdfObj::Int(0),
            PdfObj::Int(612),
            PdfObj::Int(792),
        ]),
    );
    page_dict.insert("Contents".to_string(), PdfObj::Ref(content_id, 0));
    writer.set_obj(page_id, PdfObj::Dict(page_dict));

    let mut pages_dict = BTreeMap::new();
    pages_dict.insert("Type".to_string(), PdfObj::Name("Pages".to_string()));
    pages_dict.insert(
        "Kids".to_string(),
        PdfObj::Array(vec![PdfObj::Ref(page_id, 0)]),
    );
    pages_dict.insert("Count".to_string(), PdfObj::Int(1));
    writer.set_obj(pages_id, PdfObj::Dict(pages_dict));

    let mut cat_dict = BTreeMap::new();
    cat_dict.insert("Type".to_string(), PdfObj::Name("Catalog".to_string()));
    cat_dict.insert("Pages".to_string(), PdfObj::Ref(pages_id, 0));
    writer.set_obj(catalog_id, PdfObj::Dict(cat_dict));

    let opts = ObjectStreamOptions {
        objects_per_stream: 4,
        ..ObjectStreamOptions::default()
    };
    let out = writer.finish(catalog_id, None, None, None, &opts).unwrap();
    assert_eq!(out.stats.packed_objects, 15); // catalog + pages + page + 12 extra dicts
    assert_eq!(out.stats.objstm_count, 4); // ceil(15 / 4) = 4 buckets

    let parsed = PdfDocument::parse(&out.pdf_bytes, &PdfResourceProfile::standard()).unwrap();
    assert_eq!(parsed.total_page_count(), 1);
    for (i, &id) in extra_ids.iter().enumerate() {
        let d = parsed.get_obj(id).and_then(PdfObj::as_dict).unwrap();
        assert_eq!(d.get("Index").and_then(PdfObj::as_i64), Some(i as i64));
        assert_eq!(
            d.get("Label").and_then(PdfObj::as_bytes),
            Some(format!("BucketItem-{i:02}").as_bytes())
        );
    }
}

#[test]
fn preflight_detects_missing_binary_comment_xmp_output_intent_std14_and_pdfua() {
    // Hand-craft a minimal PDF WITHOUT binary comment, XMP, OutputIntents, StructTreeRoot, MarkInfo, Lang,
    // and WITH unembedded Standard-14 /Helvetica font!
    let mut bare_pdf = Vec::new();
    bare_pdf.extend_from_slice(b"%PDF-1.4\n");
    let off1 = bare_pdf.len();
    bare_pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let off2 = bare_pdf.len();
    bare_pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    let off3 = bare_pdf.len();
    bare_pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> >>\nendobj\n",
    );
    let off4 = bare_pdf.len();
    bare_pdf.extend_from_slice(
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );
    let xref_pos = bare_pdf.len();
    bare_pdf.extend_from_slice(
        format!(
            "xref\n0 5\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \n{off4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
        )
        .as_bytes(),
    );

    let report = preflight_pdf(&bare_pdf, PreflightProfile::PdfA1bAndUA1);
    assert!(!report.compliant);
    assert!(!report.summary.has_binary_header_comment);
    assert!(report.has_rule("PDFA-HEADER-BINARY"));
    assert!(report.has_rule("PDFA-TRAILER-ID"));
    assert!(report.has_rule("PDFA-XMP-MISSING"));
    assert!(report.has_rule("PDFA-OUTPUT-INTENT"));
    assert!(report.has_rule("PDFA-STD14-UNEMBEDDED"));
    assert!(report.has_rule("PDFUA-STRUCT-TREE"));
    assert!(report.has_rule("PDFUA-MARK-INFO"));
    assert!(report.has_rule("PDFUA-LANG"));
    assert!(report.has_rule("PDFUA-DISPLAY-DOC-TITLE"));
    assert_eq!(report.summary.unembedded_fonts, vec!["Helvetica"]);
}

#[test]
fn preflight_prohibits_encryption_in_pdfa1b_and_pdfa3b() {
    let doc = Document::sample_demo();
    let hwpx = serialize_hwpx(&doc).unwrap();
    let hybrid_pdf = export_pdfa3_hybrid(&doc, &hwpx, &PdfA3HybridOptions::default()).unwrap();

    // Test both empty-password (openable) and user-password-protected encrypted PDFs!
    let enc_open = encrypt_pdf_bytes(
        &hybrid_pdf,
        &PdfEncryptionOptions {
            revision: PdfEncryptionRevision::R4Aes128,
            user_password: String::new(),
            owner_password: "owner-secret".to_string(),
            permissions: PdfPermissions::print_and_accessibility_only(),
            encrypt_metadata: true,
        },
    )
    .unwrap();
    let rep_open = preflight_pdf(&enc_open, PreflightProfile::PdfA3b);
    assert!(!rep_open.compliant);
    assert!(rep_open.summary.is_encrypted);
    assert!(rep_open.has_rule("PDFA-ENCRYPT-FORBIDDEN"));

    let enc_locked = encrypt_pdf_bytes(
        &hybrid_pdf,
        &PdfEncryptionOptions {
            revision: PdfEncryptionRevision::R6Aes256,
            user_password: "secret-open-pw".to_string(),
            owner_password: "secret-owner-pw".to_string(),
            permissions: PdfPermissions::read_only(),
            encrypt_metadata: true,
        },
    )
    .unwrap();
    let rep_locked = preflight_pdf(&enc_locked, PreflightProfile::PdfA1b);
    assert!(!rep_locked.compliant);
    assert!(rep_locked.summary.is_encrypted);
    assert!(rep_locked.has_rule("PDFA-ENCRYPT-FORBIDDEN"));
}

#[test]
fn preflight_pdfa1b_forbids_embedded_files_while_pdfa3b_permits_them() {
    let doc = Document::sample_demo();
    let hwpx = serialize_hwpx(&doc).unwrap();
    let hybrid_pdf = export_pdfa3_hybrid(&doc, &hwpx, &PdfA3HybridOptions::default()).unwrap();

    let rep_a3 = preflight_pdf(&hybrid_pdf, PreflightProfile::PdfA3b);
    assert!(rep_a3.compliant, "errors: {:?}", rep_a3.errors());

    let rep_a1 = preflight_pdf(&hybrid_pdf, PreflightProfile::PdfA1b);
    assert!(!rep_a1.compliant);
    assert!(rep_a1.has_rule("PDFA-XMP-PART"));
    assert!(rep_a1.has_rule("PDFA1-EMBEDDED-FILES-FORBIDDEN"));
}

#[test]
fn determinism_across_all_advanced_exporters() {
    let doc = Document::sample_demo();
    let hwpx = serialize_hwpx(&doc).unwrap();

    // 1. PDF/A-3b hybrid exporter determinism
    let h1 = export_pdfa3_hybrid(&doc, &hwpx, &PdfA3HybridOptions::default()).unwrap();
    let h2 = export_pdfa3_hybrid(&doc, &hwpx, &PdfA3HybridOptions::default()).unwrap();
    assert_eq!(h1, h2);

    // 2. Annotation injection determinism
    let mut builder = AnnotationBuilder::new();
    builder
        .add_sticky_note(0, [500.0, 700.0, 520.0, 720.0], "QA", "Deterministic note")
        .add_stamp(
            0,
            [380.0, 700.0, 490.0, 740.0],
            StampName::Approved,
            AnnotColor::GREEN,
        );
    let a1 = builder.inject_into_pdf(&h1).unwrap();
    let a2 = builder.inject_into_pdf(&h1).unwrap();
    assert_eq!(a1, a2);

    // 3. PAdES preparation & CMS injection determinism
    let p1 = prepare_pades_signature(&h1, &PadesSignatureOptions::default()).unwrap();
    let p2 = prepare_pades_signature(&h1, &PadesSignatureOptions::default()).unwrap();
    assert_eq!(p1.pdf_bytes, p2.pdf_bytes);
    assert_eq!(p1.sha256_digest, p2.sha256_digest);
    let cms = build_synthetic_cms_der(&p1.sha256_digest);
    assert_eq!(
        inject_cms_signature(&p1.pdf_bytes, &cms).unwrap(),
        inject_cms_signature(&p2.pdf_bytes, &cms).unwrap()
    );

    // 4. PDF 1.5 /ObjStm + /XRef stream compression determinism
    let c1 = compress_pdf_with_object_streams(&h1, &ObjectStreamOptions::default()).unwrap();
    let c2 = compress_pdf_with_object_streams(&h1, &ObjectStreamOptions::default()).unwrap();
    assert_eq!(c1.pdf_bytes, c2.pdf_bytes);
}
