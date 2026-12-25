use super::*;
use crate::model::{
    BinDataItem, CharShape, Document, DocumentFormat, DocumentLossless, DocumentVersion,
    EquationObject, FileHeader, InlineControl, LineSeg, LineSpacingKind, ParaShape, Paragraph,
    PictureObject, Run, ShapeObject, Table, TableCell, TableRow, TextBoxObject,
};
use crate::parser::hwp5::header::Hwp5FileHeader;
use crate::parser::parse_bytes;
use crate::serializer::{serialize_hml, serialize_hwp5, serialize_hwpx};
use crate::units::{ColorRef, HwpUnit, Margins};
use flate2::Compression;
use flate2::write::DeflateEncoder;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn samples_dir() -> Option<PathBuf> {
    std::env::var_os("HWP2X_SAMPLES_DIR")
        .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
        .map(PathBuf::from)
        .filter(|p| p.exists())
}

fn make_zip(entries: &[(&str, &[u8], zip::CompressionMethod)]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cursor);
        for (name, data, method) in entries {
            let opts = SimpleFileOptions::default().compression_method(*method);
            zw.start_file(*name, opts).expect("start_file");
            zw.write_all(data).expect("write_all");
        }
        zw.finish().expect("finish zip");
    }
    cursor.into_inner()
}

// ── 1. Format & Version Fingerprinting Tests (15+ Formats) ──────────────────

#[test]
fn fingerprint_hwp5_versions_and_all_flags() {
    // Build a minimal HWP 5.0 CFB container with custom version 5.0.0.7 and multiple flags
    let mut demo = Document::sample_demo();
    demo.version = DocumentVersion {
        major: 5,
        minor: 0,
        build: 0,
        revision: 7,
    };
    let hwp_bytes = serialize_hwp5(&demo).expect("serialize_hwp5");
    let fp = fingerprint_bytes(&hwp_bytes);
    assert_eq!(fp.format, DetectedFormat::Hwp5);
    assert_eq!(fp.document_format, Some(DocumentFormat::Hwp5));
    assert!(fp.confidence >= 0.99);
    assert!(fp.is_compressed);
    let flags = fp.hwp5_flags.expect("hwp5_flags present");
    assert!(flags.compressed);
    assert!(!flags.encrypted);

    // Build a custom FileHeader CFB exercising encrypted/distribution/script/DRM/XMLTemplate/TrackChange flags
    let custom_flags = FileHeader::FLAG_COMPRESSED
        | FileHeader::FLAG_ENCRYPTED
        | FileHeader::FLAG_DISTRIBUTION
        | FileHeader::FLAG_SCRIPT
        | FileHeader::FLAG_DRM
        | FileHeader::FLAG_XML_TEMPLATE
        | FileHeader::FLAG_TRACK_CHANGES;
    let fh_bytes = Hwp5FileHeader {
        version: DocumentVersion {
            major: 5,
            minor: 1,
            build: 0,
            revision: 3,
        },
        flags: custom_flags,
    }
    .to_bytes();

    let mut cur = Cursor::new(Vec::new());
    {
        let mut comp = cfb::CompoundFile::create(&mut cur).expect("create cfb");
        comp.create_stream("/FileHeader")
            .expect("stream")
            .write_all(&fh_bytes)
            .expect("write");
    }
    let fp2 = fingerprint_bytes(&cur.into_inner());
    assert_eq!(fp2.format, DetectedFormat::Hwp5);
    assert_eq!(
        fp2.version,
        Some(DocumentVersion {
            major: 5,
            minor: 1,
            build: 0,
            revision: 3,
        })
    );
    assert!(fp2.is_encrypted);
    assert!(fp2.is_compressed);
    let f2 = fp2.hwp5_flags.expect("flags");
    assert!(f2.encrypted);
    assert!(f2.distribution);
    assert!(f2.script);
    assert!(f2.drm);
    assert!(f2.xml_template);
    assert!(f2.track_changes);
}

#[test]
fn fingerprint_legacy_hwp_3x_2x_1x() {
    // Synthetic HWP 3.00 compressed + encrypted
    let mut hwp3 = vec![0u8; 30 + 128];
    hwp3[..30].copy_from_slice(b"HWP Document File V3.00 \x1A\x01\x02\x03\x04\x05");
    hwp3[30 + 96..30 + 98].copy_from_slice(&1u16.to_le_bytes()); // encrypted
    hwp3[30 + 124] = 1; // compressed
    let fp3 = fingerprint_bytes(&hwp3);
    assert_eq!(fp3.format, DetectedFormat::Hwp3);
    assert_eq!(fp3.version_string.as_deref(), Some("3.00"));
    assert!(fp3.is_encrypted);
    assert!(fp3.is_compressed);

    // HWP 2.10 legacy
    let hwp2 = b"HWP Document File V2.10 \x1A\x01\x02\x03\x04\x05";
    let fp2 = fingerprint_bytes(hwp2);
    assert_eq!(fp2.format, DetectedFormat::Hwp2);
    assert_eq!(fp2.version_string.as_deref(), Some("2.10"));

    // HWP 1.20 legacy
    let hwp1 = b"HWP Document File V1.20 \x1A";
    let fp1 = fingerprint_bytes(hwp1);
    assert_eq!(fp1.format, DetectedFormat::Hwp1);
    assert_eq!(fp1.version_string.as_deref(), Some("1.20"));
}

#[test]
fn fingerprint_hwpx_dialects_and_encrypted_manifest() {
    // OWPML 2011
    let z2011 = make_zip(&[
        ("mimetype", b"application/hwp+zip", zip::CompressionMethod::Stored),
        (
            "version.xml",
            br#"<?xml version="1.0"?><hv:HCFVersion xmlns:hv="http://www.hancom.co.kr/hwpml/2011/version" major="5" minor="0" micro="5" buildNumber="0" xmlVersion="1.2"/>"#,
            zip::CompressionMethod::Deflated,
        ),
    ]);
    let fp11 = fingerprint_bytes(&z2011);
    assert_eq!(fp11.format, DetectedFormat::Hwpx);
    assert_eq!(fp11.hwpx_dialect, Some(HwpxDialect::Owpml2011));
    assert!(!fp11.is_encrypted);

    // OWPML 2016
    let z2016 = make_zip(&[
        ("mimetype", b"application/hwp+zip", zip::CompressionMethod::Stored),
        (
            "version.xml",
            br#"<?xml version="1.0"?><hv:HCFVersion xmlns:hv="http://www.hancom.co.kr/hwpml/2011/version" major="5" minor="1" micro="0" buildNumber="1" xmlVersion="1.4"/>"#,
            zip::CompressionMethod::Deflated,
        ),
    ]);
    let fp16 = fingerprint_bytes(&z2016);
    assert_eq!(fp16.format, DetectedFormat::Hwpx);
    assert_eq!(fp16.hwpx_dialect, Some(HwpxDialect::Owpml2016));

    // KS X 6101 + encrypted META-INF/manifest.xml
    let zksx = make_zip(&[
        ("mimetype", b"application/hwp+zip", zip::CompressionMethod::Stored),
        (
            "version.xml",
            br#"<?xml version="1.0"?><hv:HCFVersion xmlns:hv="http://www.owpml.org/owpml/2024/version" major="5" minor="1" micro="1" buildNumber="0" xmlVersion="1.5"/>"#,
            zip::CompressionMethod::Deflated,
        ),
        (
            "META-INF/manifest.xml",
            br#"<?xml version="1.0"?><odf:manifest xmlns:odf="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><odf:file-entry full-path="Contents/section0.xml"><odf:encryption-data checksum-type="SHA256/1K"/></odf:file-entry></odf:manifest>"#,
            zip::CompressionMethod::Deflated,
        ),
    ]);
    let fp_ksx = fingerprint_bytes(&zksx);
    assert_eq!(fp_ksx.format, DetectedFormat::Hwpx);
    assert_eq!(fp_ksx.hwpx_dialect, Some(HwpxDialect::KsX6101));
    assert!(fp_ksx.is_encrypted);
}

#[test]
fn fingerprint_hml_pdf_ooxml_odf_rtf_and_images() {
    // HML 2.91
    let hml = br#"<?xml version="1.0" encoding="UTF-8"?><HWPML Version="2.91" SubVersion="10.0.0.0" Style="embed"><HEAD/><BODY/></HWPML>"#;
    let fp_hml = fingerprint_bytes(hml);
    assert_eq!(fp_hml.format, DetectedFormat::Hml);
    assert_eq!(fp_hml.version_string.as_deref(), Some("2.91"));

    // PDF 1.7 & encrypted PDF 2.0
    let pdf17 = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n";
    let fp_pdf = fingerprint_bytes(pdf17);
    assert_eq!(fp_pdf.format, DetectedFormat::Pdf);
    assert_eq!(fp_pdf.version_string.as_deref(), Some("1.7"));
    assert!(!fp_pdf.is_encrypted);

    let pdf20_enc =
        b"%PDF-2.0\n1 0 obj\n<< /Type /Catalog >>\nendobj\ntrailer\n<< /Encrypt 5 0 R >>\n%%EOF\n";
    let fp_pdf_enc = fingerprint_bytes(pdf20_enc);
    assert_eq!(fp_pdf_enc.format, DetectedFormat::Pdf);
    assert_eq!(fp_pdf_enc.version_string.as_deref(), Some("2.0"));
    assert!(fp_pdf_enc.is_encrypted);

    // OOXML DOCX / XLSX / PPTX
    let docx = make_zip(&[
        (
            "[Content_Types].xml",
            b"<Types/>",
            zip::CompressionMethod::Stored,
        ),
        (
            "word/document.xml",
            b"<w:document/>",
            zip::CompressionMethod::Deflated,
        ),
    ]);
    assert_eq!(fingerprint_bytes(&docx).format, DetectedFormat::Docx);

    let xlsx = make_zip(&[(
        "xl/workbook.xml",
        b"<workbook/>",
        zip::CompressionMethod::Deflated,
    )]);
    assert_eq!(fingerprint_bytes(&xlsx).format, DetectedFormat::Xlsx);

    let pptx = make_zip(&[(
        "ppt/presentation.xml",
        b"<presentation/>",
        zip::CompressionMethod::Deflated,
    )]);
    assert_eq!(fingerprint_bytes(&pptx).format, DetectedFormat::Pptx);

    // ODF ODT
    let odt = make_zip(&[
        (
            "mimetype",
            b"application/vnd.oasis.opendocument.text",
            zip::CompressionMethod::Stored,
        ),
        (
            "content.xml",
            b"<office:document-content/>",
            zip::CompressionMethod::Deflated,
        ),
    ]);
    assert_eq!(fingerprint_bytes(&odt).format, DetectedFormat::Odt);

    // RTF
    let rtf = br"{\rtf1\ansi\deff0 Hello RTF}";
    let fp_rtf = fingerprint_bytes(rtf);
    assert_eq!(fp_rtf.format, DetectedFormat::Rtf);
    assert_eq!(fp_rtf.version_string.as_deref(), Some("1"));

    // PNG with IHDR dimensions
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&640u32.to_be_bytes());
    png.extend_from_slice(&480u32.to_be_bytes());
    let fp_png = fingerprint_bytes(&png);
    assert_eq!(fp_png.format, DetectedFormat::Png);
    assert!(fp_png.details.iter().any(|d| d == "640x480"));

    // JPEG JFIF
    let jpeg = [
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00,
    ];
    assert_eq!(fingerprint_bytes(&jpeg).format, DetectedFormat::Jpeg);

    // GIF89a
    assert_eq!(
        fingerprint_bytes(b"GIF89a\x01\x00\x01\x00").format,
        DetectedFormat::Gif
    );

    // BMP (40-byte BITMAPINFOHEADER)
    let mut bmp = vec![0u8; 30];
    bmp[0..2].copy_from_slice(b"BM");
    bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    bmp[18..22].copy_from_slice(&100i32.to_le_bytes());
    bmp[22..26].copy_from_slice(&50i32.to_le_bytes());
    assert_eq!(fingerprint_bytes(&bmp).format, DetectedFormat::Bmp);

    // WebP
    assert_eq!(
        fingerprint_bytes(b"RIFF\x10\x00\x00\x00WEBPVP8 ").format,
        DetectedFormat::WebP
    );

    // WMF (Aldus Placeable & standard)
    let mut wmf = vec![0u8; 24];
    wmf[0..4].copy_from_slice(&[0xD7, 0xCD, 0xC6, 0x9A]);
    assert_eq!(fingerprint_bytes(&wmf).format, DetectedFormat::Wmf);

    let mut wmf_std = vec![0u8; 18];
    wmf_std[0..6].copy_from_slice(&[0x01, 0x00, 0x09, 0x00, 0x00, 0x03]);
    assert_eq!(fingerprint_bytes(&wmf_std).format, DetectedFormat::Wmf);

    // EMF
    let mut emf = vec![0u8; 48];
    emf[0..4].copy_from_slice(&[0x01, 0x00, 0x00, 0x00]);
    emf[40..44].copy_from_slice(b" EMF");
    assert_eq!(fingerprint_bytes(&emf).format, DetectedFormat::Emf);

    // Unknown / empty
    assert_eq!(fingerprint_bytes(b"").format, DetectedFormat::Unknown);
    assert_eq!(
        fingerprint_bytes(b"random garbage bytes 12345").format,
        DetectedFormat::Unknown
    );
}

#[test]
fn fingerprint_real_world_samples() {
    let Some(sample_dir) = samples_dir() else {
        return;
    };

    let cases: &[(&str, DetectedFormat, Option<bool>)] = &[
        ("biz_plan.hwp", DetectedFormat::Hwp5, Some(false)),
        (
            "issue5169_viewtext_changetracking.hwp",
            DetectedFormat::Hwp5,
            Some(false),
        ),
        ("hwp3-sample.hwp", DetectedFormat::Hwp3, Some(false)),
        ("HWP3-password-123456.hwp", DetectedFormat::Hwp3, Some(true)),
        (
            "HWP5-nopassword-123456.hwpx",
            DetectedFormat::Hwpx,
            Some(false),
        ),
        (
            "HWP5-password-123456.hwpx",
            DetectedFormat::Hwpx,
            Some(true),
        ),
        ("hml/aligns.hml", DetectedFormat::Hml, Some(false)),
        (
            "hml/aligns-hancom-viewer-macos.pdf",
            DetectedFormat::Pdf,
            Some(false),
        ),
    ];

    for (rel, expected_fmt, expected_enc) in cases {
        let path = sample_dir.join(rel);
        if !path.exists() {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read sample");
        let fp = fingerprint_bytes(&bytes);
        assert_eq!(fp.format, *expected_fmt, "mismatch on {rel}");
        assert!(
            fp.confidence >= 0.9,
            "low confidence on {rel}: {}",
            fp.confidence
        );
        if let Some(enc) = expected_enc {
            assert_eq!(fp.is_encrypted, *enc, "encrypted flag mismatch on {rel}");
        }
    }
}

// ── 2. Corrupt / Truncated Container Recovery Tests ─────────────────────────

#[test]
fn inflate_prefix_salvage_captures_truncated_deflate_prefix() {
    let payload: String = (0..250)
        .map(|i| {
            format!(
                "Line #{i:04}: 클린룸 스트리밍 인플레이트 테스트 payload=0x{:08X} val={}\n",
                (i as u32).wrapping_mul(2654435761),
                i * i + 7
            )
        })
        .collect();
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
    enc.write_all(payload.as_bytes()).expect("deflate write");
    let compressed = enc.finish().expect("deflate finish");

    // Chop off the final 40% of compressed bytes so DeflateDecoder::read_to_end would fail!
    let truncated = &compressed[..compressed.len() * 60 / 100];
    let (salvaged, partial) = inflate_prefix_salvage(truncated, 1024 * 1024);
    assert!(partial, "truncated stream must report partial=true");
    assert!(
        salvaged.len() > 2000,
        "expected substantial prefix recovery, got {} bytes",
        salvaged.len()
    );
    assert!(payload.as_bytes().starts_with(&salvaged));
}

#[test]
fn recover_truncated_hwp5_cfb_and_corrupt_docinfo_fallback() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = (0..15)
        .map(|i| {
            Paragraph::from_text(format!(
                "복구 대상 본문 문단 #{i}: 한컴 문서 손상 복구 검증"
            ))
        })
        .collect();
    let hwp_bytes = serialize_hwp5(&doc).expect("serialize_hwp5");

    // Create a damaged CFB where DocInfo is corrupted AND the last 300 bytes are truncated
    let cur = Cursor::new(hwp_bytes);
    let mut comp = cfb::CompoundFile::open(cur).expect("open cfb");
    {
        let mut s = comp.open_stream("/DocInfo").expect("open DocInfo");
        s.set_len(0).expect("truncate DocInfo");
        s.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0xFF])
            .expect("corrupt DocInfo");
    }
    let mut damaged = comp.into_inner().into_inner();
    // Corrupt FAT sector count & chop off trailing bytes so strict cfb fails
    damaged.truncate(damaged.len().saturating_sub(300));

    let (recovered, report) = recover_document(&damaged).expect("recover damaged hwp5");
    assert_eq!(report.detected_format, DetectedFormat::Hwp5);
    assert!(report.docinfo_fallback_used, "expected DocInfo fallback");
    assert!(report.recovered_sections >= 1);
    let all_text: String = recovered.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        all_text.contains("복구 대상 본문 문단 #0"),
        "expected salvaged text, got: {all_text}"
    );
}

#[test]
fn recover_hwpx_with_destroyed_central_directory_and_truncated_tail() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = (0..20)
        .map(|i| Paragraph::from_text(format!("HWPX 복구 문단 {i}: 중앙 디렉터리 손상 테스트")))
        .collect();
    let hwpx_bytes = serialize_hwpx(&doc).expect("serialize_hwpx");

    // Locate Central Directory signature PK\x01\x02 and slice everything from it onwards off!
    let cd_pos = hwpx_bytes
        .windows(4)
        .position(|w| w == [0x50, 0x4B, 0x01, 0x02])
        .expect("find central directory");
    let no_cd = &hwpx_bytes[..cd_pos];

    // Confirm standard parser fails without Central Directory
    assert!(parse_bytes(no_cd).is_err());

    let (recovered, report) = recover_document(no_cd).expect("recover damaged hwpx");
    assert_eq!(report.detected_format, DetectedFormat::Hwpx);
    assert_eq!(report.strategy, RecoveryStrategy::HwpxLocalHeaderScan);
    assert_eq!(report.recovered_sections, 1);
    let text: String = recovered.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("HWPX 복구 문단 0"));
    assert!(text.contains("HWPX 복구 문단 19"));

    // Also test truncating inside the last entry (section0.xml mid-deflate stream!)
    let truncated_mid_sec = &no_cd[..no_cd.len().saturating_sub(45)];
    let (rec2, rep2) = recover_document(truncated_mid_sec).expect("recover mid-truncated hwpx");
    assert_eq!(rep2.strategy, RecoveryStrategy::HwpxLocalHeaderScan);
    let text2: String = rec2.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text2.contains("HWPX 복구 문단 0"),
        "expected early paragraphs salvaged from mid-truncated section0.xml, got: {text2}"
    );
}

#[test]
fn recover_truncated_and_malformed_hml_xml() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("첫 번째 HML 복구 문단"),
        Paragraph::from_text("두 번째 HML 복구 문단"),
        Paragraph::from_text("세 번째 HML 잘린 문단"),
    ];
    let hml_str = serialize_hml(&doc, false).expect("serialize_hml");
    // Inject illegal XML 1.0 control char + chop off closing tags mid-third paragraph
    let cut = hml_str.find("잘린 문단").expect("find cut point");
    let malformed = format!("{}\x07<UNCLOSED", &hml_str[..cut]);

    assert!(parse_bytes(malformed.as_bytes()).is_err());

    let (recovered, report) =
        recover_document(malformed.as_bytes()).expect("recover malformed hml");
    assert_eq!(report.detected_format, DetectedFormat::Hml);
    assert_eq!(report.strategy, RecoveryStrategy::HmlSalvageXml);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.code == "HML_ILLEGAL_XML_CHARS_STRIPPED")
    );
    let text: String = recovered.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("첫 번째 HML 복구 문단"));
    assert!(text.contains("두 번째 HML 복구 문단"));
}

#[test]
fn recover_real_loading_fail_sample() {
    let Some(dir) = samples_dir() else {
        return;
    };
    let path = dir.join("loading-fail-01.hwp");
    if !path.exists() {
        return;
    }
    let bytes = std::fs::read(&path).expect("read loading-fail-01.hwp");
    let (doc, report) = recover_document(&bytes).expect("recover loading-fail-01.hwp");
    assert!(report.recovered_sections >= 1);
    assert!(!doc.sections.is_empty());
}

// ── 3. Streaming Reader & SWAR Parity Tests ─────────────────────────────────

#[test]
fn swar_utf16le_and_xml_scanners_handle_all_lanes() {
    // Mix pure ASCII (>=4 units for SWAR fast-path), Hangul, TAB (9), LineBreak (10), NBSP (30), and ParaBreak (13)
    let mut raw = Vec::new();
    for ch in "HelloWorld123456한글테스트".encode_utf16() {
        raw.extend_from_slice(&ch.to_le_bytes());
    }
    // TAB control (8 UTF-16 units)
    raw.extend_from_slice(&9u16.to_le_bytes());
    for _ in 0..7 {
        raw.extend_from_slice(&0u16.to_le_bytes());
    }
    for ch in "AfterTab".encode_utf16() {
        raw.extend_from_slice(&ch.to_le_bytes());
    }
    raw.extend_from_slice(&10u16.to_le_bytes()); // LineBreak
    raw.extend_from_slice(&30u16.to_le_bytes()); // NBSP
    raw.extend_from_slice(&13u16.to_le_bytes()); // ParaBreak

    let mut decoded = String::new();
    swar_decode_hwp5_utf16le(&raw, &mut decoded);
    assert_eq!(decoded, "HelloWorld123456한글테스트\tAfterTab\n\u{00A0}");

    // Test SWAR XML special delimiter scanner at every byte offset 0..=15
    for pos in 0..16 {
        let mut buf = vec![b'a'; 20];
        buf[pos] = if pos % 2 == 0 { b'<' } else { b'&' };
        assert_eq!(swar_find_xml_special(&buf, 0), pos);
    }
    let plain = b"no special chars here 12345";
    assert_eq!(swar_find_xml_special(plain, 0), plain.len());
}

#[test]
fn streaming_reader_extracts_text_and_tables_without_loading_bindata() {
    let demo = Document::sample_demo();
    let hwp5_bytes = serialize_hwp5(&demo).expect("serialize hwp5");
    let hwpx_bytes = serialize_hwpx(&demo).expect("serialize hwpx");
    let hml_str = serialize_hml(&demo, true).expect("serialize hml");

    // HWP5 streaming parity
    let sr5 = StreamingReader::from_bytes(&hwp5_bytes).expect("stream hwp5");
    let text5 = sr5.extract_plain_text().expect("extract hwp5 text");
    let full5 = parse_bytes(&hwp5_bytes).expect("full parse hwp5");
    let expected5: String = full5
        .sections
        .iter()
        .flat_map(|s| &s.paragraphs)
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text5.contains("공공 문서 표준 보고서"));
    assert_eq!(text5, expected5);

    let cells5 = sr5.extract_table_cells().expect("hwp5 table cells");
    assert!(cells5.iter().any(|c| c.text.contains("서버 라이선스")));
    assert!(cells5.iter().any(|c| c.text.contains("400000")));

    // HWPX streaming parity
    let srx = StreamingReader::from_bytes(&hwpx_bytes).expect("stream hwpx");
    let textx = srx.extract_plain_text().expect("extract hwpx text");
    assert!(textx.contains("공공 문서 표준 보고서"));
    let cellsx = srx.extract_table_cells().expect("hwpx table cells");
    assert!(cellsx.iter().any(|c| c.text.contains("서버 라이선스")));

    // HML streaming parity
    let srm = StreamingReader::from_bytes(hml_str.as_bytes()).expect("stream hml");
    let textm = srm.extract_plain_text().expect("extract hml text");
    assert!(textm.contains("공공 문서 표준 보고서"));
    let cellsm = srm.extract_table_cells().expect("hml table cells");
    assert!(cellsm.iter().any(|c| c.text.contains("서버 라이선스")));
}

#[test]
fn streaming_reader_parity_on_real_samples_and_skips_bindata() {
    let Some(sample_dir) = samples_dir() else {
        return;
    };

    // Real HWP5 samples: verify streamed body text matches full parsed paragraphs
    for rel in ["biz_plan.hwp", "hwp_table_test.hwp", "pic2.hwp"] {
        let path = sample_dir.join(rel);
        if !path.exists() {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read sample");
        let full = parse_bytes(&bytes).expect("full parse");
        let sr = StreamingReader::from_bytes(&bytes).expect("open streaming");
        if rel == "pic2.hwp" {
            assert!(
                sr.metadata().bin_data_entries_skipped > 0,
                "pic2.hwp must report skipped BinData entries"
            );
        }
        let streamed_secs: Vec<StreamedSection> = sr
            .sections()
            .collect::<crate::error::Result<Vec<_>>>()
            .expect("stream sections");
        assert_eq!(
            streamed_secs.len(),
            full.sections.len(),
            "section count mismatch on {rel}"
        );

        // Verify lazy full-IR section iterator matches paragraph count
        let parsed_secs: Vec<_> = sr
            .iter_parsed_sections()
            .collect::<crate::error::Result<Vec<_>>>()
            .expect("iter parsed sections");
        assert_eq!(parsed_secs.len(), full.sections.len());
        for (ps, fs) in parsed_secs.iter().zip(full.sections.iter()) {
            assert_eq!(
                ps.paragraphs.len(),
                fs.paragraphs.len(),
                "para count mismatch on {rel}"
            );
        }

        // Verify key non-empty body paragraph lines match between streaming & full parse
        let full_non_empty: Vec<String> = full
            .sections
            .iter()
            .flat_map(|s| &s.paragraphs)
            .map(|p| p.plain_text().trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        let streamed_text = sr.extract_plain_text().expect("stream text");
        for line in full_non_empty.iter().take(5) {
            // Check core substring (ignoring minor field instruction whitespace variations)
            let probe: String = line.chars().take(12).collect();
            assert!(
                streamed_text.contains(&probe),
                "streamed text missing '{probe}' in {rel}"
            );
        }
    }

    // Real HWPX image-heavy sample: verify BinData bytes skipped & text parity
    let pic2_hwpx = sample_dir.join("pic2.hwpx");
    if pic2_hwpx.exists() {
        let bytes = std::fs::read(&pic2_hwpx).expect("read pic2.hwpx");
        let sr = StreamingReader::from_bytes(&bytes).expect("open pic2.hwpx");
        assert!(sr.metadata().bin_data_entries_skipped > 0);
        assert!(sr.metadata().bin_data_bytes_skipped > 100_000);
        let full = parse_bytes(&bytes).expect("full parse pic2.hwpx");
        let streamed_paras: Vec<StreamedParagraph> = sr
            .paragraphs()
            .collect::<crate::error::Result<Vec<_>>>()
            .expect("stream paragraphs");
        let full_para_count: usize = full.sections.iter().map(|s| s.paragraphs.len()).sum();
        assert_eq!(streamed_paras.len(), full_para_count);
    }
}

// ── 4. Hancom Quirk Normalizer Tests ────────────────────────────────────────

#[test]
fn quirk_normalizer_repairs_old_hwp5_pua_tables_coords_and_dangling_ids() {
    let mut doc = Document::new_blank();
    doc.format = DocumentFormat::Hwp5;
    doc.version = DocumentVersion {
        major: 5,
        minor: 0,
        build: 0,
        revision: 5,
    };

    // 1. Old HWP 5.0.0.x CharShape & ParaShape quirks + dangling font/border IDs
    doc.doc_info.char_shapes = vec![CharShape {
        id: 0,
        font_ids: [999, 0, 0, 0, 0, 0, 0], // dangling font_id 999
        base_size: HwpUnit::ZERO,          // broken 0pt
        ratio_percent: 0,                  // omitted 0%
        ratios: [0; 7],                    // omitted 0%
        rel_sizes: [0; 7],                 // omitted 0%
        strikeout: true,
        text_color: ColorRef::rgb(200, 10, 10),
        strikeout_color: ColorRef::BLACK, // pre-5.0.3.0 omitted strikeout color
        border_fill_id: Some(777),        // dangling border_fill_id
        ..CharShape::default()
    }];
    doc.doc_info.para_shapes = vec![ParaShape {
        id: 0,
        margin_left: HwpUnit::new(-5000),      // negative margin
        space_after: HwpUnit::new(99_999_999), // extreme overflow
        line_spacing_kind: LineSpacingKind::Percent,
        line_spacing_value: 0, // broken 0%
        condense: 120,         // > 75%
        tab_def_id: 88,        // dangling tab_def_id
        border_fill_id: 99,    // dangling border_fill_id
        ..ParaShape::default()
    }];
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: vec![0x89, b'P', b'N', b'G'],
    });

    // 2. Degenerate PageDef
    doc.sections[0].page_def.width = HwpUnit::new(-100);
    doc.sections[0].page_def.margins.left = HwpUnit::new(-500);

    // 3. Broken 0-width table + degenerate spans + dangling border_fill_id
    let mut bad_table = Table::new_grid(1, 0, 0, HwpUnit::ZERO);
    bad_table.border_fill_id = 404;
    bad_table.height = HwpUnit::new(-200);
    bad_table.rows = vec![TableRow {
        cells: vec![
            TableCell {
                col: 0,
                row: 0,
                col_span: 0,
                row_span: 0,
                width: HwpUnit::ZERO,
                height: HwpUnit::new(-50),
                border_fill_id: 505,
                margin: Margins::default(),
                vertical_align: crate::model::VerticalAlign::Center,
                is_header: false,
                formula: None,
                paragraphs: vec![Paragraph::from_text("\u{F06C} 항목 A \u{F0AE} \u{F0FC}")],
            },
            TableCell {
                col: 1,
                row: 0,
                col_span: 1,
                row_span: 1,
                width: HwpUnit::ZERO,
                height: HwpUnit::from_mm(10.0),
                border_fill_id: 1,
                margin: Margins::default(),
                vertical_align: crate::model::VerticalAlign::Center,
                is_header: false,
                formula: None,
                paragraphs: vec![Paragraph::from_text("값 B")],
            },
        ],
    }];

    // 4. Paragraph with dangling IDs, PUA symbols, extreme LineSeg, broken Picture/Equation/Shape/TextBox
    let mut bad_para = Paragraph {
        id: 1,
        para_shape_id: 55,
        style_id: 66,
        page_break: false,
        column_break: false,
        runs: vec![
            Run::text(77, "\u{F0B7} 공지사항 \u{F0B1}5% \u{E0BC}"),
            Run::control(0, InlineControl::Table(Box::new(bad_table))),
            Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: 999,
                    width: HwpUnit::new(-10),
                    height: HwpUnit::new(50_000_000),
                    treat_as_char: true,
                    wrap_mode: crate::model::TextWrapMode::TopAndBottom,
                    alt_text: String::new(),
                }),
            ),
            Run::control(
                0,
                InlineControl::Equation(EquationObject {
                    script: "a + b".to_string(),
                    base_size: HwpUnit::ZERO,
                    color: ColorRef::BLACK,
                    width: HwpUnit::new(-5),
                    height: HwpUnit::ZERO,
                    treat_as_char: true,
                }),
            ),
            Run::control(
                0,
                InlineControl::TextBox(Box::new(TextBoxObject {
                    width: HwpUnit::new(-30),
                    height: HwpUnit::from_mm(10.0),
                    border_fill_id: 888,
                    treat_as_char: false,
                    wrap_mode: crate::model::TextWrapMode::Square,
                    paragraphs: vec![Paragraph::from_text("\u{F0D8} 박스")],
                })),
            ),
            Run::control(
                0,
                InlineControl::Shape(Box::new(ShapeObject {
                    x_offset: HwpUnit::new(i32::MIN),
                    y_offset: HwpUnit::new(i32::MAX),
                    ..ShapeObject::default()
                })),
            ),
        ],
        line_segs: vec![LineSeg {
            vpos: HwpUnit::new(-999),
            segment_width: HwpUnit::new(99_999_999),
            ..LineSeg::default()
        }],
    };
    doc.sections[0].paragraphs = vec![std::mem::take(&mut bad_para)];

    let mut lossless = DocumentLossless::from_document(doc.clone());
    lossless
        .section_defs
        .get_mut(&0)
        .unwrap()
        .page_def
        .page
        .width = HwpUnit::new(-1);

    let report = normalize_document_quirks(&mut doc, Some(&mut lossless));
    assert_eq!(report.detected_hancom_era, HancomEra::Hwp500x);
    assert!(report.char_shapes_normalized >= 1);
    assert!(report.para_shapes_normalized >= 1);
    assert!(report.tables_repaired >= 1);
    assert!(report.coordinates_clamped >= 5);
    assert!(report.dangling_ids_repaired >= 8);
    assert_eq!(report.pua_chars_detected, 7);
    assert_eq!(report.pua_chars_normalized, 6); // U+E0BC preserved under NormalizeSafeSymbols

    // Verify normalized state
    let cs = &doc.doc_info.char_shapes[0];
    assert_eq!(cs.base_size, HwpUnit::from_pt(10.0));
    assert_eq!(cs.ratio_percent, 100);
    assert_eq!(cs.ratios, [100; 7]);
    assert_eq!(cs.rel_sizes, [100; 7]);
    assert_eq!(cs.strikeout_color, ColorRef::rgb(200, 10, 10));
    assert_eq!(cs.font_ids[0], 0);
    assert_eq!(cs.border_fill_id, None);

    let ps = &doc.doc_info.para_shapes[0];
    assert_eq!(ps.line_spacing_value, 160);
    assert_eq!(ps.condense, 75);
    assert_eq!(ps.margin_left, HwpUnit::ZERO);

    let p = &doc.sections[0].paragraphs[0];
    assert_eq!(p.para_shape_id, 0);
    assert_eq!(p.style_id, 0);
    assert_eq!(p.runs[0].char_shape_id, 0);
    assert_eq!(p.runs[0].text, "• 공지사항 ±5% \u{E0BC}");
    assert_eq!(p.line_segs[0].vpos, HwpUnit::ZERO);

    let tbl = p.tables().next().expect("table");
    assert!(tbl.width.raw() > 0);
    assert_eq!(tbl.row_count, 1);
    assert_eq!(tbl.col_count, 2);
    assert_eq!(tbl.rows[0].cells[0].col_span, 1);
    assert!(tbl.rows[0].cells[0].width.raw() >= 720);
    assert!(tbl.rows[0].cells[1].width.raw() >= 720);
    assert_eq!(tbl.rows[0].cells[0].plain_text(), "• 항목 A → ✓");

    // Verify lossless PageDef was also repaired
    assert_eq!(
        lossless.section_defs[&0].page_def.page.width,
        HwpUnit::A4_WIDTH
    );

    // Verify ReplaceUnmapped PUA mode replaces U+E0BC -> U+FFFD
    let opts = QuirkOptions {
        pua_mode: PuaNormalizationMode::ReplaceUnmapped,
        ..QuirkOptions::default()
    };
    let rep2 = normalize_document_quirks_with_options(&mut doc, None, &opts);
    assert_eq!(rep2.pua_chars_normalized, 1);
    assert!(
        doc.sections[0].paragraphs[0].runs[0]
            .text
            .ends_with('\u{FFFD}')
    );
}

// ── 5. KS X 6101 `hp10:` / `ha:` / `hc:` & `<hp:switch>` Evaluator Tests ────

#[test]
fn switch_evaluator_selects_case_vs_default_across_profiles() {
    let xml = r#"<hs:sec
        xmlns:hs="http://www.hancom.co.kr/hwpml/2011/section"
        xmlns:hp="http://www.hancom.co.kr/hwpml/2011/paragraph"
        xmlns:hp10="http://www.hancom.co.kr/hwpml/2016/paragraph"
        xmlns:hc="http://www.hancom.co.kr/hwpml/2011/core"
        xmlns:ha="http://www.hancom.co.kr/hwpml/2016/animation">
        <hp:switch>
            <hp:case required-namespace="http://www.hancom.co.kr/hwpml/2016/HwpUnitChar">
                <hc:left value="2000" unit="HWPUNIT"/>
            </hp:case>
            <hp:default>
                <hc:left value="400" unit="CHAR"/>
            </hp:default>
        </hp:switch>
        <hp:switch>
            <hp:case required-namespace="http://www.hancom.co.kr/hwpml/2016/paragraph http://www.hancom.co.kr/hwpml/2016/animation">
                <hp10:smartShape id="1">
                    <hp10:shadowEffect blur="12"/>
                    <ha:animation type="fadeIn"/>
                </hp10:smartShape>
                <hp10:smartTable id="2"/>
            </hp:case>
            <hp:default>
                <hp:rect id="1"/>
            </hp:default>
        </hp:switch>
        <hp:switch>
            <hp:case required-namespace="http://example.com/unknown/extension">
                <hp:t>NeverSelected</hp:t>
            </hp:case>
            <hp:default>
                <hp:t>FallbackText</hp:t>
            </hp:default>
        </hp:switch>
    </hs:sec>"#;

    // 1. Full profile: matches HwpUnitChar + multi-NS (hp10 + ha), falls back on unknown NS
    let full = resolve_xml_switches(xml, &CapabilityProfile::full()).expect("resolve full");
    assert_eq!(full.decisions.len(), 3);
    assert!(matches!(
        full.decisions[0],
        SwitchDecision::MatchedCase { case_index: 0, .. }
    ));
    assert!(matches!(
        full.decisions[1],
        SwitchDecision::MatchedCase { case_index: 0, .. }
    ));
    assert_eq!(full.decisions[2], SwitchDecision::SelectedDefault);
    assert!(full.xml.contains(r#"unit="HWPUNIT""#));
    assert!(!full.xml.contains(r#"unit="CHAR""#));
    assert!(full.xml.contains("smartShape"));
    assert!(full.xml.contains("shadowEffect"));
    assert!(full.xml.contains("ha:animation"));
    assert!(!full.xml.contains("hp:rect"));
    assert!(full.xml.contains("FallbackText"));
    assert!(!full.xml.contains("NeverSelected"));
    assert!(!full.xml.contains("hp:switch"));

    // Verify categorized extension inventory
    assert!(
        full.active_extensions
            .iter()
            .any(|e| e.category == ExtensionCategory::HwpUnitChar)
    );
    assert!(
        full.active_extensions
            .iter()
            .any(|e| e.category == ExtensionCategory::Hp10ModernShape)
    );
    assert!(
        full.active_extensions
            .iter()
            .any(|e| e.category == ExtensionCategory::Hp10Effect)
    );
    assert!(
        full.active_extensions
            .iter()
            .any(|e| e.category == ExtensionCategory::Hp10SmartTable)
    );
    assert!(
        full.active_extensions
            .iter()
            .any(|e| e.category == ExtensionCategory::HaAnimationMedia)
    );

    // 2. Hancom 2014 legacy profile: falls back to <hp:default> for all 2016+ extensions
    let legacy =
        resolve_xml_switches(xml, &CapabilityProfile::hancom_2014()).expect("resolve legacy");
    assert_eq!(
        legacy.decisions,
        vec![
            SwitchDecision::SelectedDefault,
            SwitchDecision::SelectedDefault,
            SwitchDecision::SelectedDefault,
        ]
    );
    assert!(legacy.xml.contains(r#"unit="CHAR""#));
    assert!(!legacy.xml.contains(r#"unit="HWPUNIT""#));
    assert!(legacy.xml.contains("hp:rect"));
    assert!(!legacy.xml.contains("smartShape"));

    // 3. Partial profile (supports hp10 but NOT ha:animation): multi-NS AND rule forces default!
    let partial_profile =
        CapabilityProfile::full().without_namespace("http://www.hancom.co.kr/hwpml/2016/animation");
    let partial = resolve_xml_switches(xml, &partial_profile).expect("resolve partial");
    assert!(matches!(
        partial.decisions[0],
        SwitchDecision::MatchedCase { case_index: 0, .. }
    ));
    assert_eq!(partial.decisions[1], SwitchDecision::SelectedDefault);
    assert!(partial.xml.contains("hp:rect"));
    assert!(!partial.xml.contains("smartShape"));
}

#[test]
fn nested_switch_evaluation_works_cleanly() {
    let nested_xml = r#"<hp:p xmlns:hp="http://www.hancom.co.kr/hwpml/2011/paragraph" xmlns:hc="http://www.hancom.co.kr/hwpml/2011/core">
        <hp:switch>
            <hp:case required-namespace="http://www.hancom.co.kr/hwpml/2016/HwpUnitChar">
                <hp:switch>
                    <hp:case required-namespace="http://www.hancom.co.kr/hwpml/2016/ooxmlchart">
                        <hc:chart>MODERN_CHART</hc:chart>
                    </hp:case>
                    <hp:default>
                        <hc:img>FALLBACK_IMG</hc:img>
                    </hp:default>
                </hp:switch>
            </hp:case>
            <hp:default>
                <hc:img>OUTER_DEFAULT</hc:img>
            </hp:default>
        </hp:switch>
    </hp:p>"#;

    let res_full = resolve_xml_switches(nested_xml, &CapabilityProfile::full()).expect("full");
    assert!(res_full.xml.contains("MODERN_CHART"));
    assert!(!res_full.xml.contains("FALLBACK_IMG"));
    assert!(!res_full.xml.contains("OUTER_DEFAULT"));

    let no_chart = CapabilityProfile::full()
        .without_namespace("http://www.hancom.co.kr/hwpml/2016/ooxmlchart");
    let res_no_chart = resolve_xml_switches(nested_xml, &no_chart).expect("no chart");
    assert!(!res_no_chart.xml.contains("MODERN_CHART"));
    assert!(res_no_chart.xml.contains("FALLBACK_IMG"));
    assert!(!res_no_chart.xml.contains("OUTER_DEFAULT"));
}
