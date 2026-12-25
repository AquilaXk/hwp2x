//! Black-box public API stability contracts and fail-closed adversarial input security tests.

use hwp2x::interop::{export_docx, export_odt, export_rtf, parse_docx, parse_odt, parse_rtf};
use hwp2x::paint::validate_paint_document;
use hwp2x::prelude::*;
use std::error::Error as _;
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn assert_send_sync_static<T: Send + Sync + 'static>() {}

fn build_zip(entries: &[(&str, &[u8])], method: CompressionMethod) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default().compression_method(method);
        for (name, data) in entries {
            zw.start_file(*name, opts).expect("start_file");
            zw.write_all(data).expect("write_all");
        }
        zw.finish().expect("finish zip");
    }
    buf.into_inner()
}

// ===========================================================================
// 1. Public API Stability Contracts
// ===========================================================================

#[test]
fn public_types_are_send_sync_static() {
    assert_send_sync_static::<Hwp2xError>();
    assert_send_sync_static::<DiagnosticContext>();
    assert_send_sync_static::<Document>();
    assert_send_sync_static::<hwp2x::DocumentLossless>();
    assert_send_sync_static::<ParseLimits>();
    assert_send_sync_static::<HwpUnit>();
    assert_send_sync_static::<ColorRef>();
    assert_send_sync_static::<Margins>();
    assert_send_sync_static::<hwp2x::RectPx>();
    assert_send_sync_static::<ValidationProfile>();
    assert_send_sync_static::<ValidationReport>();
    assert_send_sync_static::<PdfImportOptions>();
    assert_send_sync_static::<PdfResourceProfile>();
    assert_send_sync_static::<SaveOptions>();
    assert_send_sync_static::<RenderOptions>();
    assert_send_sync_static::<SerializeOptions>();
}

#[test]
fn display_impls_and_error_ergonomics() {
    assert_eq!(HwpUnit::from_pt(12.0).to_string(), "12.00pt");
    assert_eq!(ColorRef::rgb(0x1D, 0x4E, 0xD8).to_string(), "#1D4ED8");
    assert_eq!(DocumentFormat::Hwp5.to_string(), "hwp5");
    assert_eq!(DocumentFormat::Hwpx.to_string(), "hwpx");
    assert_eq!(DocumentFormat::Hwp3.to_string(), "hwp3");
    assert_eq!(DocumentFormat::Hml.to_string(), "hml");
    assert_eq!(DocumentFormat::Synthetic.to_string(), "synthetic");
    assert_eq!(DocumentVersion::default().to_string(), "5.1.0.1");

    let limit_err = Hwp2xError::LimitExceeded("too many entries".into())
        .with_context(DiagnosticContext::new().with_file("bomb.hwpx"));
    assert!(limit_err.is_limit_exceeded());
    assert!(!limit_err.is_io());
    assert!(!limit_err.is_password_required());
    assert_eq!(limit_err.exit_code(), 4);
    assert!(limit_err.source().is_some());
    assert!(limit_err.format_diagnostic().contains("bomb.hwpx"));

    let diag = HwpDiagnostic::from(&limit_err);
    assert_eq!(diag.code, DiagnosticCode::ResourceLimitExceeded);

    let pw_err = Hwp2xError::Unsupported("PasswordRequired: encrypted".into());
    assert!(pw_err.is_unsupported());
    assert!(pw_err.is_password_required());
    assert_eq!(pw_err.exit_code(), 3);

    let io_err = Hwp2xError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "missing.hwp",
    ));
    assert!(io_err.is_io());
    assert_eq!(io_err.exit_code(), 1);
}

#[test]
fn fluent_option_builders_and_non_exhaustive_enums() {
    let save_opts = SaveOptions::new()
        .with_format(SaveFormat::Hwpx)
        .with_allow_lossy(false)
        .with_html_fixed(true)
        .with_dpi(300.0);
    assert_eq!(save_opts.format, Some(SaveFormat::Hwpx));
    assert!(!save_opts.allow_lossy);
    assert!(save_opts.html_fixed);
    assert_eq!(save_opts.dpi, 300.0);

    let render_opts = RenderOptions::new()
        .with_profile(RenderProfile::Screen)
        .with_dpi(96.0);
    assert_eq!(render_opts.profile, RenderProfile::Screen);
    assert_eq!(render_opts.dpi, 96.0);

    let ser_opts = SerializeOptions::for_format(SerializeFormat::Hml).with_allow_lossy(true);
    assert_eq!(ser_opts.format, SerializeFormat::Hml);
    assert!(ser_opts.allow_lossy);

    let val_prof = ValidationProfile::default_structural()
        .with_gov_rules(true)
        .with_accessibility(true)
        .with_disallow_unfilled_fields(true);
    assert!(val_prof.check_gov_rules);
    assert!(val_prof.check_accessibility);
    assert!(val_prof.disallow_unfilled_fields);

    let pdf_res = PdfResourceProfile::constrained()
        .with_max_pages(8)
        .with_max_stream_bytes(1024 * 1024)
        .with_max_objects(2048);
    let pdf_opts = PdfImportOptions::new()
        .with_profile(ImportProfile::Fidelity)
        .with_password("secret")
        .with_resources(pdf_res.clone());
    assert_eq!(pdf_opts.profile, ImportProfile::Fidelity);
    assert_eq!(pdf_opts.password.as_deref(), Some("secret"));
    assert_eq!(pdf_opts.resources, pdf_res);

    // Confirm wildcard matches compile cleanly for #[non_exhaustive] enums.
    let fmt_label = match DocumentFormat::Hwpx {
        DocumentFormat::Hwpx => "hwpx",
        _ => "other",
    };
    assert_eq!(fmt_label, "hwpx");
    let sev_label = match Severity::Error {
        Severity::Error => "err",
        _ => "other",
    };
    assert_eq!(sev_label, "err");
}

#[test]
fn prelude_facade_roundtrip_and_render_smoke() {
    let mut doc = HwpDoc::builder()
        .title("API Contract Smoke")
        .heading(1, "Introduction")
        .paragraph("Hello {{target}}!")
        .build();
    let ctx = TemplateContext::new().set("target", "crates.io");
    doc.render_template(&ctx).expect("render_template");
    assert!(doc.plain_text().contains("Hello crates.io!"));

    let hwpx = doc.to_hwpx().expect("to_hwpx");
    let hwp5 = doc.to_hwp5().expect("to_hwp5");
    assert_eq!(detect_format(&hwpx), Some(DocumentFormat::Hwpx));
    assert_eq!(detect_format(&hwp5), Some(DocumentFormat::Hwp5));

    let parsed_hwpx = parse_bytes(&hwpx).expect("parse hwpx");
    let parsed_hwp5 = parse_bytes(&hwp5).expect("parse hwp5");
    assert!(validate_document(&parsed_hwpx, &ValidationProfile::default_structural()).valid);
    assert!(validate_document(&parsed_hwp5, &ValidationProfile::default_structural()).valid);

    let svg = doc.render_svg(0).expect("page 0 svg");
    assert!(svg.contains("<svg"));
    let pdf = doc.pdf_bytes().expect("pdf bytes");
    assert!(pdf.starts_with(b"%PDF-"));
}

#[test]
fn parse_bytes_with_password_forwards_password_to_hwp3() {
    // Minimal synthetic HWP 3.00 header with encryption_mode != 0 at DocInfo offset +96.
    const HWP3_MAGIC: &[u8; 30] = b"HWP Document File V3.00 \x1A\x01\x02\x03\x04\x05";
    let mut raw = Vec::new();
    raw.extend_from_slice(HWP3_MAGIC);
    let mut doc_info = [0u8; 128];
    doc_info[96] = 1; // non-zero encryption flag
    raw.extend_from_slice(&doc_info);

    let err_no_pw = parse_bytes_with_password(&raw, None).unwrap_err();
    assert!(err_no_pw.is_password_required());

    let err_with_pw = parse_bytes_with_password(&raw, Some("hunter2")).unwrap_err();
    assert!(err_with_pw.is_unsupported());
    assert!(
        err_with_pw.to_string().contains("WrongPassword")
            || err_with_pw.to_string().contains("not supported"),
        "expected HWP3 password path to be reached, got: {err_with_pw}"
    );
}

#[test]
fn reduced_public_facade_end_to_end_contract() {
    // Exercises root facade, prelude, model, paint, interop, render, validate, and PDF import
    // strictly from outside the crate with zero internal module imports.
    let core = DocumentBuilder::new()
        .title("Reduced API Contract")
        .heading(1, "Overview")
        .paragraph("Pure-Rust public facade smoke test.")
        .table_from_rows(["Metric", "Value"], [["Status", "OK"]])
        .build_core();

    let hits = core.query().in_table().contains("OK").execute();
    assert_eq!(hits.hits.len(), 1);

    let doc = core.document().clone();
    let paint_doc = hwp2x::layout_document_to_paint_document(&doc, RenderProfile::Print);
    assert!(validate_paint_document(&paint_doc).is_valid());

    let svgs = hwp2x::render_paint_document_to_svg(&paint_doc);
    assert_eq!(svgs.len(), 1);
    assert!(svgs[0].contains("<svg"));

    let pngs = hwp2x::render_paint_document_to_pngs(&paint_doc, 72.0).expect("render pngs");
    assert_eq!(pngs.len(), 1);
    assert!(pngs[0].starts_with(b"\x89PNG\r\n\x1a\n"));

    let pdf_bytes = hwp2x::render_paint_document_to_pdf(&paint_doc, &PdfRenderOptions::default())
        .expect("render pdf");
    assert!(pdf_bytes.starts_with(b"%PDF-"));

    let imported = hwp2x::import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default())
        .expect("import rendered pdf");
    assert_eq!(imported.stats.imported_pages, 1);

    let fixed_html = hwp2x::render_document_to_fixed_html(&doc, &FixedHtmlOptions::default());
    assert!(fixed_html.contains("<html"));
    let semantic_html =
        hwp2x::render_document_to_semantic_html(&doc, &SemanticHtmlOptions::default())
            .expect("semantic html");
    assert!(semantic_html.contains("Reduced API Contract"));

    let docx = export_docx(&doc).expect("export docx");
    assert_eq!(parse_docx(&docx).expect("parse docx").sections.len(), 1);
    let odt = export_odt(&doc).expect("export odt");
    assert_eq!(parse_odt(&odt).expect("parse odt").sections.len(), 1);
    let rtf = export_rtf(&doc).expect("export rtf");
    assert_eq!(parse_rtf(&rtf).expect("parse rtf").sections.len(), 1);
}

// ===========================================================================
// 2. Fail-Closed Adversarial Input & Resource Limit Tests
// ===========================================================================

#[test]
fn parse_bytes_and_file_enforce_max_input_bytes() {
    let doc = Document::new_blank();
    let hwpx = serialize_document(&doc, &SerializeOptions::for_format(SerializeFormat::Hwpx))
        .expect("serialize hwpx");
    let tight = ParseLimits::standard().with_max_input_bytes(hwpx.len() / 2);

    let err = parse_bytes_with_limits(&hwpx, None, &tight).unwrap_err();
    assert!(err.is_limit_exceeded());
    assert_eq!(err.exit_code(), 4);

    let dir = tempfile::tempdir().expect("tempdir");
    let file_path = dir.path().join("oversized.hwpx");
    std::fs::write(&file_path, &hwpx).expect("write file");
    let file_err = parse_file_with_limits(&file_path, None, &tight).unwrap_err();
    assert!(file_err.is_limit_exceeded());
    assert_eq!(file_err.exit_code(), 4);

    // Exact file size succeeds while 1 byte below fails closed via bounded streaming read.
    let exact = ParseLimits::standard().with_max_input_bytes(hwpx.len());
    assert!(parse_file_with_limits(&file_path, None, &exact).is_ok());
    let one_under = ParseLimits::standard().with_max_input_bytes(hwpx.len() - 1);
    assert!(
        parse_file_with_limits(&file_path, None, &one_under)
            .unwrap_err()
            .is_limit_exceeded()
    );
}

#[test]
fn hwpx_rejects_single_entry_zip_bomb_and_oversized_manifest() {
    let big_payload = vec![b'A'; 128 * 1024]; // 128 KiB compresses to ~200 bytes
    let zip_bomb = build_zip(
        &[
            ("Contents/section0.xml", &big_payload),
            ("Contents/header.xml", b"<hh:head/>"),
        ],
        CompressionMethod::Deflated,
    );
    let limits = ParseLimits::standard()
        .with_max_entry_bytes(16 * 1024)
        .with_max_total_uncompressed_bytes(64 * 1024);

    let err = parse_bytes_with_limits(&zip_bomb, None, &limits).unwrap_err();
    assert!(err.is_limit_exceeded(), "expected LimitExceeded, got {err}");
    assert_eq!(err.exit_code(), 4);

    // Oversized META-INF/manifest.xml must also fail closed instead of reading unboundedly.
    let manifest_bomb = build_zip(
        &[
            ("META-INF/manifest.xml", &big_payload),
            ("Contents/section0.xml", b"<hs:sec/>"),
        ],
        CompressionMethod::Deflated,
    );
    let m_err = parse_bytes_with_limits(&manifest_bomb, None, &limits).unwrap_err();
    assert!(
        m_err.is_limit_exceeded(),
        "expected LimitExceeded for manifest bomb, got {m_err}"
    );
}

#[test]
fn hwpx_rejects_cumulative_size_bomb_and_entry_flood() {
    // Cumulative bomb: 6 entries * 10 KiB = 60 KiB > 32 KiB total, while each < 16 KiB single cap.
    let chunk = vec![b'X'; 10 * 1024];
    let entries: Vec<(String, &[u8])> = (0..6)
        .map(|i| (format!("BinData/bin{i}.bin"), chunk.as_slice()))
        .chain(std::iter::once((
            "Contents/section0.xml".to_string(),
            b"<hs:sec/>".as_slice(),
        )))
        .collect();
    let entry_refs: Vec<(&str, &[u8])> = entries.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    let cumulative_zip = build_zip(&entry_refs, CompressionMethod::Deflated);

    let tight_total = ParseLimits::standard()
        .with_max_entry_bytes(16 * 1024)
        .with_max_total_uncompressed_bytes(32 * 1024);
    let err = parse_bytes_with_limits(&cumulative_zip, None, &tight_total).unwrap_err();
    assert!(
        err.is_limit_exceeded(),
        "expected cumulative LimitExceeded, got {err}"
    );

    // Entry flood: 25 entries > max_entries = 10.
    let flood_entries: Vec<(String, &[u8])> = (0..25)
        .map(|i| (format!("BinData/e{i}.txt"), b"x".as_slice()))
        .collect();
    let flood_refs: Vec<(&str, &[u8])> = flood_entries
        .iter()
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    let flood_zip = build_zip(&flood_refs, CompressionMethod::Stored);
    let tight_entries = ParseLimits::standard().with_max_entries(10);
    let flood_err = parse_bytes_with_limits(&flood_zip, None, &tight_entries).unwrap_err();
    assert!(
        flood_err.is_limit_exceeded(),
        "expected entry flood LimitExceeded, got {flood_err}"
    );
}

#[test]
fn hwp5_enforces_stream_count_entry_size_and_deflate_bomb_limits() {
    let doc = Document::sample_demo();
    let hwp5 = serialize_document(&doc, &SerializeOptions::for_format(SerializeFormat::Hwp5))
        .expect("serialize hwp5");

    // Stream count limit exceeded
    let err_streams =
        parse_bytes_with_limits(&hwp5, None, &ParseLimits::standard().with_max_entries(1))
            .unwrap_err();
    assert!(
        err_streams.is_limit_exceeded(),
        "expected stream count LimitExceeded, got {err_streams}"
    );

    // Cumulative decompressed bytes limit exceeded
    let err_total = parse_bytes_with_limits(
        &hwp5,
        None,
        &ParseLimits::standard().with_max_total_uncompressed_bytes(64),
    )
    .unwrap_err();
    assert!(
        err_total.is_limit_exceeded(),
        "expected cumulative LimitExceeded, got {err_total}"
    );
}

#[test]
fn hml_rejects_xxe_doctype_deep_nesting_and_illegal_xml_chars() {
    let xxe = r#"<?xml version="1.0"?><!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><HWPML><HEAD/><BODY><SECTION><P><TEXT><CHAR>&xxe;</CHAR></TEXT></P></SECTION></BODY></HWPML>"#;
    let err = parse_bytes(xxe.as_bytes()).unwrap_err();
    assert!(err.is_invalid_format());

    // Deep nesting exceeds custom max_xml_depth = 12
    let mut deep = String::from("<HWPML><HEAD/><BODY>");
    for _ in 0..20 {
        deep.push_str("<A>");
    }
    for _ in 0..20 {
        deep.push_str("</A>");
    }
    deep.push_str("</BODY></HWPML>");
    let depth_err = parse_bytes_with_limits(
        deep.as_bytes(),
        None,
        &ParseLimits::standard().with_max_xml_depth(12),
    )
    .unwrap_err();
    assert_eq!(depth_err.exit_code(), 4);

    // Illegal XML 1.0 control character (U+000B)
    let bad_ctrl = "<HWPML><HEAD/><BODY><SECTION><P><TEXT><CHAR>bad\x0Bchar</CHAR></TEXT></P></SECTION></BODY></HWPML>";
    assert!(parse_bytes(bad_ctrl.as_bytes()).is_err());
}

#[test]
fn interop_docx_odt_and_rtf_reject_entry_floods_and_nesting_bombs() {
    // 10,005 entries exceeds MAX_INTEROP_ZIP_ENTRIES (10,000) for both DOCX and ODT.
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for i in 0..10_005usize {
            zw.start_file(format!("e{i}"), opts).expect("start_file");
        }
        zw.finish().expect("finish");
    }
    let flood_zip = buf.into_inner();

    let docx_err = parse_docx(&flood_zip).unwrap_err();
    assert!(
        docx_err.is_limit_exceeded(),
        "expected DOCX LimitExceeded, got {docx_err}"
    );
    let odt_err = parse_odt(&flood_zip).unwrap_err();
    assert!(
        odt_err.is_limit_exceeded(),
        "expected ODT LimitExceeded, got {odt_err}"
    );

    // RTF nesting bomb (> 256 nested `{` groups)
    let mut rtf_bomb = Vec::from(&b"{\\rtf1"[..]);
    rtf_bomb.extend(std::iter::repeat_n(b'{', 300));
    rtf_bomb.extend(std::iter::repeat_n(b'}', 301));
    let rtf_err = parse_rtf(&rtf_bomb).unwrap_err();
    assert!(
        rtf_err.is_limit_exceeded(),
        "expected RTF nesting LimitExceeded, got {rtf_err}"
    );
}

#[test]
fn truncated_and_corrupt_inputs_fail_closed_without_panic() {
    let malformed_cases: &[&[u8]] = &[
        b"",
        b"\x00",
        &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1], // truncated OLE2
        &[0x50, 0x4B, 0x03, 0x04, 0x00, 0x00],             // truncated ZIP
        b"HWP Document File V3.00 \x1A\x01\x02\x03\x04\x05", // truncated HWP3
        b"<?xml version=\"1.0\"?><HWPML><HEAD>",           // truncated HML
        b"not a document at all",
    ];

    for case in malformed_cases {
        let res = parse_bytes(case);
        assert!(res.is_err(), "malformed input {case:?} must return Err");
    }
}

#[test]
fn hwp5_lenient_cfb_fallback_enforces_limits_without_truncation() {
    // Build a valid HWP 5.0 CFB container, then duplicate DIFAT[0] into DIFAT[1] so strict `cfb`
    // rejects it and the parser falls back to lenient CFB recovery.
    let mut doc = Document::sample_demo();
    doc.sections[0]
        .paragraphs
        .push(hwp2x::model::Paragraph::from_text(
            "가나다라마바사아자차카타파하 ".repeat(300),
        ));
    let mut hwp5 = serialize_document(&doc, &SerializeOptions::for_format(SerializeFormat::Hwp5))
        .expect("serialize hwp5");

    // Header DIFAT starts at byte offset 76 (u32 LE per FAT sector ID).
    let fat0 = [hwp5[76], hwp5[77], hwp5[78], hwp5[79]];
    hwp5[80..84].copy_from_slice(&fat0);

    // Confirm strict `cfb` rejects duplicate DIFAT while end-to-end parse_bytes_with_limits
    // propagates LimitExceeded cleanly via the lenient fallback.
    assert!(cfb::CompoundFile::open(Cursor::new(&hwp5)).is_err());
    let e2e_err = parse_bytes_with_limits(
        &hwp5,
        None,
        &ParseLimits::standard().with_max_entry_bytes(128),
    )
    .unwrap_err();
    assert!(
        e2e_err.is_limit_exceeded(),
        "expected end-to-end LimitExceeded via lenient CFB fallback, got: {e2e_err}"
    );
}

#[test]
fn hwp5_cumulative_budget_charges_preview_and_summary_streams() {
    let base = serialize_document(
        &Document::new_blank(),
        &SerializeOptions::for_format(SerializeFormat::Hwp5),
    )
    .expect("serialize blank hwp5");

    // Inject a 20 KiB `/PrvImage` stream into the valid HWP 5.0 container.
    let mut comp = cfb::CompoundFile::open(Cursor::new(base)).expect("open cfb");
    {
        let mut s = comp.create_stream("/PrvImage").expect("create PrvImage");
        s.write_all(&vec![0xABu8; 20 * 1024])
            .expect("write PrvImage");
    }
    let bytes = comp.into_inner().into_inner();

    // Per-entry cap (32 KiB) allows `/PrvImage`, but cumulative cap (16 KiB) must reject it.
    let limits = ParseLimits::standard()
        .with_max_entry_bytes(32 * 1024)
        .with_max_total_uncompressed_bytes(16 * 1024);
    let err = parse_bytes_with_limits(&bytes, None, &limits).unwrap_err();
    assert!(
        err.is_limit_exceeded(),
        "HWP 5.0 /PrvImage must be charged to cumulative budget, got: {err}"
    );
}

#[test]
fn hwp3_enforces_parse_limits_on_compressed_body() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![hwp2x::model::Paragraph::from_text(
        "반복문장 테스트 데이터입니다. ".repeat(1500),
    )];
    let hwp3_bytes = serialize_document(&doc, &SerializeOptions::for_format(SerializeFormat::Hwp3))
        .expect("serialize hwp3");

    // Standard limits succeed
    let parsed = parse_bytes_with_limits(&hwp3_bytes, None, &ParseLimits::standard())
        .expect("standard limits must parse valid HWP 3.x");
    assert_eq!(parsed.format, DocumentFormat::Hwp3);

    // Tight entry/body limit (2 KiB) must fail closed with LimitExceeded even though compressed input is tiny
    let tight = ParseLimits::standard()
        .with_max_entry_bytes(2048)
        .with_max_total_uncompressed_bytes(4096);
    let err = parse_bytes_with_limits(&hwp3_bytes, None, &tight).unwrap_err();
    assert!(
        err.is_limit_exceeded(),
        "HWP 3.x compressed body exceeding ParseLimits must fail with LimitExceeded, got: {err}"
    );
    assert_eq!(err.exit_code(), 4);
}

#[cfg(feature = "cli")]
#[test]
fn cli_binary_entrypoint_capabilities_and_error_exit_code() {
    let bin = env!("CARGO_BIN_EXE_hwp2x");
    let ok_out = std::process::Command::new(bin)
        .arg("capabilities")
        .output()
        .expect("run hwp2x capabilities");
    assert!(
        ok_out.status.success(),
        "capabilities should exit 0, stderr: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok_out.stdout);
    assert!(stdout.contains("\"name\": \"hwp2x\""));

    let err_out = std::process::Command::new(bin)
        .args(["info", "/nonexistent/hwp2x_missing_input.hwp"])
        .output()
        .expect("run hwp2x info on missing file");
    assert!(
        !err_out.status.success(),
        "missing input should exit non-zero"
    );
    assert!(
        !err_out.stderr.is_empty(),
        "diagnostic should be printed to stderr"
    );
}
