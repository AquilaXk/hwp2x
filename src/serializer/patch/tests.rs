use super::*;
use crate::model::{
    BinDataItem, ChartKind, ChartObject, ChartSeries, Document, DocumentLossless, InlineControl,
    Paragraph, RawRecord, Run, Section, SummaryInformation, Table,
};
use crate::ooxml_chart::ChartXmlPatch;
use crate::parser::hwp5::parse_hwp5_with_password;
use crate::parser::hwpx::parse_hwpx_with_password;
use crate::parser::parse_bytes;
use crate::serializer::SerializeFormat;
use crate::serializer::cfb_writer::CleanCfbWriter;
use crate::serializer::hwp5::{Hwp5SerializeOptions, serialize_hwp5_lossless, tags};
use crate::serializer::hwpx::{HwpxSerializeOptions, serialize_hwpx_lossless};
use crate::units::{ColorRef, HwpUnit};
use flate2::read::DeflateDecoder;
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

fn sample_png_bytes(marker: u8) -> Vec<u8> {
    vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, marker,
        0x77, 0x53, 0xDE,
    ]
}

/// Build a realistic HWPX package containing Hancom `ho:hncExt` extensions, unknown namespaces,
/// a table, an OOXML chart with `<c:extLst><ho:hncChartStyle/></c:extLst>`, BinData, and
/// a synthetic digital signature/aux entry.
fn build_synthetic_rich_hwpx() -> Vec<u8> {
    let mut doc = Document::sample_demo();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: sample_png_bytes(0x90),
    });
    doc.sections[0].paragraphs.push(Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Chart(Box::new(ChartObject {
                title: "2025 매출".to_string(),
                kind: ChartKind::Column,
                categories: vec!["Q1".to_string(), "Q2".to_string()],
                series: vec![ChartSeries {
                    name: "실적".to_string(),
                    values: vec![100.0, 200.0],
                    color: Some(ColorRef::rgb(30, 64, 175)),
                }],
                width: HwpUnit::from_mm(80.0),
                height: HwpUnit::from_mm(45.0),
            })),
        )],
        ..Paragraph::default()
    });

    let mut lossless = DocumentLossless::from_document(doc);
    lossless.preservation.hwpx_aux_entries.insert(
        "META-INF/signatures.xml".to_string(),
        b"<?xml version=\"1.0\"?><ds:Signatures xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\"/>"
            .to_vec(),
    );

    let base_zip = serialize_hwpx_lossless(
        &lossless,
        &HwpxSerializeOptions {
            emit_manifest: true,
            ..HwpxSerializeOptions::default()
        },
    )
    .expect("base hwpx");

    // Inject `xmlns:ho` and `<ho:hncExt custom="preserve-me"/>` into section0.xml and chart1.xml
    let mut src = ZipArchive::new(Cursor::new(&base_zip)).unwrap();
    let mut dst = ZipWriter::new(Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap());
    let deflated = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap());

    for i in 0..src.len() {
        let mut entry = src.by_index(i).unwrap();
        let name = entry.name().unwrap().into_owned();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        if name == "mimetype" {
            dst.start_file("mimetype", stored).unwrap();
            dst.write_all(&data).unwrap();
        } else if name == "Contents/section0.xml" {
            let s = String::from_utf8(data).unwrap();
            let enriched = s
                .replace(
                    "<hs:sec ",
                    "<hs:sec xmlns:ho=\"http://www.hancom.co.kr/hwpml/2016/ext\" ",
                )
                .replace(
                    "</hs:sec>",
                    "  <ho:hncExt id=\"ext-42\" magic=\"keep-verbatim\"/>\n</hs:sec>",
                );
            dst.start_file(&name, deflated).unwrap();
            dst.write_all(enriched.as_bytes()).unwrap();
        } else if name == "Chart/chart1.xml" {
            let s = String::from_utf8(data).unwrap();
            let enriched = s.replace(
                "</c:chartSpace>",
                "  <c:extLst><c:ext uri=\"{HANCOM}\"><ho:hncChartStyle theme=\"gov\"/></c:ext></c:extLst>\n</c:chartSpace>",
            );
            dst.start_file(&name, deflated).unwrap();
            dst.write_all(enriched.as_bytes()).unwrap();
        } else {
            dst.start_file(&name, deflated).unwrap();
            dst.write_all(&data).unwrap();
        }
    }
    dst.finish().unwrap().into_inner()
}

/// Extract compressed raw bytes and CRC32 for every entry in a ZIP archive.
fn snapshot_zip_raw_entries(
    zip_bytes: &[u8],
) -> BTreeMap<String, (u32, CompressionMethod, Vec<u8>)> {
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes)).expect("valid ZIP");
    let mut map = BTreeMap::new();
    for i in 0..archive.len() {
        let mut raw = archive.by_index_raw(i).expect("raw entry");
        let name = raw.name().expect("entry name").into_owned();
        let crc = raw.crc32();
        let method = raw.compression();
        let mut compressed = Vec::new();
        raw.read_to_end(&mut compressed).unwrap();
        map.insert(name, (crc, method, compressed));
    }
    map
}

#[test]
fn test_hwpx_surgical_patch_preserves_untouched_entries_and_hancom_extensions() {
    let orig = build_synthetic_rich_hwpx();
    let orig_snap = snapshot_zip_raw_entries(&orig);

    let chart_patch = ChartXmlPatch {
        title: Some("2026 수정 매출".to_string()),
        series_values: vec![(0, vec![350.0, 480.0])],
        ..ChartXmlPatch::default()
    };

    let plan = HwpxPatchPlan::new()
        .replace_paragraph(0, 0, "개정 공공 보고서 제목")
        .replace_table_cell(0, 0, 1, 2, "999000")
        .patch_chart("Chart/chart1.xml", chart_patch)
        .with_metadata(HwpxMetadataPatch {
            title: Some("개정 메타데이터 제목".to_string()),
            creator: Some("김철수".to_string()),
            subject: Some("수술적 패치 검증".to_string()),
            date: Some("2026-12-21T08:30:00Z".to_string()),
            keywords: Some("patch,surgical".to_string()),
        })
        .upsert_bin_data("BIN0001.png", sample_png_bytes(0xAA), None)
        .upsert_bin_data("BIN0002.png", sample_png_bytes(0xBB), None)
        .inject_custom_entry(
            "Custom/audit.xml",
            b"<audit version=\"1\">hwp2x</audit>".to_vec(),
            true,
        );

    let (patched1, report) = patch_hwpx_in_place(&orig, &plan).expect("surgical hwpx patch");
    let (patched2, _) = patch_hwpx_in_place(&orig, &plan).expect("deterministic repeat");
    assert_eq!(
        patched1, patched2,
        "patched HWPX must be 100% deterministic"
    );

    assert_eq!(report.paragraphs_patched, 1);
    assert_eq!(report.table_cells_patched, 1);
    assert_eq!(report.charts_patched, 1);
    assert!(report.metadata_patched);
    assert_eq!(report.bin_data_replaced, 1);
    assert_eq!(report.bin_data_added, 1);
    assert_eq!(report.custom_entries_injected, 1);

    // Every untouched entry must have BIT-IDENTICAL compressed bytes & CRC32!
    let new_snap = snapshot_zip_raw_entries(&patched1);
    for untouched in [
        "mimetype",
        "version.xml",
        "META-INF/container.xml",
        "META-INF/manifest.xml",
        "META-INF/signatures.xml",
        "Contents/header.xml",
        "settings.xml",
        "Preview/PrvText.txt",
    ] {
        assert!(
            report.raw_copied_entries.iter().any(|e| e == untouched),
            "expected '{untouched}' in raw_copied_entries"
        );
        assert_eq!(
            orig_snap.get(untouched),
            new_snap.get(untouched),
            "untouched ZIP entry '{untouched}' must be bit-identical at raw compressed level"
        );
    }

    // Verify Hancom ho:hncExt & ho:hncChartStyle survived verbatim!
    let mut arc = ZipArchive::new(Cursor::new(&patched1)).unwrap();
    let mut sec0 = String::new();
    arc.by_name("Contents/section0.xml")
        .unwrap()
        .read_to_string(&mut sec0)
        .unwrap();
    assert!(sec0.contains("xmlns:ho=\"http://www.hancom.co.kr/hwpml/2016/ext\""));
    assert!(sec0.contains("<ho:hncExt id=\"ext-42\" magic=\"keep-verbatim\"/>"));
    assert!(sec0.contains("개정 공공 보고서 제목"));
    assert!(sec0.contains("999000"));

    let mut chart1 = String::new();
    arc.by_name("Chart/chart1.xml")
        .unwrap()
        .read_to_string(&mut chart1)
        .unwrap();
    assert!(chart1.contains("2026 수정 매출"));
    assert!(chart1.contains("<c:v>350</c:v>"));
    assert!(chart1.contains("<c:v>480</c:v>"));
    assert!(chart1.contains("<ho:hncChartStyle theme=\"gov\"/>"));

    let mut hpf = String::new();
    arc.by_name("Contents/content.hpf")
        .unwrap()
        .read_to_string(&mut hpf)
        .unwrap();
    assert!(hpf.contains("개정 메타데이터 제목"));
    assert!(hpf.contains("김철수"));
    assert!(hpf.contains("2026-12-21T08:30:00Z"));
    assert!(hpf.contains("BinData/BIN0002.png"));
    assert!(hpf.contains("Custom/audit.xml"));

    // Verify PackageCheckReport passes with zero errors!
    let pkg = check_hwpx_package(&patched1);
    assert!(pkg.ok, "PackageCheckReport failed: errors={:?}", pkg.errors);
    assert!(pkg.mimetype_valid);
    assert!(pkg.container_valid);
    assert!(pkg.manifest_valid);
    assert!(pkg.spine_valid);
    assert!(pkg.bindata_refs_valid);
    assert!(pkg.xml_well_formed);

    // Parse patched HWPX back through parser!
    let parsed = parse_bytes(&patched1).expect("parse patched HWPX");
    assert_eq!(parsed.summary.title, "개정 메타데이터 제목");
    assert!(
        parsed.sections[0].paragraphs[0]
            .plain_text()
            .contains("개정 공공 보고서 제목")
    );
}

#[test]
fn test_check_hwpx_package_detects_broken_invariants() {
    // 1. Broken mimetype (Deflated instead of Stored + missing container)
    let mut bad_zip = ZipWriter::new(Cursor::new(Vec::new()));
    let deflated = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap());
    bad_zip.start_file("mimetype", deflated).unwrap();
    bad_zip.write_all(b"application/hwp+zip").unwrap();
    let bad_bytes = bad_zip.finish().unwrap().into_inner();

    let rep = check_hwpx_package(&bad_bytes);
    assert!(!rep.ok);
    assert!(!rep.mimetype_valid);
    assert!(!rep.container_valid);

    // 2. Missing BinData reference in section0.xml
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs.push(Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Picture(crate::model::PictureObject {
                bin_item_id: 99,
                width: HwpUnit::from_mm(10.0),
                height: HwpUnit::from_mm(10.0),
                treat_as_char: true,
                wrap_mode: crate::model::TextWrapMode::TopAndBottom,
                alt_text: "dangling".to_string(),
            }),
        )],
        ..Paragraph::default()
    });
    let hwpx = serialize_hwpx_lossless(
        &DocumentLossless::from_document(doc),
        &HwpxSerializeOptions::default(),
    )
    .unwrap();
    let rep2 = check_hwpx_package(&hwpx);
    assert!(!rep2.ok);
    assert!(!rep2.bindata_refs_valid);
}

#[test]
fn test_hwp5_surgical_patch_seal_reuse_selective_section_and_aux_preservation() {
    // Build a 2-section HWP5 document with custom Root CLSID, PrvImage, and custom aux stream!
    let mut doc = Document::new_blank();
    doc.summary.title = "멀티 섹션 HWP5".to_string();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("섹션0 문단0 원본"),
        Paragraph::from_text("섹션0 문단1 원본"),
    ];
    let mut sec1 = Section::new(1);
    sec1.paragraphs = vec![
        Paragraph::from_text("섹션1 문단0 원본"),
        Paragraph::from_text("섹션1 문단1 수정예정"),
        Paragraph::from_text("섹션1 문단2 유지됨"),
    ];
    doc.sections.push(sec1);

    let mut base_lossless = DocumentLossless::from_document(doc);
    base_lossless.preservation.extra_streams.insert(
        "/CustomVendor/SealTag".to_string(),
        b"VENDOR-AUX-BYTES-99".to_vec(),
    );
    base_lossless.preview = Some(crate::model::Preview {
        text: Some("미리보기".to_string()),
        image: Some(crate::model::PreviewImage {
            format: crate::model::PreviewImageFormat::Png,
            data: sample_png_bytes(0x55),
        }),
    });

    let raw_hwp5_base =
        serialize_hwp5_lossless(&base_lossless, &Hwp5SerializeOptions::default()).unwrap();

    // Re-wrap with a custom non-zero Root Entry CLSID to prove CLSID preservation!
    let custom_clsid: [u8; 16] = [
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
        0x01,
    ];
    let orig_hwp5 = {
        let mut src = cfb::CompoundFile::open(Cursor::new(&raw_hwp5_base)).unwrap();
        let mut w = CleanCfbWriter::new();
        w.set_root_clsid(custom_clsid);
        let paths: Vec<(String, bool)> = src
            .walk()
            .filter(|e| !e.is_root())
            .map(|e| {
                (
                    format!("/{}", e.path().to_string_lossy().trim_start_matches('/')),
                    e.is_storage(),
                )
            })
            .collect();
        for (p, is_s) in &paths {
            if *is_s {
                w.create_storage(p);
            }
        }
        for (p, is_s) in &paths {
            if !*is_s {
                let mut buf = Vec::new();
                src.open_stream(p).unwrap().read_to_end(&mut buf).unwrap();
                w.write_stream(p, buf);
            }
        }
        w.finish().unwrap()
    };

    // Snapshot original compressed /DocInfo and /BodyText/Section0 bytes!
    let (orig_docinfo_wire, orig_sec0_wire) = {
        let mut c = cfb::CompoundFile::open(Cursor::new(&orig_hwp5)).unwrap();
        let mut di = Vec::new();
        c.open_stream("/DocInfo")
            .unwrap()
            .read_to_end(&mut di)
            .unwrap();
        let mut s0 = Vec::new();
        c.open_stream("/BodyText/Section0")
            .unwrap()
            .read_to_end(&mut s0)
            .unwrap();
        (di, s0)
    };

    // Seal DocumentLossless against orig_hwp5, then mutate ONLY Section 1 paragraph 1!
    let mut modified = base_lossless.clone();
    seal_hwp5_document_lossless(&orig_hwp5, &mut modified).expect("seal hwp5");
    modified.document.sections[1].paragraphs[1] = Paragraph::from_text("섹션1 문단1 패치완료!");

    let (patched_hwp5, report) =
        patch_hwp5_in_place(&orig_hwp5, &modified).expect("patch_hwp5_in_place");

    assert!(report.docinfo_seal_verified);
    assert!(report.reused_streams.contains(&"/DocInfo".to_string()));
    assert!(
        report
            .reused_streams
            .contains(&"/BodyText/Section0".to_string())
    );
    assert_eq!(report.sections_reused, vec![0]);
    assert_eq!(report.sections_reencoded, vec![1]);
    // Inside Section1, paragraphs 0 and 2 were untouched (reused verbatim!) while paragraph 1 was re-encoded!
    assert_eq!(report.paragraphs_reused, 2);
    assert_eq!(report.paragraphs_reencoded, 1);
    assert!(
        report
            .patched_streams
            .contains(&"/BodyText/Section1".to_string())
    );
    assert!(
        report
            .preserved_aux_streams
            .contains(&"/CustomVendor/SealTag".to_string())
    );
    assert!(
        report
            .preserved_aux_streams
            .contains(&"/PrvImage".to_string())
    );
    assert!(
        report
            .preserved_aux_streams
            .contains(&"/Scripts/DefaultJScript".to_string())
    );
    assert!(
        report
            .preserved_aux_streams
            .contains(&"/DocOptions/_LinkDoc".to_string())
    );
    assert!(
        report
            .preserved_aux_streams
            .contains(&"/\x05HwpSummaryInformation".to_string())
    );

    // Verify compressed bytes of /DocInfo & /BodyText/Section0 & Root CLSID & aux streams are BIT-IDENTICAL!
    let mut patched_cfb = cfb::CompoundFile::open(Cursor::new(&patched_hwp5)).unwrap();
    assert_eq!(
        patched_cfb.root_entry().clsid().to_bytes_le(),
        custom_clsid,
        "Root Entry CLSID must be preserved verbatim"
    );
    let mut new_di = Vec::new();
    patched_cfb
        .open_stream("/DocInfo")
        .unwrap()
        .read_to_end(&mut new_di)
        .unwrap();
    assert_eq!(new_di, orig_docinfo_wire, "/DocInfo must be bit-identical");

    let mut new_s0 = Vec::new();
    patched_cfb
        .open_stream("/BodyText/Section0")
        .unwrap()
        .read_to_end(&mut new_s0)
        .unwrap();
    assert_eq!(
        new_s0, orig_sec0_wire,
        "/BodyText/Section0 must be bit-identical"
    );

    let mut aux = Vec::new();
    patched_cfb
        .open_stream("/CustomVendor/SealTag")
        .unwrap()
        .read_to_end(&mut aux)
        .unwrap();
    assert_eq!(aux, b"VENDOR-AUX-BYTES-99");

    // Round-trip parse the patched HWP5!
    let parsed = parse_bytes(&patched_hwp5).expect("parse patched HWP5");
    assert_eq!(parsed.sections.len(), 2);
    assert!(
        parsed.sections[0].paragraphs[0]
            .plain_text()
            .contains("섹션0 문단0 원본")
    );
    assert!(
        parsed.sections[1].paragraphs[0]
            .plain_text()
            .contains("섹션1 문단0 원본")
    );
    assert!(
        parsed.sections[1].paragraphs[1]
            .plain_text()
            .contains("섹션1 문단1 패치완료!")
    );
    assert!(
        parsed.sections[1].paragraphs[2]
            .plain_text()
            .contains("섹션1 문단2 유지됨")
    );
}

#[test]
fn test_hwp5_surgical_bindata_insertion_patches_id_mappings_and_bin_data() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![Paragraph::from_text("BinData 삽입 테스트")];
    let mut lossless = DocumentLossless::from_document(doc);
    let orig_hwp5 = serialize_hwp5_lossless(&lossless, &Hwp5SerializeOptions::default()).unwrap();
    seal_hwp5_document_lossless(&orig_hwp5, &mut lossless).unwrap();

    let plan = Hwp5PatchPlan {
        bin_data_patches: vec![Hwp5BinDataPatch {
            storage_id: None,
            extension: "png".to_string(),
            bytes: sample_png_bytes(0xCC),
            compress: Some(false),
        }],
        replace_summary_info: Some(SummaryInformation {
            title: "패치된 요약 제목".to_string(),
            author: "테스터".to_string(),
            ..SummaryInformation::default()
        }),
        ..Hwp5PatchPlan::default()
    };

    let (patched, report) = patch_hwp5_with_plan(&orig_hwp5, &lossless, &plan).unwrap();
    assert_eq!(report.bin_data_added, 1);
    assert!(report.patched_streams.contains(&"/DocInfo".to_string()));
    assert!(
        report
            .reused_streams
            .contains(&"/BodyText/Section0".to_string())
    );

    // Inspect /DocInfo to verify ID_MAPPINGS[0] == 1 and BIN_DATA (0x12) was spliced!
    let mut cfb = cfb::CompoundFile::open(Cursor::new(&patched)).unwrap();
    assert!(cfb.exists("/BinData/BIN0001.png"));
    let mut di_wire = Vec::new();
    cfb.open_stream("/DocInfo")
        .unwrap()
        .read_to_end(&mut di_wire)
        .unwrap();
    let mut dec = DeflateDecoder::new(di_wire.as_slice());
    let mut di_raw = Vec::new();
    dec.read_to_end(&mut di_raw).unwrap();

    let mut recs = Vec::new();
    let mut pos = 0;
    while pos < di_raw.len() {
        let (r, n) = RawRecord::decode_from(&di_raw[pos..]).unwrap();
        recs.push(r);
        pos += n;
    }
    let id_map = recs.iter().find(|r| r.tag_id == tags::ID_MAPPINGS).unwrap();
    let bin_cnt = i32::from_le_bytes([
        id_map.data[0],
        id_map.data[1],
        id_map.data[2],
        id_map.data[3],
    ]);
    assert_eq!(bin_cnt, 1, "ID_MAPPINGS[0] must be incremented to 1");
    assert_eq!(
        recs.iter().filter(|r| r.tag_id == tags::BIN_DATA).count(),
        1,
        "BIN_DATA record must be spliced into DocInfo"
    );

    // Must parse cleanly back!
    let parsed = parse_bytes(&patched).expect("parse HWP5 after BinData patch");
    assert_eq!(parsed.summary.title, "패치된 요약 제목");
    assert_eq!(parsed.doc_info.bin_data.len(), 1);
}

#[test]
fn test_encrypted_hwpx_aes256_and_aes128_roundtrip_and_wrong_password() {
    let doc = Document::sample_demo();
    let seed = [0x42u8; 32];

    for (cipher, kdf) in [
        (CipherAlgorithm::Aes256Cbc, KdfHash::Sha256),
        (CipherAlgorithm::Aes128Cbc, KdfHash::Sha1),
        (CipherAlgorithm::Aes128Cbc, KdfHash::Sha256),
    ] {
        let opts = EncryptOptions {
            cipher,
            kdf_hash: kdf,
            iterations: 128,
            compress: true,
            deterministic_seed: Some(seed),
            ..EncryptOptions::default()
        };
        let enc1 = serialize_hwpx_encrypted(&doc, "secret-hwpx-2026!", &opts)
            .expect("serialize_hwpx_encrypted");
        let enc2 = serialize_hwpx_encrypted(&doc, "secret-hwpx-2026!", &opts)
            .expect("deterministic repeat");
        assert_eq!(enc1, enc2, "seeded encrypted HWPX must be deterministic");

        // Verify mimetype is uncompressed first & META-INF/manifest.xml declares encryption
        let mut arc = ZipArchive::new(Cursor::new(&enc1)).unwrap();
        {
            let first = arc.by_index(0).unwrap();
            assert_eq!(first.name().unwrap(), "mimetype");
            assert_eq!(first.compression(), CompressionMethod::Stored);
        }
        let mut manifest = String::new();
        arc.by_name("META-INF/manifest.xml")
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        assert!(crate::parser::hwpx::crypto::is_manifest_encrypted(
            &manifest
        ));

        // Round-trip decrypt with right password!
        let decrypted = parse_hwpx_with_password(&enc1, Some("secret-hwpx-2026!"))
            .expect("parse_hwpx_with_password must succeed with right password");
        let joined: String = decrypted.sections[0]
            .paragraphs
            .iter()
            .map(Paragraph::plain_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("공공 문서 표준 보고서"),
            "decrypted HWPX text mismatch: {joined:?}"
        );

        // Wrong password must fail cleanly!
        let wrong = parse_hwpx_with_password(&enc1, Some("wrong-password-999"));
        assert!(
            wrong.is_err(),
            "parse_hwpx_with_password must reject wrong password for {cipher:?}/{kdf:?}"
        );
    }
}

#[test]
fn test_encrypted_hwp5_v4_aes256_and_aes128_roundtrip_and_wrong_password() {
    let doc = Document::sample_demo();
    let seed = [0x77u8; 32];

    for (cipher, kdf) in [
        (CipherAlgorithm::Aes256Cbc, KdfHash::Sha256),
        (CipherAlgorithm::Aes128Cbc, KdfHash::Sha1),
        (CipherAlgorithm::Aes128Cbc, KdfHash::Sha256),
    ] {
        let opts = EncryptOptions {
            cipher,
            kdf_hash: kdf,
            iterations: 128,
            compress: true,
            deterministic_seed: Some(seed),
            ..EncryptOptions::default()
        };
        let enc1 = serialize_hwp5_encrypted(&doc, "한글암호-2026!", &opts)
            .expect("serialize_hwp5_encrypted");
        let enc2 =
            serialize_hwp5_encrypted(&doc, "한글암호-2026!", &opts).expect("deterministic repeat");
        assert_eq!(enc1, enc2, "seeded encrypted HWP5 must be deterministic");

        // Round-trip decrypt with right password!
        let decrypted = parse_hwp5_with_password(&enc1, Some("한글암호-2026!"))
            .expect("parse_hwp5_with_password must succeed with right password");
        let joined: String = decrypted.sections[0]
            .paragraphs
            .iter()
            .map(Paragraph::plain_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("공공 문서 표준 보고서"),
            "decrypted HWP5 text mismatch: {joined:?}"
        );

        // Wrong password must return explicit WrongPassword error!
        let err = parse_hwp5_with_password(&enc1, Some("wrong-pw"))
            .expect_err("parse_hwp5_with_password must reject wrong password");
        let msg = format!("{err}");
        assert!(
            msg.contains("WrongPassword") || msg.to_ascii_lowercase().contains("password"),
            "expected WrongPassword error, got: {msg}"
        );
    }
}

#[test]
fn test_encoder_matrix_all_14_constructs_across_hwp5_hwpx_hml() {
    let report = verify_encoder_matrix().expect("verify_encoder_matrix");
    assert_eq!(report.rows.len(), ConstructKind::ALL.len());
    assert_eq!(report.hwp5_wire_count, ConstructKind::ALL.len());
    assert_eq!(report.hwpx_wire_count, ConstructKind::ALL.len());
    assert_eq!(report.hml_parse_count, ConstructKind::ALL.len());
    assert!(
        report.all_serialized_and_parsed,
        "Encoder matrix failures: {:#?}",
        report.rows
    );

    // Verify ContentLossReport safe-save analysis
    let showcase = build_encoder_matrix_document();
    let hwp3_loss = analyze_content_loss(&showcase, SerializeFormat::Hwp3);
    assert!(hwp3_loss.blocking);
    assert!(!hwp3_loss.is_lossless());
    let hwpx_loss = analyze_content_loss(&showcase, SerializeFormat::Hwpx);
    assert!(!hwpx_loss.blocking);
}

#[test]
fn test_patch_module_wasm_safe_zero_system_time() {
    for path in [
        "src/serializer/patch/mod.rs",
        "src/serializer/patch/hwpx_patch.rs",
        "src/serializer/patch/hwp5_patch.rs",
        "src/serializer/patch/crypto_write.rs",
        "src/serializer/patch/encoder_matrix.rs",
    ] {
        let src = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
        for (idx, line) in src.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            assert!(
                !code.contains("SystemTime::now"),
                "{path}:{} must not call SystemTime::now()",
                idx + 1
            );
        }
    }
}

#[test]
fn test_hwpx_patch_real_sample_roundtrip_if_present() {
    // Also exercise surgical patching on a multi-table, multi-paragraph serialized HWPX fixture
    let mut doc = Document::new_blank();
    let tbl = Table::new_grid(1, 3, 2, HwpUnit::from_mm(120.0));
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("첫 번째 문단"),
        Paragraph::with_table(tbl),
        Paragraph::from_text("마지막 문단"),
    ];
    let hwpx = serialize_hwpx_lossless(
        &DocumentLossless::from_document(doc),
        &HwpxSerializeOptions::default(),
    )
    .unwrap();
    let plan = HwpxPatchPlan::new()
        .replace_paragraph(0, 0, "수정된 첫 번째 문단")
        .replace_table_cell(0, 0, 2, 1, "셀 값 패치");
    let (patched, rep) = patch_hwpx_in_place(&hwpx, &plan).unwrap();
    assert_eq!(rep.paragraphs_patched, 1);
    assert_eq!(rep.table_cells_patched, 1);
    assert!(check_hwpx_package(&patched).ok);
    let parsed = parse_bytes(&patched).unwrap();
    assert!(
        parsed.sections[0].paragraphs[0]
            .plain_text()
            .contains("수정된 첫 번째 문단")
    );
    let tbl_out = parsed.sections[0].paragraphs[1].tables().next().unwrap();
    assert!(
        tbl_out
            .cell(2, 1)
            .unwrap()
            .plain_text()
            .contains("셀 값 패치")
    );

    // If black-box .hwpx samples are available locally on the test runner, verify
    // surgical patching preserves every untouched entry bit-for-bit on real Hancom files too.
    if let Some(sample_dir) = std::env::var_os("HWP2X_SAMPLES_DIR")
        .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_dir())
        && let Ok(entries) = std::fs::read_dir(&sample_dir)
    {
        let mut tested = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("hwpx") {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            // Only patch unencrypted real HWPX packages that pass baseline check
            let base_check = check_hwpx_package(&bytes);
            if !base_check.mimetype_valid || !base_check.container_valid {
                continue;
            }
            let orig_snap = snapshot_zip_raw_entries(&bytes);
            let plan = HwpxPatchPlan::new().with_metadata(HwpxMetadataPatch {
                subject: Some("hwp2x-surgical-test".to_string()),
                ..HwpxMetadataPatch::default()
            });
            if let Ok((patched_real, real_rep)) = patch_hwpx_in_place(&bytes, &plan) {
                let new_snap = snapshot_zip_raw_entries(&patched_real);
                for raw_name in &real_rep.raw_copied_entries {
                    assert_eq!(
                        orig_snap.get(raw_name),
                        new_snap.get(raw_name),
                        "real sample {:?} untouched entry '{}' must be bit-identical",
                        path.file_name(),
                        raw_name
                    );
                }
                assert!(check_hwpx_package(&patched_real).mimetype_valid);
                tested += 1;
                if tested >= 3 {
                    break;
                }
            }
        }
    }
}

#[test]
fn test_hwpx_patch_zip_slip_and_bounds_fail_closed() {
    let hwpx = build_synthetic_rich_hwpx();

    // Reject path traversal in BinData & custom entries
    let slip_bin = HwpxPatchPlan::new().upsert_bin_data("../evil.png", vec![1, 2, 3], None);
    assert!(patch_hwpx_in_place(&hwpx, &slip_bin).is_err());

    let slip_custom =
        HwpxPatchPlan::new().inject_custom_entry("Contents/../../escape.xml", vec![0], false);
    assert!(patch_hwpx_in_place(&hwpx, &slip_custom).is_err());

    // Reject out-of-range section / paragraph / cell
    let bad_sec = HwpxPatchPlan::new().replace_paragraph(99, 0, "nope");
    assert!(patch_hwpx_in_place(&hwpx, &bad_sec).is_err());

    let bad_para = HwpxPatchPlan::new().replace_paragraph(0, 999, "nope");
    assert!(patch_hwpx_in_place(&hwpx, &bad_para).is_err());

    let bad_cell = HwpxPatchPlan::new().replace_table_cell(0, 0, 99, 99, "nope");
    assert!(patch_hwpx_in_place(&hwpx, &bad_cell).is_err());
}

#[test]
fn test_hwp5_unsealed_selective_section_reuse_and_bindata_replacement() {
    let mut doc = Document::new_blank();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: sample_png_bytes(0x11),
    });
    doc.sections[0].paragraphs = vec![Paragraph::from_text("섹션0 불변")];
    let mut s1 = Section::new(1);
    s1.paragraphs = vec![Paragraph::from_text("섹션1 원본")];
    doc.sections.push(s1);

    let base_lossless = DocumentLossless::from_document(doc);
    let orig_hwp5 =
        serialize_hwp5_lossless(&base_lossless, &Hwp5SerializeOptions::default()).unwrap();

    // Mutate ONLY section 1 WITHOUT sealing, plus replace existing BIN0001.png!
    let mut modified = base_lossless.clone();
    modified.document.sections[1].paragraphs[0] = Paragraph::from_text("섹션1 비봉인 수정");

    let plan = Hwp5PatchPlan {
        bin_data_patches: vec![Hwp5BinDataPatch {
            storage_id: Some(1),
            extension: "png".to_string(),
            bytes: sample_png_bytes(0xEE),
            compress: Some(false),
        }],
        ..Hwp5PatchPlan::default()
    };

    let (patched, report) = patch_hwp5_with_plan(&orig_hwp5, &modified, &plan).unwrap();
    assert_eq!(report.sections_reused, vec![0]);
    assert_eq!(report.sections_reencoded, vec![1]);
    assert_eq!(report.bin_data_replaced, 1);
    assert_eq!(report.bin_data_added, 0);
    assert!(report.reused_streams.contains(&"/DocInfo".to_string()));
    assert!(
        report
            .reused_streams
            .contains(&"/BodyText/Section0".to_string())
    );

    let parsed = parse_bytes(&patched).unwrap();
    assert!(
        parsed.sections[0].paragraphs[0]
            .plain_text()
            .contains("섹션0 불변")
    );
    assert!(
        parsed.sections[1].paragraphs[0]
            .plain_text()
            .contains("섹션1 비봉인 수정")
    );
}

#[test]
fn test_encrypted_writers_no_plaintext_leak_and_lossless_variants() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![Paragraph::from_text("TOP_SECRET_MARKER_XYZ_98765")];
    let lossless = DocumentLossless::from_document(doc);
    let opts = EncryptOptions::deterministic_test([0xABu8; 32]);

    // Empty password must be rejected
    assert!(serialize_hwpx_encrypted(&lossless.document, "", &opts).is_err());
    assert!(serialize_hwp5_encrypted(&lossless.document, "", &opts).is_err());

    // Encrypted HWPX lossless must not leak plaintext marker anywhere in raw archive bytes
    let enc_hwpx = serialize_hwpx_lossless_encrypted(&lossless, "pw-strong", &opts).unwrap();
    assert!(
        !enc_hwpx
            .windows(b"TOP_SECRET_MARKER_XYZ_98765".len())
            .any(|w| w == b"TOP_SECRET_MARKER_XYZ_98765"),
        "Encrypted HWPX must not contain plaintext marker"
    );
    let dec_hwpx = parse_hwpx_with_password(&enc_hwpx, Some("pw-strong")).unwrap();
    assert!(
        dec_hwpx.sections[0].paragraphs[0]
            .plain_text()
            .contains("TOP_SECRET_MARKER_XYZ_98765")
    );

    // Encrypted HWP5 lossless (uncompressed mode too) must not leak UTF-16LE plaintext marker
    let mut opts_uncomp = opts.clone();
    opts_uncomp.compress = false;
    let enc_hwp5 = serialize_hwp5_lossless_encrypted(&lossless, "pw-strong", &opts_uncomp).unwrap();
    let marker_u16 = crate::serializer::hwp5::encode_utf16le("TOP_SECRET_MARKER_XYZ_98765");
    assert!(
        !enc_hwp5
            .windows(marker_u16.len())
            .any(|w| w == marker_u16.as_slice()),
        "Encrypted HWP5 must not contain UTF-16LE plaintext marker"
    );
    let dec_hwp5 = parse_hwp5_with_password(&enc_hwp5, Some("pw-strong")).unwrap();
    assert!(
        dec_hwp5.sections[0].paragraphs[0]
            .plain_text()
            .contains("TOP_SECRET_MARKER_XYZ_98765")
    );
}

#[test]
fn test_image_watermark_lowering_helper_roundtrip() {
    let mut doc = Document::new_blank();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: sample_png_bytes(0x7F),
    });
    let mut lossless = DocumentLossless::from_document(doc);
    attach_watermark_to_lossless(
        &mut lossless,
        0,
        crate::model::WatermarkSpec::Image {
            bin_data_id: 1,
            mode: crate::model::ImageFillMode::Center,
            brightness: 20,
            contrast: -10,
            alpha: 64,
            behind_text: true,
        },
    );
    let hwpx = serialize_hwpx_lossless(&lossless, &HwpxSerializeOptions::default()).unwrap();
    assert!(check_hwpx_package(&hwpx).ok);
    let hwp5 = serialize_hwp5_lossless(&lossless, &Hwp5SerializeOptions::default()).unwrap();
    assert!(parse_bytes(&hwp5).is_ok());
    assert!(parse_bytes(&hwpx).is_ok());
}
