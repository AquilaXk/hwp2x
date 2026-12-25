use super::*;
use crate::model::{
    ApplyPageTarget, BinDataItem, BinDataType, BorderFill, BulletDef, CharShape, ChartKind,
    ChartObject, ChartSeries, CompatibleDocument, CompatibleTargetProgram, DocProperties, Document,
    DocumentLossless, EmfObject, EquationObject, FieldControl, FieldKind, FontFace, FootnoteObject,
    ForbiddenChar, HeaderFooter, InlineControl, LayoutCompatibility, LineSeg, MasterPage,
    MemoShape, NumberingDef, Paragraph, PictureObject, RangeTag, RichBinDataItem, RichPageDef, Run,
    Section, ShapeKind, ShapeObject, StyleDef, TabDef, Table, TextBoxObject, TextWrapMode,
    TrackChange, TrackChangeAuthor, TrackChangeConfig, TrackChangeKind, UnderlineKind,
};
use crate::parser::hwp5::record::RecordCursor;
use crate::serializer::hwp5::tags;
use crate::units::{ColorRef, HwpUnit};
use std::io::{Cursor, Read, Write};
use zip::ZipArchive;

/// Construct a rich multi-section document exercising every AST feature (styles, tables with
/// formulas & nested tables, equations, pictures, shapes, textboxes, footnotes/endnotes,
/// fields, charts, EMF, headers/footers, master pages, line_segs, and duplicate BinData).
fn build_rich_test_document() -> Document {
    let mut doc = Document::sample_demo();
    doc.summary.subject = "Wave 15 Serializer Pro Verification".to_string();
    doc.summary.keywords = "h2ast,streaming-zip,record-builder,bundle".to_string();

    // Add extra font (one used, one unused for font inventory testing).
    doc.doc_info.fonts.push(FontFace::new(2, "나눔고딕"));
    doc.doc_info.fonts.push(FontFace::new(3, "미사용폰트"));

    let accent_cs = doc.doc_info.push_char_shape(CharShape {
        font_ids: [2, 2, 2, 2, 2, 2, 2],
        base_size: HwpUnit::from_pt(12.5),
        bold: true,
        italic: true,
        underline: UnderlineKind::Bottom,
        strikeout: true,
        text_color: ColorRef::rgb(180, 32, 48),
        shade_color: Some(ColorRef::rgb(255, 248, 220)),
        ..CharShape::default()
    });

    // Add 3 binary assets where id=1 and id=3 have identical PNG payloads (dedup test!).
    let png_blob = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
    ];
    let emf_blob = b"EMF_SYNTHETIC_BINARY_PAYLOAD_0123456789".to_vec();
    doc.doc_info.bin_data = vec![
        BinDataItem {
            id: 1,
            name: "BIN0001.png".to_string(),
            ext: "PNG".to_string(),
            data: png_blob.clone(),
        },
        BinDataItem {
            id: 2,
            name: "BIN0002.emf".to_string(),
            ext: "emf".to_string(),
            data: emf_blob,
        },
        BinDataItem {
            id: 3,
            name: "BIN0003_duplicate.png".to_string(),
            ext: ".png".to_string(),
            data: png_blob,
        },
    ];

    // Add picture, EMF, shape, textbox, footnote, endnote, chart, breaks, and line_segs to sec 0.
    let sec0 = &mut doc.sections[0];
    sec0.master_pages.push(MasterPage {
        target: ApplyPageTarget::Odd,
        overlap: true,
        is_extension: false,
        paragraphs: vec![Paragraph::from_text("Master Page Background")],
    });

    let mut rich_para = Paragraph {
        id: 42,
        para_shape_id: 1,
        style_id: 0,
        page_break: false,
        column_break: false,
        runs: vec![
            Run::text(accent_cs, "강조 텍스트 "),
            Run::control(accent_cs, InlineControl::Tab),
            Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: 1,
                    width: HwpUnit::from_mm(50.0),
                    height: HwpUnit::from_mm(30.0),
                    treat_as_char: true,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    alt_text: "Sample PNG".to_string(),
                }),
            ),
            Run::control(
                0,
                InlineControl::Emf(EmfObject {
                    bin_item_id: 2,
                    width: HwpUnit::from_mm(25.0),
                    height: HwpUnit::from_mm(15.0),
                }),
            ),
            Run::control(
                0,
                InlineControl::Footnote(Box::new(FootnoteObject {
                    number: 1,
                    is_endnote: false,
                    paragraphs: vec![Paragraph::styled_text(0, accent_cs, "각주 설명 본문")],
                })),
            ),
            Run::control(
                0,
                InlineControl::Footnote(Box::new(FootnoteObject {
                    number: 1,
                    is_endnote: true,
                    paragraphs: vec![Paragraph::from_text("미주 참고 문헌")],
                })),
            ),
            Run::control(
                0,
                InlineControl::Shape(Box::new(ShapeObject {
                    kind: ShapeKind::Polygon,
                    width: HwpUnit::from_mm(30.0),
                    height: HwpUnit::from_mm(20.0),
                    fill_color: Some(ColorRef::rgb(220, 235, 250)),
                    points: vec![
                        (HwpUnit::ZERO, HwpUnit::ZERO),
                        (HwpUnit::from_mm(30.0), HwpUnit::ZERO),
                        (HwpUnit::from_mm(15.0), HwpUnit::from_mm(20.0)),
                    ],
                    paragraphs: vec![Paragraph::from_text("도형 내부 텍스트")],
                    ..ShapeObject::default()
                })),
            ),
            Run::control(
                0,
                InlineControl::TextBox(Box::new(TextBoxObject {
                    width: HwpUnit::from_mm(45.0),
                    height: HwpUnit::from_mm(18.0),
                    border_fill_id: 1,
                    treat_as_char: false,
                    wrap_mode: TextWrapMode::Square,
                    paragraphs: vec![Paragraph::from_text("글상자 내용")],
                })),
            ),
            Run::control(
                0,
                InlineControl::Chart(Box::new(ChartObject {
                    title: "분기 매출".to_string(),
                    kind: ChartKind::Column,
                    categories: vec!["Q1".into(), "Q2".into(), "Q3".into()],
                    series: vec![ChartSeries {
                        name: "2026".into(),
                        values: vec![12.5, -3.25, 48.75],
                        color: Some(ColorRef::rgb(40, 110, 200)),
                    }],
                    width: HwpUnit::from_mm(80.0),
                    height: HwpUnit::from_mm(50.0),
                })),
            ),
            Run::control(
                0,
                InlineControl::Field(FieldControl {
                    kind: FieldKind::Hyperlink,
                    name: "link1".into(),
                    command: "https://example.org".into(),
                    instruction: String::new(),
                    text: "Example Link".into(),
                }),
            ),
            Run::control(0, InlineControl::LineBreak),
            Run::control(0, InlineControl::ColumnBreak),
            Run::control(0, InlineControl::PageBreak),
        ],
        line_segs: vec![LineSeg {
            text_start_pos: 0,
            vpos: HwpUnit::new(0),
            line_height: HwpUnit::from_pt(14.0),
            text_height: HwpUnit::from_pt(10.0),
            baseline_distance: HwpUnit::from_pt(8.5),
            line_spacing: HwpUnit::from_pt(4.0),
            column_start_x: HwpUnit::ZERO,
            segment_width: HwpUnit::from_mm(150.0),
            flags: LineSeg::FLAG_FIRST_LINE_OF_PARA | LineSeg::FLAG_LAST_LINE_OF_PARA,
        }],
    };
    rich_para.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 3,
            width: HwpUnit::from_mm(20.0),
            height: HwpUnit::from_mm(20.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::Tight,
            alt_text: "Duplicate PNG ref".to_string(),
        }),
    ));
    sec0.paragraphs.push(rich_para);

    // Add second landscape section with nested table.
    let mut sec1 = Section::new(1);
    sec1.page_def.landscape = true;
    sec1.headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Even,
        paragraphs: vec![Paragraph::from_text("Section 2 Header")],
    });
    let mut outer_tbl = Table::new_grid(2, 2, 2, HwpUnit::from_mm(120.0));
    let nested_tbl = Table::new_grid(3, 1, 2, HwpUnit::from_mm(50.0));
    if let Some(cell) = outer_tbl.cell_mut(1, 1) {
        cell.paragraphs.push(Paragraph::with_table(nested_tbl));
    }
    sec1.paragraphs.push(Paragraph::with_table(outer_tbl));
    sec1.paragraphs
        .push(Paragraph::with_equation(EquationObject::new(
            "int_{0}^{inf} e^{-x^2} dx = {sqrt{pi}} over 2",
        )));
    doc.sections.push(sec1);

    doc
}

// ── 1. H2AST Binary Codec Tests ──────────────────────────────────────────────

#[test]
fn h2ast_lossless_roundtrip_and_compactness_vs_json() {
    let doc = build_rich_test_document();
    let json_bytes = serde_json::to_vec(&doc).expect("json serialize");

    let raw_bin = encode_ast_binary(&doc).expect("h2ast raw encode");
    let raw_bin_2 = encode_ast_binary(&doc).expect("h2ast raw encode deterministic");
    assert_eq!(
        raw_bin, raw_bin_2,
        "H2AST encoding must be byte-deterministic"
    );

    let compressed_bin = encode_ast_binary_with_options(&doc, &H2astOptions { compress: true })
        .expect("h2ast compressed encode");

    // Verify header & integrity inspection.
    let hdr_raw = inspect_ast_binary(&raw_bin).expect("inspect raw");
    assert_eq!(hdr_raw.magic, H2AST_MAGIC);
    assert_eq!(hdr_raw.version, H2AST_SCHEMA_VERSION);
    assert!(!hdr_raw.is_compressed());
    assert!(hdr_raw.string_count > 20);

    let hdr_cmp = inspect_ast_binary(&compressed_bin).expect("inspect compressed");
    assert!(hdr_cmp.is_compressed());
    assert_eq!(hdr_cmp.string_count, hdr_raw.string_count);

    // Compactness guarantee: raw H2AST must be significantly smaller than JSON!
    assert!(
        raw_bin.len() * 2 < json_bytes.len(),
        "Expected raw H2AST ({} B) to be < 50% of JSON ({} B)",
        raw_bin.len(),
        json_bytes.len()
    );
    assert!(
        compressed_bin.len() < raw_bin.len(),
        "Expected compressed H2AST ({} B) < raw H2AST ({} B)",
        compressed_bin.len(),
        raw_bin.len()
    );

    // Lossless round-trip check (both raw and compressed).
    let decoded_raw = decode_ast_binary(&raw_bin).expect("decode raw");
    let decoded_cmp = decode_ast_binary(&compressed_bin).expect("decode compressed");

    let expected_json = serde_json::to_value(&doc).expect("orig json value");
    assert_eq!(
        serde_json::to_value(&decoded_raw).expect("decoded raw json"),
        expected_json,
        "raw H2AST round-trip must be 100% lossless"
    );
    assert_eq!(
        serde_json::to_value(&decoded_cmp).expect("decoded cmp json"),
        expected_json,
        "compressed H2AST round-trip must be 100% lossless"
    );
}

#[test]
fn h2ast_document_lossless_roundtrip() {
    let lossless = DocumentLossless::from_document(build_rich_test_document());
    let bin =
        encode_value_binary(&lossless, &H2astOptions::default()).expect("encode DocumentLossless");
    let decoded: DocumentLossless = decode_value_binary(&bin).expect("decode DocumentLossless");
    assert_eq!(
        serde_json::to_value(&decoded).expect("decoded"),
        serde_json::to_value(&lossless).expect("expected")
    );
}

#[test]
fn h2ast_rejects_crc32_corruption_and_malformed_fuzz_payloads() {
    let doc = Document::sample_demo();
    let valid = encode_ast_binary(&doc).expect("encode");

    // 1. Short / empty buffers
    for len in 0..12 {
        assert!(decode_ast_binary(&valid[..len]).is_err());
    }

    // 2. Single-bit flip across header, body, and CRC32 trailer
    let sample_offsets = [
        0,
        4,
        6,
        8,
        valid.len() / 2,
        valid.len() - 5,
        valid.len() - 1,
    ];
    for off in sample_offsets {
        let mut corrupted = valid.clone();
        corrupted[off] ^= 0x01;
        let err = decode_ast_binary(&corrupted).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("CRC32")
                || msg.contains("magic")
                || msg.contains("version")
                || msg.contains("flags"),
            "unexpected error at offset {off}: {msg}"
        );
    }

    // Helper to build a validly CRC-signed adversarial H2AST frame.
    let sign_frame = |version: u16, flags: u16, body: &[u8]| -> Vec<u8> {
        let mut frame = Vec::new();
        frame.extend_from_slice(&H2AST_MAGIC);
        frame.extend_from_slice(&version.to_le_bytes());
        frame.extend_from_slice(&flags.to_le_bytes());
        frame.extend_from_slice(body);
        let crc = crc32_ieee(&frame);
        frame.extend_from_slice(&crc.to_le_bytes());
        frame
    };

    // 3. Bad schema version & unknown flags
    assert!(decode_ast_binary(&sign_frame(99, 0, &[0])).is_err());
    assert!(decode_ast_binary(&sign_frame(1, 0x0080, &[0])).is_err());

    // 4. Malicious string table count (huge varint, truncated table)
    assert!(decode_ast_binary(&sign_frame(1, 0, &[0xFF, 0xFF, 0xFF, 0xFF, 0x0F])).is_err());

    // 5. Invalid UTF-8 inside string table
    assert!(decode_ast_binary(&sign_frame(1, 0, &[1, 2, 0xFF, 0xFE])).is_err());

    // 6. Overlong (>10-byte) LEB128 varint
    assert!(decode_ast_binary(&sign_frame(1, 0, &[0x80; 12])).is_err());

    // 7. Trailing garbage bytes appended to body and re-signed
    let mut body_with_garbage = valid[8..valid.len() - 4].to_vec();
    body_with_garbage.push(0xAA);
    let err = decode_ast_binary(&sign_frame(1, 0, &body_with_garbage)).unwrap_err();
    assert!(err.to_string().contains("trailing garbage"));

    // 8. Corrupt deflate stream with FLAG_DEFLATE set
    assert!(
        decode_ast_binary(&sign_frame(
            1,
            H2AST_FLAG_DEFLATE,
            &[0xFF, 0x00, 0xAA, 0x55]
        ))
        .is_err()
    );

    // 9. Deterministic PRNG fuzz corpus (500 mutated / signed payloads must never panic)
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for i in 0..500 {
        let len = (next_u64() as usize) % 256;
        let mut body = vec![0u8; len];
        for b in &mut body {
            *b = (next_u64() & 0xFF) as u8;
        }
        let flags = if i % 4 == 0 { H2AST_FLAG_DEFLATE } else { 0 };
        let frame = sign_frame(H2AST_SCHEMA_VERSION, flags, &body);
        let _ = decode_ast_binary(&frame);
    }
}

// ── 2. StreamingZipWriter Tests ──────────────────────────────────────────────

#[test]
fn streaming_zip_stored_deflate_chunked_and_deterministic_timestamp() {
    let build_archive = || -> (Vec<u8>, ZipArchiveSummary) {
        let mut zw = StreamingZipWriter::new(Vec::new());

        // Entry 0: Stored mimetype without Data Descriptor (must sit at exact offset 30!)
        let mime = b"application/hwp+zip";
        let mime_stats = zw.write_stored_entry("mimetype", mime).expect("mimetype");
        assert_eq!(mime_stats.local_header_offset, 0);
        assert_eq!(mime_stats.method, ZipCompression::Stored);

        // Entry 1: Streaming Deflate in 4 KiB chunks (256 KiB total repetitive text)
        let mut big_payload = Vec::with_capacity(256 * 1024);
        for i in 0..4096u32 {
            big_payload.extend_from_slice(
                format!("line-{i:04}: clean-room deterministic streaming zip payload!\n")
                    .as_bytes(),
            );
        }
        let mut entry = zw
            .start_entry("Contents/section0.xml", ZipCompression::Deflate)
            .expect("start deflate");
        for chunk in big_payload.chunks(4096) {
            entry.write_all(chunk).expect("chunk write");
        }
        let stats = entry.finish().expect("finish deflate");
        assert_eq!(stats.uncompressed_size, big_payload.len() as u64);
        assert!(
            stats.compressed_size < stats.uncompressed_size / 5,
            "expected high compression ratio"
        );

        // Entry 2: Streaming Stored via reader + UTF-8 Korean filename
        let utf8_content = "한글 UTF-8 스트리밍 저장 테스트".as_bytes();
        let mut reader = Cursor::new(utf8_content);
        zw.write_entry_from_reader("문서/한글.txt", ZipCompression::Stored, &mut reader)
            .expect("reader stored");

        // Entry 3: Empty Deflate entry
        zw.write_deflate_entry("empty.txt", b"").expect("empty");

        zw.finish().expect("finish zip")
    };

    let (bytes1, summary1) = build_archive();
    let (bytes2, summary2) = build_archive();
    assert_eq!(
        bytes1, bytes2,
        "StreamingZipWriter must be byte-deterministic"
    );
    assert_eq!(summary1, summary2);
    assert_eq!(summary1.entry_count, 4);
    assert!(!summary1.used_zip64);

    // OCF/HWPX invariant: `mimetype` name at byte 30 and payload immediately at byte 38.
    assert_eq!(&bytes1[30..38], b"mimetype");
    assert_eq!(&bytes1[38..38 + 19], b"application/hwp+zip");

    // Read back and verify every entry via `zip::ZipArchive`.
    let mut archive = ZipArchive::new(Cursor::new(&bytes1)).expect("open via zip crate");
    assert_eq!(archive.len(), 4);

    for i in 0..archive.len() {
        let f = archive.by_index(i).expect("entry");
        let dt = f.last_modified().expect("dos datetime");
        assert_eq!(
            (
                dt.year(),
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute(),
                dt.second()
            ),
            (1980, 1, 1, 0, 0, 0),
            "fixed deterministic DOS timestamp required"
        );
    }

    let mut read_mime = Vec::new();
    archive
        .by_name("mimetype")
        .expect("mimetype")
        .read_to_end(&mut read_mime)
        .expect("read");
    assert_eq!(read_mime, b"application/hwp+zip");

    let mut read_big = String::new();
    archive
        .by_name("Contents/section0.xml")
        .expect("section0")
        .read_to_string(&mut read_big)
        .expect("read big");
    assert!(read_big.starts_with("line-0000:"));
    assert!(read_big.contains("line-4095:"));

    let mut read_kr = String::new();
    archive
        .by_name("문서/한글.txt")
        .expect("korean path")
        .read_to_string(&mut read_kr)
        .expect("read kr");
    assert_eq!(read_kr, "한글 UTF-8 스트리밍 저장 테스트");

    let mut read_empty = Vec::new();
    archive
        .by_name("empty.txt")
        .expect("empty")
        .read_to_end(&mut read_empty)
        .expect("read empty");
    assert!(read_empty.is_empty());
}

#[test]
fn streaming_zip_zip64_forced_and_over_65535_entries() {
    // 1. Forced ZIP64 mode (both Stored and streaming Deflate with 24-byte ZIP64 Data Descriptor)
    let mut zw = StreamingZipWriter::with_options(
        Vec::new(),
        StreamingZipOptions {
            compression_level: 6,
            force_zip64: true,
        },
    );
    zw.write_stored_entry("stored.bin", b"zip64-stored-data")
        .expect("stored");
    zw.write_deflate_entry(
        "deflate.txt",
        &"zip64-deflate-block-".repeat(200).into_bytes(),
    )
    .expect("deflate");
    let (z64_bytes, z64_summary) = zw.finish().expect("finish zip64");
    assert!(z64_summary.used_zip64);
    // Verify ZIP64 EOCD (PK\x06\x06) and Locator (PK\x06\x07) signatures are present.
    assert!(z64_bytes.windows(4).any(|w| w == [0x50, 0x4B, 0x06, 0x06]));
    assert!(z64_bytes.windows(4).any(|w| w == [0x50, 0x4B, 0x06, 0x07]));

    let mut archive = ZipArchive::new(Cursor::new(&z64_bytes)).expect("read forced zip64");
    assert_eq!(archive.len(), 2);
    let mut out = String::new();
    archive
        .by_name("deflate.txt")
        .expect("deflate.txt")
        .read_to_string(&mut out)
        .expect("read");
    assert_eq!(out, "zip64-deflate-block-".repeat(200));

    // 2. Automatic ZIP64 triggered by > 65,535 entries (65,540 entries!)
    let mut many = StreamingZipWriter::new(Vec::new());
    let total_entries = 65_540usize;
    for i in 0..total_entries {
        let name = format!("f/{i:05}");
        let payload = if i == 0 || i == 32_768 || i == total_entries - 1 {
            format!("marker-{i}")
        } else {
            String::new()
        };
        many.write_stored_entry(&name, payload.as_bytes())
            .expect("write entry");
    }
    let (many_bytes, many_summary) = many.finish().expect("finish 65540");
    assert_eq!(many_summary.entry_count, total_entries);
    assert!(many_summary.used_zip64);

    let mut many_archive =
        ZipArchive::new(Cursor::new(&many_bytes)).expect("open 65540-entry ZIP64 archive");
    assert_eq!(many_archive.len(), total_entries);
    for idx in [0usize, 32_768, total_entries - 1] {
        let mut s = String::new();
        many_archive
            .by_name(&format!("f/{idx:05}"))
            .expect("find entry")
            .read_to_string(&mut s)
            .expect("read entry");
        assert_eq!(s, format!("marker-{idx}"));
    }
}

#[test]
fn streaming_zip_rejects_bad_paths_duplicates_and_aborted_entries() {
    let mut zw = StreamingZipWriter::new(Vec::new());
    assert!(zw.write_stored_entry("", b"x").is_err());
    assert!(zw.write_stored_entry("/abs.txt", b"x").is_err());
    assert!(zw.write_stored_entry("a\\b.txt", b"x").is_err());
    assert!(zw.write_stored_entry("a/../b.txt", b"x").is_err());
    zw.write_stored_entry("dup.txt", b"1").expect("first");
    assert!(zw.write_stored_entry("dup.txt", b"2").is_err());

    // Dropping an active ZipEntryWriter without calling finish() marks writer aborted.
    {
        let mut ew = zw
            .start_entry("unclosed.txt", ZipCompression::Deflate)
            .expect("start");
        ew.write_all(b"partial").expect("write");
    }
    assert!(zw.write_stored_entry("after.txt", b"x").is_err());
    assert!(zw.finish().is_err());
}

// ── 3. Hwp5RecordBuilder Tests ───────────────────────────────────────────────

#[test]
fn record_builder_extended_length_framing_and_level_guard() {
    let mut b = Hwp5RecordBuilder::new();

    // Strict guard rejects starting at level > 0.
    assert!(b.raw_record(tags::PARA_TEXT, 1, b"nope").is_err());

    // Level 0 with 4094-byte payload (just below 0xFFF -> standard 4-byte header).
    let payload_4094 = vec![0x41u8; 4094];
    b.record(tags::PARA_HEADER, 0, |w| {
        w.write_bytes(&payload_4094);
    })
    .expect("4094");
    assert_eq!(b.extended_length_count(), 0);
    assert_eq!(b.len(), 4 + 4094);

    // Illegal jump 0 -> 2 MUST be caught in Strict mode.
    assert!(b.raw_record(tags::PAGE_DEF, 2, &[0u8; 40]).is_err());
    // Out-of-range 10-bit tag_id or level MUST be rejected.
    assert!(b.raw_record(0x400, 0, b"").is_err());
    assert!(b.raw_record(tags::PARA_TEXT, 0x400, b"").is_err());

    // Level 1 with 4095-byte payload (exactly 0xFFF -> 8-byte extended header!).
    let payload_4095 = vec![0x42u8; 4095];
    let ckpt = b.checkpoint();
    b.record(tags::PARA_TEXT, 1, |w| {
        w.write_bytes(&payload_4095);
    })
    .expect("4095");
    assert_eq!(b.extended_length_count(), 1);
    assert_eq!(b.len() - ckpt, 8 + 4095);

    // Level 2 with 8192-byte payload via raw_record (also 0xFFF extended header!).
    let payload_8192 = vec![0x43u8; 8192];
    b.raw_record(tags::CTRL_DATA, 2, &payload_8192)
        .expect("8192");
    assert_eq!(b.extended_length_count(), 2);

    // Stepping back down from 2 -> 0 is legal, and 0 -> 1 is legal.
    b.raw_record(tags::PARA_HEADER, 0, &[1, 2, 3, 4])
        .expect("back to 0");
    b.raw_record(tags::PARA_CHAR_SHAPE, 1, &[0u8; 8])
        .expect("0 -> 1");

    // Verify RecordSeal on entire stream and on checkpoint range.
    let model_bytes = b"canonical-model-v1";
    let seal = b.seal_stream(model_bytes);
    assert!(seal.matches_model(model_bytes));
    assert!(!seal.matches_model(b"mutated-model"));

    let range_seal = b.seal_since(ckpt, b"slice-model").expect("seal_since");
    assert!(range_seal.matches_model(b"slice-model"));

    // Parse back every record with RecordCursor AND validate_hwp5_record_stream.
    let bytes = b.as_bytes();
    let summary = validate_hwp5_record_stream(bytes).expect("validate stream");
    assert_eq!(summary.record_count, 5);
    assert_eq!(summary.max_level, 2);
    assert_eq!(summary.extended_length_count, 2);
    assert_eq!(summary.sha256, b.sha256());

    let parsed: Vec<_> = RecordCursor::new(bytes).collect();
    assert_eq!(parsed.len(), 5);
    assert_eq!(
        (parsed[0].tag_id, parsed[0].level, parsed[0].data.len()),
        (tags::PARA_HEADER, 0, 4094)
    );
    assert_eq!(
        (parsed[1].tag_id, parsed[1].level, parsed[1].data.len()),
        (tags::PARA_TEXT, 1, 4095)
    );
    assert_eq!(parsed[1].data, payload_4095.as_slice());
    assert_eq!(
        (parsed[2].tag_id, parsed[2].level, parsed[2].data.len()),
        (tags::CTRL_DATA, 2, 8192)
    );
    assert_eq!(parsed[2].data, payload_8192.as_slice());

    // Clear preserves buffer capacity for zero-alloc reuse.
    let cap_before = b.as_bytes().len();
    b.clear();
    assert!(b.is_empty());
    assert_eq!(b.record_count(), 0);
    assert!(cap_before > 12_000);
}

#[test]
fn record_builder_fluent_docinfo_and_bodytext_streams() {
    let doc = Document::sample_demo();

    // 1. Build a complete DocInfo stream exercising every DocInfo fluent builder.
    let mut di = Hwp5RecordBuilder::new();
    di.document_properties(&DocProperties::default())
        .unwrap()
        .id_mappings(&IdMappingsCounts::from_doc_info(&doc.doc_info))
        .unwrap()
        .bin_data(
            1,
            &RichBinDataItem {
                id: 1,
                data_type: BinDataType::Embedding,
                storage_id: 1,
                extension: "png".to_string(),
                ..RichBinDataItem::default()
            },
        )
        .unwrap()
        .face_name(1, &doc.doc_info.fonts[0])
        .unwrap()
        .border_fill(1, &BorderFill::solid_box(1, None))
        .unwrap()
        .char_shape(1, &doc.doc_info.char_shapes[0])
        .unwrap()
        .tab_def(
            1,
            &TabDef {
                id: 0,
                auto_tab_left: true,
                auto_tab_right: false,
                stops: Vec::new(),
            },
        )
        .unwrap()
        .numbering(
            1,
            &NumberingDef {
                id: 0,
                start: 1,
                formats: vec!["^1.".into()],
            },
        )
        .unwrap()
        .bullet(
            1,
            &BulletDef {
                id: 0, glyph: '•'
            },
        )
        .unwrap()
        .para_shape(1, &doc.doc_info.para_shapes[0])
        .unwrap()
        .style(
            1,
            &StyleDef {
                id: 0,
                name: "바탕글".into(),
                english_name: "Normal".into(),
                para_shape_id: 0,
                char_shape_id: 0,
            },
        )
        .unwrap()
        .memo_shape(1, &MemoShape::default())
        .unwrap()
        .track_change_author(
            1,
            &TrackChangeAuthor {
                id: 1,
                name: "Author".into(),
                mark: true,
                color: Some(ColorRef::rgb(200, 0, 0)),
                raw_data: None,
            },
        )
        .unwrap()
        .track_change(
            1,
            &TrackChange {
                id: 1,
                kind: TrackChangeKind::Insert,
                date: "2026-12-21".into(),
                author_id: 1,
                hide: false,
                char_shape_id: Some(0),
                para_shape_id: Some(0),
                raw_data: None,
            },
        )
        .unwrap()
        .track_change_config(0, &TrackChangeConfig::default())
        .unwrap()
        .forbidden_char(
            0,
            &ForbiddenChar {
                leading_forbidden: ".,)".into(),
                following_forbidden: "(".into(),
                raw_data: None,
            },
        )
        .unwrap()
        .compatible_document(
            0,
            &CompatibleDocument {
                target_program: CompatibleTargetProgram::HwpCurrent,
                layout_compatibility: Some(LayoutCompatibility::default()),
                raw_data: None,
            },
        )
        .unwrap()
        .doc_data(0, &[1, 2, 3, 4])
        .unwrap()
        .distribute_doc_data(0, &[0x5Au8; 256])
        .unwrap();

    let di_summary = validate_hwp5_record_stream(di.as_bytes()).expect("valid DocInfo");
    assert_eq!(di_summary.record_count, 20);

    // 2. Build a BodyText section stream exercising BodyText fluent builders.
    let mut bt = Hwp5RecordBuilder::new();
    bt.para_header(
        0,
        &ParaHeaderSpec {
            char_count: 6,
            is_last_in_scope: true,
            control_mask: 0,
            para_shape_id: 0,
            style_id: 0,
            column_break_mask: 0,
            char_shape_count: 1,
            range_tag_count: 1,
            line_align_count: 1,
            instance_id: 77,
            is_merged_by_track: 0,
        },
    )
    .unwrap()
    .para_text_str(1, "Hello")
    .unwrap()
    .para_char_shape(1, &[(0, 0)])
    .unwrap()
    .para_line_seg(1, &[LineSeg::default()])
    .unwrap()
    .para_range_tag(1, &[RangeTag::default()])
    .unwrap()
    .ctrl_header(1, *b"secd", |w| {
        w.write_u32(0);
    })
    .unwrap()
    .page_def(2, &RichPageDef::default())
    .unwrap()
    .footnote_shape(2, &[0u8; 28])
    .unwrap()
    .page_border_fill(2, 0, [1417, 1417, 1417, 1417], 1)
    .unwrap()
    .line_number_shape(2, &[0u8; 16])
    .unwrap()
    .ctrl_header(1, *b"tbl ", |w| {
        w.write_u32(0);
    })
    .unwrap()
    .table_record(2, 1, 2, 2, 0, [100, 100, 100, 100], &[2, 2], 1)
    .unwrap()
    .list_header(2, 1, 0, |w| {
        w.write_u16(0).write_u16(0);
    })
    .unwrap()
    .ctrl_header(1, *b"eqed", |w| {
        w.write_u32(0);
    })
    .unwrap()
    .eqedit(
        2,
        0,
        "a^2 + b^2 = c^2",
        HwpUnit::from_pt(11.0),
        ColorRef::BLACK,
        85,
        "Equation Version 60",
        "HYhwpEQ",
    )
    .unwrap()
    .shape_component(1, |w| {
        w.write_u32(0);
    })
    .unwrap()
    .shape_component_line(2, &[0u8; 8])
    .unwrap()
    .shape_component_rectangle(2, &[0u8; 8])
    .unwrap()
    .shape_component_ellipse(2, &[0u8; 8])
    .unwrap()
    .shape_component_arc(2, &[0u8; 8])
    .unwrap()
    .shape_component_polygon(2, &[0u8; 8])
    .unwrap()
    .shape_component_curve(2, &[0u8; 8])
    .unwrap()
    .shape_component_ole(2, &[0u8; 8])
    .unwrap()
    .shape_component_picture(2, &[0u8; 8])
    .unwrap()
    .shape_component_container(2, &[0u8; 8])
    .unwrap()
    .ctrl_data(2, &[0u8; 4])
    .unwrap()
    .shape_component_textart(2, &[0u8; 8])
    .unwrap()
    .form_object(2, &[0u8; 8])
    .unwrap()
    .memo_list(2, &[0u8; 4])
    .unwrap()
    .chart_data(2, &[0u8; 4])
    .unwrap()
    .video_data(2, &[0u8; 4])
    .unwrap()
    .shape_component_unknown(2, &[0u8; 4])
    .unwrap();

    let bt_summary = validate_hwp5_record_stream(bt.as_bytes()).expect("valid BodyText");
    assert_eq!(bt_summary.record_count, 32);
    assert_eq!(bt_summary.max_level, 2);

    // Verify PARA_HEADER MSB (0x8000_0000) and wire-reversed `secd` (`dces`).
    let recs: Vec<_> = RecordCursor::new(bt.as_bytes()).collect();
    let raw_nchars = u32::from_le_bytes(recs[0].data[0..4].try_into().unwrap());
    assert_eq!(raw_nchars, 6 | 0x8000_0000);
    assert_eq!(&recs[5].data[0..4], b"dces");
    assert_eq!(recs[14].tag_id, tags::EQEDIT);
}

// ── 4. Offline Archival Bundle Tests ─────────────────────────────────────────

#[test]
fn archival_bundle_dedup_manifest_font_inventory_determinism_and_restore() {
    let doc = build_rich_test_document();
    let opts = BundleOptions {
        include_hwpx: true,
        include_hwp5: true,
        ..BundleOptions::default()
    };

    let export1 = export_document_bundle_with_report(&doc, &opts).expect("bundle 1");
    let zip2 = export_document_bundle(&doc, &opts).expect("bundle 2");
    assert_eq!(
        export1.zip_bytes, zip2,
        "Offline archival bundle must be 100% byte-deterministic"
    );

    // OCF invariant: `mimetype` uncompressed at offset 30.
    assert_eq!(&export1.zip_bytes[30..38], b"mimetype");
    assert_eq!(
        &export1.zip_bytes[38..38 + BUNDLE_MIMETYPE.len()],
        BUNDLE_MIMETYPE.as_bytes()
    );

    // Content-addressed SHA-256 deduplication check: 3 BinData items -> 2 unique blobs!
    let m = &export1.manifest;
    assert_eq!(m.assets.len(), 3);
    assert_eq!(m.validation.bin_data_count, 3);
    assert_eq!(m.validation.unique_asset_count, 2);
    assert_eq!(
        m.validation.deduplicated_bytes_saved,
        doc.doc_info.bin_data[0].data.len() as u64
    );
    assert!(!m.assets[0].deduplicated);
    assert!(!m.assets[1].deduplicated);
    assert!(m.assets[2].deduplicated);
    assert_eq!(m.assets[0].archive_path, m.assets[2].archive_path);
    assert_eq!(m.assets[0].sha256, m.assets[2].sha256);

    // Font usage inventory: font 0 & 2 used, font 3 ("미사용폰트") unused.
    assert_eq!(m.font_inventory.declared_font_count, 4);
    assert!(m.font_inventory.used_font_count >= 2);
    let unused_font = m
        .font_inventory
        .fonts
        .iter()
        .find(|f| f.name == "미사용폰트")
        .expect("unused font listed");
    assert!(!unused_font.used);
    assert_eq!(unused_font.referenced_runs, 0);
    let nanum_font = m
        .font_inventory
        .fonts
        .iter()
        .find(|f| f.name == "나눔고딕")
        .expect("nanum font listed");
    assert!(nanum_font.used);
    assert!(nanum_font.referenced_chars > 0);

    // Validation summary checks
    assert!(m.validation.valid);
    assert_eq!(m.validation.section_count, 2);
    assert!(m.validation.table_count >= 3);
    assert!(m.validation.equation_count >= 2);
    assert_eq!(m.validation.picture_count, 3);
    assert_eq!(m.validation.footnote_count, 2);
    assert!(m.validation.field_count >= 3);

    // Optional exports included in manifest
    assert!(m.entries.contains_key("exports/document.hwpx"));
    assert!(m.entries.contains_key("exports/document.hwp"));

    // Verify bundle integrity via verify_document_bundle
    let report = verify_document_bundle(&export1.zip_bytes).expect("verify bundle");
    assert!(report.valid, "errors: {:?}", report.errors);
    assert!(report.h2ast_verified);
    assert_eq!(report.verified_entries, m.entries.len());
    assert_eq!(report.verified_assets, 3);

    // Restore document from bundle and verify BinData bytes were losslessly rehydrated!
    let restored = restore_document_from_bundle(&export1.zip_bytes).expect("restore");
    assert_eq!(restored.doc_info.bin_data.len(), 3);
    assert_eq!(
        restored.doc_info.bin_data[0].data,
        doc.doc_info.bin_data[0].data
    );
    assert_eq!(
        restored.doc_info.bin_data[1].data,
        doc.doc_info.bin_data[1].data
    );
    assert_eq!(
        restored.doc_info.bin_data[2].data,
        doc.doc_info.bin_data[2].data
    );
    assert_eq!(
        serde_json::to_value(&restored).expect("restored json"),
        serde_json::to_value(&doc).expect("original json")
    );
}

#[test]
fn archival_bundle_detects_tampering_and_dangling_assets() {
    // 1. Dangling bin_item_id validation error
    let mut bad_doc = Document::new_blank();
    bad_doc.sections[0].paragraphs[0].runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 99,
            width: HwpUnit::from_mm(10.0),
            height: HwpUnit::from_mm(10.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "Missing".into(),
        }),
    ));
    let exported = export_document_bundle_with_report(&bad_doc, &BundleOptions::default())
        .expect("export still succeeds and records validation diagnostics");
    assert!(!exported.manifest.validation.valid);
    assert!(
        exported
            .manifest
            .validation
            .issues
            .iter()
            .any(|i| i.code == "DANGLING_BIN_DATA" && i.severity == ValidationSeverity::Error)
    );

    // 2. Tamper with an entry in a bundle ZIP -> verify_document_bundle MUST detect SHA-256 mismatch!
    let mut orig_archive = ZipArchive::new(Cursor::new(&exported.zip_bytes)).expect("open");
    let mut tampered = StreamingZipWriter::new(Vec::new());
    for i in 0..orig_archive.len() {
        let mut entry = orig_archive.by_index(i).expect("entry");
        let name = entry.name().to_owned();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).expect("read");
        if name == "document.json" {
            data.extend_from_slice(b" "); // subtle 1-byte tamper
        }
        tampered.write_deflate_entry(&name, &data).expect("repack");
    }
    let (tampered_zip, _) = tampered.finish().expect("finish tampered");
    let report = verify_document_bundle(&tampered_zip).expect("verify tampered");
    assert!(!report.valid);
    assert!(report.errors.iter().any(|e| e.contains("document.json")
        && (e.contains("length mismatch") || e.contains("SHA-256 mismatch"))));
    assert!(restore_document_from_bundle(&tampered_zip).is_err());
}
