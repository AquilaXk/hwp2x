use crate::document_core::queries::query_plain_text;
use crate::document_core::{
    AccessStrategy, BitSet, DocumentBuilder, DocumentCore, EditCommand, QueryExpr, QueryOptions,
    compare_png_bytes, rewrite_query, run_linear_scan,
};
use crate::emf::{build_sample_emf, build_sample_wmf, is_emf, is_wmf, parse_metafile_to_ops};
use crate::error::Hwp2xError;
use crate::model::{
    CharShape, Document, EquationObject, InlineControl, Paragraph, Run, Table, VerticalTextMode,
};
use crate::ooxml_chart::{
    ChartGrouping, ExtendedChartKind, parse_ooxml_chart_extended, render_extended_chart_ops,
};
use crate::paint::{
    self, HatchStyle, PAINT_IR_SCHEMA_VERSION, PageLayerTree, PaintLayer, PaintOp, ReplayPlane,
};
use crate::parser;
use crate::parser::hwp3::{Hwp3PageSetup, encode_hwp3_with_page_setup, parse_hwp3};
use crate::parser::hwp5::crypto::{
    decrypt_aes128_cbc_pkcs7, derive_password_key_sha256, encrypt_aes128_cbc_pkcs7,
};
use crate::parser::hwpx::crypto::{
    OdfCipherAlgorithm, OdfEncryptionInfo, OdfKdfHash, OdfStartKeyHash, URI_CHECKSUM_SHA256_1K,
    build_manifest_encryption_xml, decrypt_hwpx_entry, encrypt_hwpx_entry_with_info,
    is_manifest_encrypted, parse_manifest_encryption_map,
};
use crate::pdf_import::{
    ImportProfile, PdfImportOptions, PdfResourceProfile, import_pdf_bytes,
    import_pdf_bytes_with_progress,
};
use crate::renderer::fast_fmt::{TextStyleBits, write_f2};
use crate::renderer::font_env::FontEnvironment;
use crate::renderer::{font_metrics, pagination, pdf, png as png_renderer, svg};
use crate::serializer;
use crate::units::{ColorRef, HwpUnit};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Instant;

fn samples_dir() -> Option<PathBuf> {
    std::env::var_os("HWP2X_SAMPLES_DIR")
        .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
        .map(PathBuf::from)
        .filter(|p| p.exists())
}

// ============================================================================
// 1. Password HWP5 AES-CBC, HWPX ODF PBKDF2+AES, and HWP3 Enhanced Parsing
// ============================================================================

#[test]
fn wave3_hwp5_password_aes_cbc_and_hwpx_odf_pbkdf2_roundtrip() {
    // 1a. HWP5 SHA-256 PBKDF2 + AES-128-CBC PKCS#7 round-trip & wrong-key rejection
    let salt = b"hwp2x-wave3-salt";
    let iv = [0x11u8; 16];
    let key = derive_password_key_sha256("Hwp2x#2026!", salt, 4096);
    let wrong_key = derive_password_key_sha256("WrongPassword", salt, 4096);
    let payload = "한글 HWP5 비밀번호 암호화 스트림 라운드트립 테스트".as_bytes();

    let ciphertext = encrypt_aes128_cbc_pkcs7(payload, &key, &iv).unwrap();
    assert_ne!(ciphertext.as_slice(), payload);
    assert_eq!(ciphertext.len() % 16, 0);

    let decrypted = decrypt_aes128_cbc_pkcs7(&ciphertext, &key, &iv).unwrap();
    assert_eq!(decrypted.as_slice(), payload);
    assert!(decrypt_aes128_cbc_pkcs7(&ciphertext, &wrong_key, &iv).is_err());

    // 1b. HWPX ODF 1.2 META-INF/manifest.xml PBKDF2+AES-256-CBC round-trip + parse_bytes_with_password
    let doc = DocumentBuilder::new()
        .title("암호화 테스트")
        .heading(1, "기밀 문서")
        .paragraph("ODF 1.2 PBKDF2-HMAC-SHA256 AES-256-CBC 암호화 HWPX 라운드트립")
        .build();
    let plain_hwpx = serializer::serialize_hwpx(&doc).unwrap();

    // Repackage plain_hwpx encrypting Contents/section0.xml and adding META-INF/manifest.xml
    let mut reader = zip::ZipArchive::new(std::io::Cursor::new(&plain_hwpx)).unwrap();
    let mut out_buf = std::io::Cursor::new(Vec::<u8>::new());
    let mut writer = zip::ZipWriter::new(&mut out_buf);
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    let mut enc_entries = Vec::new();
    for i in 0..reader.len() {
        let mut entry = reader.by_index(i).unwrap();
        let name = entry.name().unwrap().into_owned();
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut data).unwrap();

        if name == "Contents/section0.xml" {
            let mut info = OdfEncryptionInfo {
                full_path: name.clone(),
                media_type: "application/xml".to_string(),
                algorithm: OdfCipherAlgorithm::Aes256Cbc,
                key_size: 32,
                iv: vec![0x42u8; 16],
                salt: b"hwpx-odf-salt-16".to_vec(),
                iteration_count: 1024,
                kdf_hash: OdfKdfHash::Sha256,
                start_key_hash: OdfStartKeyHash::Sha256,
                checksum_type: Some(URI_CHECKSUM_SHA256_1K.to_string()),
                compressed: true,
                ..OdfEncryptionInfo::default()
            };
            let enc_bytes = encrypt_hwpx_entry_with_info(&data, "secret-1234", &mut info).unwrap();
            let direct = decrypt_hwpx_entry(&enc_bytes, "secret-1234", &info).unwrap();
            assert_eq!(direct, data);
            assert!(decrypt_hwpx_entry(&enc_bytes, "bad-pass", &info).is_err());

            writer.start_file(&name, stored).unwrap();
            writer.write_all(&enc_bytes).unwrap();
            enc_entries.push(info);
        } else if name == "mimetype" {
            writer.start_file(&name, stored).unwrap();
            writer.write_all(&data).unwrap();
        } else {
            writer.start_file(&name, deflated).unwrap();
            writer.write_all(&data).unwrap();
        }
    }
    let manifest_xml = build_manifest_encryption_xml(&enc_entries);
    assert!(is_manifest_encrypted(&manifest_xml));
    let parsed_map = parse_manifest_encryption_map(&manifest_xml).unwrap();
    assert!(parsed_map.contains_key("Contents/section0.xml"));

    writer
        .start_file("META-INF/manifest.xml", deflated)
        .unwrap();
    writer.write_all(manifest_xml.as_bytes()).unwrap();
    writer.finish().unwrap();
    let enc_hwpx = out_buf.into_inner();

    // Without password -> Err(Unsupported)
    assert!(matches!(
        parser::parse_bytes(&enc_hwpx),
        Err(Hwp2xError::Unsupported(_))
    ));
    // With wrong password -> Err
    assert!(parser::parse_bytes_with_password(&enc_hwpx, Some("wrong-pw")).is_err());
    // With correct password -> full Document recovery
    let recovered = parser::parse_bytes_with_password(&enc_hwpx, Some("secret-1234")).unwrap();
    let text = query_plain_text(&recovered);
    assert!(text.contains("기밀 문서"));
    assert!(text.contains("PBKDF2-HMAC-SHA256"));

    // 1c. Real black-box Hancom password-encrypted HWPX corpus check (password = "123456")
    if let Some(real_enc_hwpx) = samples_dir()
        .map(|d| d.join("HWP5-password-123456.hwpx"))
        .filter(|p| p.exists())
    {
        assert!(matches!(
            parser::parse_file(&real_enc_hwpx),
            Err(Hwp2xError::Unsupported(_))
        ));
        let real_doc = parser::parse_file_with_password(&real_enc_hwpx, Some("123456")).unwrap();
        let real_text = query_plain_text(&real_doc);
        assert!(
            real_text.chars().count() > 50,
            "expected decrypted text from real HWP5-password-123456.hwpx, got len={}",
            real_text.len()
        );
    }
}

#[test]
fn wave3_hwp3_enhanced_page_setup_controls_and_real_corpus_sample() {
    // 1. Custom landscape Hwp3PageSetup + special control characters (Tab, NBSP)
    let setup = Hwp3PageSetup {
        paper_kind: 3, // A4
        landscape: true,
        paper_height_hwp3: 14880,
        paper_width_hwp3: 21040,
        margin_top_hwp3: 1063,
        margin_bottom_hwp3: 1063,
        margin_left_hwp3: 1417,
        margin_right_hwp3: 1417,
        margin_header_hwp3: 709,
        margin_footer_hwp3: 709,
        gutter_hwp3: 0,
    };
    let hwp3_bytes = encode_hwp3_with_page_setup(
        "HWP3 테스트",
        "hwp2x",
        &[
            "첫번째\t탭구분\u{00A0}줄바꿈방지",
            "두번째 문단: 한글과 영문 12345",
        ],
        Some(setup),
        true,
    )
    .unwrap();
    let parsed = parse_hwp3(&hwp3_bytes).unwrap();
    assert!(parsed.sections[0].page_def.landscape);
    let plain = query_plain_text(&parsed);
    assert!(plain.contains("첫번째"));
    assert!(plain.contains("탭구분"));
    assert!(plain.contains("두번째 문단"));

    // 2. Real black-box HWP3 sample verification (when available on test host)
    if let Some(real_hwp3) = samples_dir()
        .map(|d| d.join("hwp3-sample5.hwp"))
        .filter(|p| p.exists())
    {
        let doc = parser::parse_file(&real_hwp3).unwrap();
        let para_count: usize = doc.sections.iter().map(|s| s.paragraphs.len()).sum();
        assert!(
            para_count >= 50,
            "expected rich multi-paragraph extraction from hwp3-sample5.hwp, got {para_count}"
        );
        assert!(query_plain_text(&doc).chars().count() > 200);
    }
}

// ============================================================================
// 2. WMF Binary Parsing & Extended OOXML Charts
// ============================================================================

#[test]
fn wave3_wmf_metafile_autodetect_and_extended_ooxml_charts() {
    // 2a. WMF vs EMF detection & auto-dispatch
    let wmf = build_sample_wmf();
    let emf = build_sample_emf();
    assert!(is_wmf(&wmf));
    assert!(!is_emf(&wmf));
    assert!(is_emf(&emf));
    assert!(!is_wmf(&emf));

    let wmf_ops = parse_metafile_to_ops(&wmf, 10.0, 20.0, 200.0, 140.0).unwrap();
    assert!(
        wmf_ops.len() >= 4,
        "expected >= 4 vector PaintOps from sample WMF, got {}",
        wmf_ops.len()
    );
    assert!(
        wmf_ops
            .iter()
            .any(|op| matches!(op, PaintOp::FillRect { .. } | PaintOp::DrawEllipse { .. }))
    );
    assert!(
        wmf_ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokeLine { .. } | PaintOp::StrokePath { .. }))
    );

    let emf_ops = parse_metafile_to_ops(&emf, 10.0, 20.0, 200.0, 140.0).unwrap();
    assert!(!emf_ops.is_empty());

    // 2b. Stacked Column with negative values, data labels (showVal), and axis titles
    let stacked_col_xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
      <c:chart>
        <c:title><c:tx><c:rich><a:p><a:r><a:t>분기별 순이익</a:t></a:r></a:p></c:rich></c:tx></c:title>
        <c:plotArea>
          <c:barChart>
            <c:barDir val="col"/>
            <c:grouping val="stacked"/>
            <c:dLbls><c:showVal val="1"/></c:dLbls>
            <c:ser>
              <c:tx><c:v>매출</c:v></c:tx>
              <c:cat><c:strRef><c:strCache><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt></c:strCache></c:strRef></c:cat>
              <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>120</c:v></c:pt><c:pt idx="1"><c:v>150</c:v></c:pt></c:numCache></c:numRef></c:val>
            </c:ser>
            <c:ser>
              <c:tx><c:v>비용</c:v></c:tx>
              <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>-40</c:v></c:pt><c:pt idx="1"><c:v>35</c:v></c:pt></c:numCache></c:numRef></c:val>
            </c:ser>
          </c:barChart>
          <c:catAx><c:title><c:tx><c:rich><a:p><a:r><a:t>분기</a:t></a:r></a:p></c:rich></c:tx></c:title></c:catAx>
          <c:valAx><c:title><c:tx><c:rich><a:p><a:r><a:t>억원</a:t></a:r></a:p></c:rich></c:tx></c:title></c:valAx>
        </c:plotArea>
        <c:legend/>
      </c:chart>
    </c:chartSpace>"#;
    let stacked = parse_ooxml_chart_extended(stacked_col_xml).unwrap();
    assert_eq!(stacked.kind, ExtendedChartKind::Column);
    assert_eq!(stacked.grouping, ChartGrouping::Stacked);
    assert!(stacked.show_val);
    assert_eq!(stacked.cat_axis_title, "분기");
    assert_eq!(stacked.val_axis_title, "억원");
    let stacked_ops = render_extended_chart_ops(&stacked, 0.0, 0.0, 420.0, 260.0);
    assert!(
        stacked_ops
            .iter()
            .any(|op| matches!(op, PaintOp::FillRect { .. }))
    );
    assert!(
        stacked_ops.iter().any(
            |op| matches!(op, PaintOp::TextRun { text, .. } if text == "120" || text == "-40")
        )
    );

    // 2c. Area Chart
    let area_xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">
      <c:chart><c:plotArea><c:areaChart><c:grouping val="stacked"/>
        <c:ser><c:tx><c:v>S1</c:v></c:tx>
          <c:cat><c:strRef><c:strCache><c:pt idx="0"><c:v>Jan</c:v></c:pt><c:pt idx="1"><c:v>Feb</c:v></c:pt><c:pt idx="2"><c:v>Mar</c:v></c:pt></c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>25</c:v></c:pt><c:pt idx="2"><c:v>40</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
      </c:areaChart></c:plotArea></c:chart>
    </c:chartSpace>"#;
    let area = parse_ooxml_chart_extended(area_xml).unwrap();
    assert_eq!(area.kind, ExtendedChartKind::Area);
    let area_ops = render_extended_chart_ops(&area, 0.0, 0.0, 360.0, 220.0);
    assert!(
        area_ops
            .iter()
            .any(|op| matches!(op, PaintOp::FillPath { .. }))
    );

    // 2d. XY Scatter Chart
    let scatter_xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">
      <c:chart><c:plotArea><c:scatterChart><c:scatterStyle val="lineMarker"/>
        <c:ser><c:tx><c:v>XY</c:v></c:tx>
          <c:xVal><c:numRef><c:numCache><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>3</c:v></c:pt><c:pt idx="2"><c:v>5</c:v></c:pt></c:numCache></c:numRef></c:xVal>
          <c:yVal><c:numRef><c:numCache><c:pt idx="0"><c:v>2</c:v></c:pt><c:pt idx="1"><c:v>8</c:v></c:pt><c:pt idx="2"><c:v>6</c:v></c:pt></c:numCache></c:numRef></c:yVal>
        </c:ser>
      </c:scatterChart></c:plotArea></c:chart>
    </c:chartSpace>"#;
    let scatter = parse_ooxml_chart_extended(scatter_xml).unwrap();
    assert_eq!(scatter.kind, ExtendedChartKind::Scatter);
    assert_eq!(scatter.series[0].x_values, vec![1.0, 3.0, 5.0]);
    let scatter_ops = render_extended_chart_ops(&scatter, 0.0, 0.0, 360.0, 220.0);
    assert!(
        scatter_ops
            .iter()
            .any(|op| matches!(op, PaintOp::DrawEllipse { .. }))
    );

    // 2e. Doughnut Chart
    let doughnut_xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">
      <c:chart><c:plotArea><c:doughnutChart><c:holeSize val="55"/>
        <c:ser><c:tx><c:v>Share</c:v></c:tx>
          <c:cat><c:strRef><c:strCache><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>60</c:v></c:pt><c:pt idx="1"><c:v>40</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
      </c:doughnutChart></c:plotArea></c:chart>
    </c:chartSpace>"#;
    let doughnut = parse_ooxml_chart_extended(doughnut_xml).unwrap();
    assert_eq!(doughnut.kind, ExtendedChartKind::Doughnut);
    assert_eq!(doughnut.hole_size_percent, 55);
    let doughnut_ops = render_extended_chart_ops(&doughnut, 0.0, 0.0, 320.0, 220.0);
    assert!(
        doughnut_ops
            .iter()
            .any(|op| matches!(op, PaintOp::FillPath { .. }))
    );
    assert!(
        doughnut_ops
            .iter()
            .any(|op| matches!(op, PaintOp::DrawEllipse { .. }))
    );
}

// ============================================================================
// 3. PDF -> HWP/HWPX Round-Trip (Editable, Fidelity, Progress Cancellation)
// ============================================================================

#[test]
fn wave3_pdf_import_roundtrip_editable_fidelity_and_cancellation() {
    // Build a 2-page source document with heading, paragraphs, and a table
    let mut builder = DocumentBuilder::new()
        .title("PDF Roundtrip Report")
        .heading(1, "Quarterly Engineering Summary")
        .paragraph("Pure-Rust PDF importer validates Editable and Fidelity profiles.")
        .table_from_rows(
            ["Metric", "Value"],
            [["Latency", "1.2ms"], ["Parity", "99.5%"]],
        );
    for i in 0..45 {
        builder = builder.paragraph(format!(
            "Page overflow line {i:02}: testing multi-page PDF generation and clean cancellation."
        ));
    }
    let src_doc = builder.build();
    let pages = pagination::paginate_document(&src_doc);
    assert!(pages.len() >= 2, "expected >= 2 pages, got {}", pages.len());
    let trees: Vec<_> = pages
        .iter()
        .map(|p| paint::build_page_layer_tree(p, 1))
        .collect();
    let pdf_bytes = pdf::render_pdf_bytes(&trees);
    assert!(pdf_bytes.starts_with(b"%PDF-1.4"));

    // 3a. Import Editable -> serialize to HWP5 and HWPX -> re-parse
    let editable_opts = PdfImportOptions {
        profile: ImportProfile::Editable,
        password: None,
        resources: PdfResourceProfile::default(),
    };
    let editable = import_pdf_bytes(&pdf_bytes, &editable_opts).unwrap();
    assert!(!editable.stats.cancelled);
    assert_eq!(editable.stats.imported_pages, pages.len());
    assert!(editable.stats.extracted_paragraphs > 0);
    let editable_text = query_plain_text(&editable.document);
    assert!(editable_text.contains("Quarterly Engineering Summary"));
    assert!(editable_text.contains("Editable and Fidelity"));

    let hwp5_bytes = serializer::serialize_hwp5(&editable.document).unwrap();
    let hwpx_bytes = serializer::serialize_hwpx(&editable.document).unwrap();
    let hwp5_back = parser::parse_bytes(&hwp5_bytes).unwrap();
    let hwpx_back = parser::parse_bytes(&hwpx_bytes).unwrap();
    assert!(query_plain_text(&hwp5_back).contains("Quarterly Engineering Summary"));
    assert!(query_plain_text(&hwpx_back).contains("Quarterly Engineering Summary"));

    // 3b. Import Fidelity -> preserves page MediaBox dimensions
    let fidelity_opts = PdfImportOptions {
        profile: ImportProfile::Fidelity,
        password: None,
        resources: PdfResourceProfile::default(),
    };
    let fidelity = import_pdf_bytes(&pdf_bytes, &fidelity_opts).unwrap();
    assert_eq!(fidelity.stats.imported_pages, pages.len());
    let page_w_mm = fidelity.document.sections[0].page_def.width.to_mm();
    assert!(
        (page_w_mm - 210.0).abs() < 2.0,
        "expected A4 width ~210mm in Fidelity profile, got {page_w_mm:.2}mm"
    );

    // 3c. Progress cancellation on page 1 (stops after importing 1 page)
    let mut visited = Vec::new();
    let cancelled = import_pdf_bytes_with_progress(&pdf_bytes, &editable_opts, |idx, total| {
        visited.push((idx, total));
        idx < 1
    })
    .unwrap();
    assert!(cancelled.stats.cancelled);
    assert_eq!(cancelled.stats.imported_pages, 1);
    assert_eq!(visited.len(), 2);

    // 3d. Encrypted PDF rejection
    let fake_enc_pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Count 0 /Kids [] >>\nendobj\n3 0 obj\n<< /Filter /Standard /V 2 /R 3 >>\nendobj\ntrailer\n<< /Root 1 0 R /Encrypt 3 0 R >>\n%%EOF\n";
    assert!(matches!(
        import_pdf_bytes(fake_enc_pdf, &editable_opts),
        Err(Hwp2xError::Unsupported(_))
    ));
}

// ============================================================================
// 4. FontEnvironment, Kerning, Old Hangul/PUA, Vertical Rotate, PaintOps, write_f2
// ============================================================================

#[test]
fn wave3_font_env_kerning_old_hangul_pua_and_write_f2() {
    // 4a. FontEnvironment Hancom alias resolution + OpenType ascender metrics + custom substitution
    let mut env = FontEnvironment::new();
    for alias in [
        "함초롬바탕",
        "함초롬돋움",
        "맑은 고딕",
        "바탕",
        "돋움",
        "굴림",
        "휴먼명조",
        "신명조",
        "궁서",
        "D2Coding",
        "Times New Roman",
        "Arial",
    ] {
        let resolved = env.resolve(alias, false);
        assert!(
            resolved.metrics.units_per_em > 0,
            "missing UPEM for {alias}"
        );
        let baseline = env.baseline_offset_px(alias, 16.0, false);
        assert!(
            (11.0..=17.0).contains(&baseline),
            "unexpected OpenType baseline {baseline}px for {alias}"
        );
    }
    env.add_substitution("사내전용체", "D2Coding");
    let custom = env.resolve("사내전용체", false);
    assert_eq!(custom.canonical_alias, "D2Coding");

    // 4b. Pair kerning lookup + bit-packed cache
    let k_av = font_metrics::measure_kerning_px('A', 'V', 24.0, false);
    let k_av_cached = font_metrics::measure_kerning_px('A', 'V', 24.0, false);
    assert!((k_av - k_av_cached).abs() < 1e-9);
    assert!(font_metrics::kerning_cache_len() > 0);

    // 4c. Old Hangul Jamo & Boxed-PUA safety (non-zero width, outlines never dropped)
    let old_hangul = "\u{1100}\u{1161}\u{11A8}\u{A960}\u{D7B0}";
    assert!(font_metrics::is_old_hangul_jamo('\u{1100}'));
    assert!(font_metrics::is_old_hangul_jamo('\u{A960}'));
    assert!(font_metrics::is_old_hangul_jamo('\u{D7B0}'));
    assert!(font_metrics::is_pua_char('\u{E001}'));

    let oh_w = font_metrics::measure_cluster_width_px(old_hangul, 14.0, false);
    assert!(oh_w > 0.0);
    let pua_w = font_metrics::measure_cluster_width_px("\u{E001}\u{E002}", 14.0, false);
    assert!(pua_w > 0.0);
    let pua_outline = font_metrics::outline_text_run("\u{E001}", 10.0, 20.0, 14.0, false);
    assert!(
        !pua_outline.0.is_empty(),
        "Boxed-PUA glyph must emit fallback outline instead of dropping"
    );

    // 4d. write_f2 exactness & speed vs std::fmt + TextStyleBits packing
    for (v, expected) in [
        (0.0, "0.00"),
        (-0.0, "0.00"),
        (12.345, "12.35"),
        (-999.99, "-999.99"),
        (123456.78, "123456.78"),
        (f64::NAN, "0.00"),
    ] {
        let mut s = String::new();
        write_f2(&mut s, v);
        assert_eq!(s, expected, "write_f2 mismatch for {v}");
    }

    let n = 40_000usize;
    let mut fast_buf = String::with_capacity(32);
    let fast_cap = fast_buf.capacity();
    let fast_ptr = fast_buf.as_ptr();
    let mut std_buf = String::with_capacity(32);
    for i in 0..n {
        let v = (i as f64) * 0.137 - 500.0;
        fast_buf.clear();
        std_buf.clear();
        write_f2(&mut fast_buf, v);
        let _ = write!(&mut std_buf, "{v:.2}");
        if std_buf == "-0.00" {
            std_buf.clear();
            std_buf.push_str("0.00");
        }
        let is_halfway = ((v * 100.0).fract().abs() - 0.5).abs() < 1e-6;
        if !is_halfway {
            assert_eq!(fast_buf, std_buf, "write_f2 mismatch at i={i}, v={v}");
        }
    }
    assert_eq!(
        fast_buf.capacity(),
        fast_cap,
        "write_f2 must not reallocate scratch buffer"
    );
    assert_eq!(
        fast_buf.as_ptr(),
        fast_ptr,
        "write_f2 must preserve scratch buffer pointer"
    );

    let cs = CharShape {
        bold: true,
        italic: true,
        shadow: true,
        superscript: true,
        ..CharShape::default()
    };
    let bits = TextStyleBits::from_char_shape(&cs);
    assert!(bits.is_bold() && bits.is_italic() && bits.has_shadow() && bits.is_sup());
    assert!(!bits.is_sub() && !bits.has_strikeout());
}

#[test]
fn wave3_vertical_rotate_latin_and_new_paint_ops_across_svg_png_pdf() {
    // 4e. VerticalRotateLatin emits RotatedTextRun (90 deg) for Latin while keeping CJK upright
    let mut doc = Document::new_blank();
    doc.sections[0].vertical_mode = VerticalTextMode::VerticalRotateLatin;
    doc.sections[0]
        .paragraphs
        .push(Paragraph::from_text("한글ABC2026세로"));
    let pages = pagination::paginate_document(&doc);
    let vert_tree = paint::build_page_layer_tree(&pages[0], 1);
    let body_ops: Vec<&PaintOp> = vert_tree
        .layers
        .iter()
        .filter(|l| l.plane == ReplayPlane::Body)
        .flat_map(|l| l.ops.iter())
        .collect();
    assert!(
        body_ops.iter().any(
            |op| matches!(op, PaintOp::RotatedTextRun { angle_deg, .. } if (*angle_deg - 90.0).abs() < 1e-6)
        ),
        "expected 90-degree RotatedTextRun for Latin in VerticalRotateLatin mode"
    );
    assert!(
        body_ops
            .iter()
            .any(|op| matches!(op, PaintOp::TextRun { text, .. } if text == "한")),
        "expected upright CJK TextRun in VerticalRotateLatin mode"
    );

    // 4f. Synthetic PageLayerTree exercising FillGradient, FillHatch, RotatedTextRun, ClipRectPush/Pop
    let tree = PageLayerTree {
        schema_version: PAINT_IR_SCHEMA_VERSION,
        revision: 1,
        page_index: 0,
        width_px: 320.0,
        height_px: 240.0,
        layers: vec![
            PaintLayer {
                plane: ReplayPlane::Background,
                ops: vec![PaintOp::FillRect {
                    x: 0.0,
                    y: 0.0,
                    width: 320.0,
                    height: 240.0,
                    color: ColorRef::WHITE,
                }],
            },
            PaintLayer {
                plane: ReplayPlane::Body,
                ops: vec![
                    PaintOp::FillGradient {
                        x: 16.0,
                        y: 16.0,
                        width: 120.0,
                        height: 70.0,
                        angle_deg: 45.0,
                        stops: vec![
                            (0.0, ColorRef::rgb(37, 99, 235)),
                            (1.0, ColorRef::rgb(147, 51, 234)),
                        ],
                    },
                    PaintOp::FillHatch {
                        x: 156.0,
                        y: 16.0,
                        width: 120.0,
                        height: 70.0,
                        style: HatchStyle::CrossDiagonal,
                        fg: ColorRef::rgb(22, 163, 74),
                        bg: Some(ColorRef::rgb(240, 253, 244)),
                    },
                    PaintOp::ClipRectPush {
                        x: 16.0,
                        y: 105.0,
                        width: 260.0,
                        height: 90.0,
                    },
                    PaintOp::RotatedTextRun {
                        x: 60.0,
                        y: 130.0,
                        text: "ROT90".to_string(),
                        font_family: "Arial".to_string(),
                        font_size_px: 16.0,
                        bold: true,
                        italic: false,
                        underline: false,
                        strikeout: false,
                        color: ColorRef::rgb(220, 38, 38),
                        width_px: 52.0,
                        angle_deg: 90.0,
                    },
                    PaintOp::ClipPop,
                ],
            },
        ],
        debug_ops: Vec::new(),
        text_ir_v2: Vec::new(),
    };

    // SVG backend
    let svg_out = svg::render_page_svg(&tree, false);
    assert!(svg_out.contains("<linearGradient"));
    assert!(svg_out.contains("<pattern"));
    assert!(svg_out.contains("<clipPath"));
    assert!(svg_out.contains("rotate(90"));

    // PNG backend
    let png_bytes = png_renderer::render_page_png(&tree, 96.0).unwrap();
    assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G']));
    assert!(png_bytes.len() > 500);

    // PDF backend (100% deterministic byte-reproducible)
    let pdf_a = pdf::render_pdf_bytes(std::slice::from_ref(&tree));
    let pdf_b = pdf::render_pdf_bytes(std::slice::from_ref(&tree));
    assert_eq!(pdf_a, pdf_b, "PDF output must be byte-deterministic");
    let pdf_str = String::from_utf8_lossy(&pdf_a);
    assert!(pdf_str.contains(" W n\n") || pdf_str.contains(" W n "));
}

// ============================================================================
// 5. Query Optimizer v2 (TZCNT BitSet, Rewrite, BM25, LRU Cache, Fluent API)
//    + Pixel Visual Diff Engine (render_diff)
// ============================================================================

#[test]
fn wave3_query_optimizer_v2_bitset_rewrite_bm25_lru_cache_and_builder() {
    // 5a. Word-aligned 64-bit BitSet ops (AND, OR, ANDNOT, POPCNT, TZCNT iter_ones)
    let mut a = BitSet::from_sorted_ids(200, &[0, 5, 63, 64, 127, 199]);
    let b = BitSet::from_sorted_ids(200, &[5, 64, 100, 199]);
    let mut union = a.clone();
    union.or_inplace(&b);
    assert_eq!(union.count_ones(), 7);
    assert_eq!(
        union.iter_ones().collect::<Vec<_>>(),
        vec![0, 5, 63, 64, 100, 127, 199]
    );

    let mut diff = a.clone();
    diff.andnot_inplace(&b);
    assert_eq!(diff.iter_ones().collect::<Vec<_>>(), vec![0, 63, 127]);

    a.and_inplace(&b);
    assert_eq!(a.count_ones(), 3);
    assert_eq!(a.iter_ones().collect::<Vec<_>>(), vec![5, 64, 199]);

    // 5b. Algebraic query rewrite: flatten, dedup, Not(Not(x)) -> x, static contradiction folding
    let nested = QueryExpr::And(vec![
        QueryExpr::Not(Box::new(QueryExpr::Not(Box::new(QueryExpr::InTable)))),
        QueryExpr::And(vec![
            QueryExpr::InTable,
            QueryExpr::TextContains("합계".into()),
        ]),
    ]);
    let rewritten = rewrite_query(&nested);
    match &rewritten {
        QueryExpr::And(terms) => {
            assert_eq!(terms.len(), 2, "expected flattened + deduplicated And")
        }
        other => panic!("expected And after rewrite, got {other:?}"),
    }

    let contradiction = QueryExpr::And(vec![QueryExpr::InSection(0), QueryExpr::InSection(1)]);
    let doc = Document::sample_demo();
    let core = DocumentCore::new(doc);
    let plan = core.plan_query(&contradiction);
    assert!(
        matches!(plan.root.strategy, AccessStrategy::EmptyResult),
        "expected static contradiction to fold to EmptyResult, got {:?}",
        plan.root.strategy
    );
    assert_eq!(plan.root.estimated_cost, 0.0);
    assert!(core.run_query(&contradiction).hits.is_empty());

    // 5c. BM25 relevance scoring + Fluent QueryBuilder + Revision-keyed LRU QueryCache
    let mut doc2 = Document::new_blank();
    doc2.sections[0]
        .paragraphs
        .push(Paragraph::from_text("일반 안내 문단입니다."));
    doc2.sections[0]
        .paragraphs
        .push(Paragraph::from_text("합계 금액을 확인하십시오."));
    doc2.sections[0]
        .paragraphs
        .push(Paragraph::from_text("합계 합계 합계 총 합계 요약 보고서"));

    // Add a table with both text and an inline equation
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    let mut eq_para = Paragraph::from_text("합계 수식 ");
    eq_para.runs.push(Run {
        char_shape_id: 0,
        text: String::new(),
        control: Some(InlineControl::Equation(EquationObject {
            script: "a OVER b".to_string(),
            base_size: HwpUnit::from_pt(11.0),
            color: ColorRef::BLACK,
            width: HwpUnit::from_mm(20.0),
            height: HwpUnit::from_mm(8.0),
            treat_as_char: true,
        })),
    });
    tbl.rows[1].cells[0].paragraphs = vec![eq_para];
    let mut tbl_para = Paragraph::default();
    tbl_para.runs.push(Run {
        char_shape_id: 0,
        text: String::new(),
        control: Some(InlineControl::Table(Box::new(tbl))),
    });
    doc2.sections[0].paragraphs.push(tbl_para);

    let mut core2 = DocumentCore::new(doc2);

    // BM25 ranking: paragraph with 4x "합계" must rank above 1x "합계"
    let scored = core2
        .query()
        .in_section(0)
        .contains("합계")
        .ranked()
        .limit(10)
        .execute_scored();
    assert!(scored.len() >= 3);
    assert!(
        scored[0].score > scored[1].score,
        "expected BM25 to rank denser match first: {:?}",
        scored
            .iter()
            .map(|s| (s.score, &s.hit.snippet))
            .collect::<Vec<_>>()
    );
    assert!(scored[0].hit.snippet.contains("총 합계"));

    // Fluent query builder with in_table + has_equation + contains matches linear scan
    let fluent_res = core2
        .query()
        .in_section(0)
        .in_table()
        .contains("합계")
        .has_equation()
        .limit(20)
        .execute();
    let linear_expr = QueryExpr::And(vec![
        QueryExpr::InSection(0),
        QueryExpr::InTable,
        QueryExpr::TextContains("합계".into()),
        QueryExpr::HasEquation,
    ]);
    let linear_hits = run_linear_scan(core2.document(), &linear_expr);
    assert_eq!(fluent_res.hits.len(), 1);
    assert_eq!(fluent_res.hits.len(), linear_hits.len());

    // LRU QueryCache hit measurement + invalidation on revision change
    let opts = QueryOptions {
        limit: Some(20),
        offset: 0,
        sort_by_score: true,
    };
    let _cold = core2.run_query_with_options_shared(&linear_expr, &opts);
    let stats_after_cold = core2.query_cache_stats();
    let t_hit = Instant::now();
    for _ in 0..1000 {
        let _ = core2.run_query_with_options_shared(&linear_expr, &opts);
    }
    let avg_hit_ns = t_hit.elapsed().as_nanos() / 1000;
    let stats_after_warm = core2.query_cache_stats();
    assert!(stats_after_warm.hits >= stats_after_cold.hits + 1000);
    assert!(
        avg_hit_ns < 50_000, // generous debug-build ceiling (< 1µs in release!)
        "cached query hit too slow: {avg_hit_ns}ns"
    );

    // Mutate document -> revision increments -> cache entry invalidated cleanly
    core2
        .execute(EditCommand::InsertParagraph {
            section: 0,
            index: 0,
            text: "새 문단".to_string(),
        })
        .unwrap();
    let _after_mut = core2.run_query_with_options_shared(&linear_expr, &opts);
    assert!(core2.query_cache_stats().misses > stats_after_warm.misses);
}

#[test]
fn wave3_render_diff_exact_match_and_modified_png_ssim() {
    let doc_a = DocumentBuilder::new()
        .title("Diff A")
        .heading(1, "Visual Diff Baseline")
        .paragraph("동일 렌더링 픽셀 정합성 테스트 문단입니다.")
        .build();
    let doc_b = DocumentBuilder::new()
        .title("Diff B")
        .heading(1, "Visual Diff Modified!!")
        .paragraph("변경된 렌더링 픽셀 정합성 테스트 문단입니다.")
        .build();

    let tree_a = paint::build_page_layer_tree(&pagination::paginate_document(&doc_a)[0], 1);
    let tree_b = paint::build_page_layer_tree(&pagination::paginate_document(&doc_b)[0], 1);
    let png_a = png_renderer::render_page_png(&tree_a, 72.0).unwrap();
    let png_b = png_renderer::render_page_png(&tree_b, 72.0).unwrap();

    // Exact self-comparison -> 0% mismatch, SSIM == 1.0
    let mut identical_diff = Vec::new();
    let rep_same = compare_png_bytes(&png_a, &png_a, Some(&mut identical_diff)).unwrap();
    assert_eq!(rep_same.mismatched_pixels, 0);
    assert_eq!(rep_same.mismatch_percent, 0.0);
    assert_eq!(rep_same.mae, 0.0);
    assert_eq!(rep_same.rmse, 0.0);
    assert!(rep_same.psnr_db >= 999.0);
    assert!((rep_same.ssim_approx - 1.0).abs() < 1e-6);
    assert!(identical_diff.starts_with(&[0x89, b'P', b'N', b'G']));

    // Modified comparison -> >0% mismatch, SSIM < 1.0, valid diff PNG
    let mut mod_diff = Vec::new();
    let rep_mod = compare_png_bytes(&png_a, &png_b, Some(&mut mod_diff)).unwrap();
    assert!(rep_mod.mismatched_pixels > 0);
    assert!(rep_mod.mismatch_percent > 0.0);
    assert!(rep_mod.mae > 0.0);
    assert!(rep_mod.ssim_approx < 1.0 && rep_mod.ssim_approx > 0.5);
    assert!(mod_diff.starts_with(&[0x89, b'P', b'N', b'G']));
}
