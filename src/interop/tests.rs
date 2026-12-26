use super::*;
use crate::interop::latex_doc::equation_script_to_latex;
use crate::interop::rtf::{cp949_decode_pair, cp949_encode_char};
use crate::model::{
    Alignment, ApplyPageTarget, BorderFill, CharShape, Document, EquationObject, FieldControl,
    FieldKind, FootnoteObject, HeaderFooter, HeadingKind, InlineControl, PageDef, ParaShape,
    Paragraph, PictureObject, Run, Table, TableCell, TextWrapMode, UnderlineKind,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::io::{Cursor, Read};
use zip::{CompressionMethod, ZipArchive};

/// Minimal valid 1×1 RGBA PNG payload for embedded image round-trip tests.
fn sample_png_bytes() -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut buf, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        writer
            .write_image_data(&[255, 0, 128, 255])
            .expect("png data");
    }
    buf
}

/// Build a rich Korean + Latin multi-feature document exercising headings, styled runs,
/// alignments, lists, merged tables (colspan + rowspan + shading), embedded PNG image,
/// hyperlinks, footnotes, headers/footers, and equations.
fn build_rich_interop_document() -> Document {
    let mut doc = Document::new_blank();
    doc.summary.title = "상호운용성 보고서".to_string();
    doc.summary.author = "홍길동".to_string();
    doc.summary.subject = "DOCX/ODT/RTF/EPUB/LaTeX 검증".to_string();
    doc.summary.keywords = "hwp2x, interop, 한글".to_string();

    let bold_red_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(14.0),
        bold: true,
        italic: true,
        underline: UnderlineKind::Bottom,
        strikeout: true,
        text_color: ColorRef::rgb(180, 30, 45),
        shade_color: Some(ColorRef::rgb(255, 245, 190)),
        ..CharShape::default()
    });
    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 0,
        alignment: Alignment::Left,
        ..ParaShape::default()
    });
    let h2_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        alignment: Alignment::Left,
        ..ParaShape::default()
    });
    let center_ps = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Center,
        space_before: HwpUnit::from_pt(6.0),
        space_after: HwpUnit::from_pt(8.0),
        ..ParaShape::default()
    });
    let bullet_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Bullet,
        heading_level: 0,
        ..ParaShape::default()
    });
    let number_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Number,
        heading_level: 0,
        ..ParaShape::default()
    });

    // Embed PNG image
    let png_data = sample_png_bytes();
    let img_id = push_bin_data(
        &mut doc.doc_info,
        "sample.png".to_string(),
        "png".to_string(),
        png_data,
    );

    // Custom shaded cell border fill
    let shaded_bf = ensure_border_fill(
        &mut doc.doc_info,
        BorderFill::solid_box(10, Some(ColorRef::rgb(219, 234, 254))),
    );

    let sec = &mut doc.sections[0];
    sec.page_def = PageDef {
        width: HwpUnit::A4_WIDTH,
        height: HwpUnit::A4_HEIGHT,
        landscape: false,
        margins: Margins {
            left: HwpUnit::from_mm(25.0),
            right: HwpUnit::from_mm(25.0),
            top: HwpUnit::from_mm(20.0),
            bottom: HwpUnit::from_mm(20.0),
        },
        header_margin: HwpUnit::from_mm(12.0),
        footer_margin: HwpUnit::from_mm(12.0),
        gutter: HwpUnit::ZERO,
    };
    sec.headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("상단 머리글 — hwp2x")],
    });
    sec.footers.push(HeaderFooter {
        is_footer: true,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("하단 바닥글 — 2026")],
    });

    sec.paragraphs.clear();
    // Chapter 1 Heading 1
    sec.paragraphs
        .push(Paragraph::styled_text(h1_ps, 0, "제1장 개요"));
    // Subheading 2
    sec.paragraphs
        .push(Paragraph::styled_text(h2_ps, 0, "1.1 서론 및 특징"));

    // Styled paragraph with runs, hyperlink, and footnote
    let mut rich_p = Paragraph {
        para_shape_id: center_ps,
        ..Paragraph::default()
    };
    rich_p.runs.push(Run::text(0, "일반 텍스트와 "));
    rich_p.runs.push(Run::text(bold_red_cs, "강조된 한글 뷁"));
    rich_p.runs.push(Run::text(0, " 그리고 "));
    rich_p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "공식 사이트".to_string(),
            command: "https://example.org/hwp2x".to_string(),
            instruction: String::new(),
            text: "공식 사이트".to_string(),
        }),
    ));
    rich_p.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("각주 설명: 표준 사양 준수")],
        })),
    ));
    sec.paragraphs.push(rich_p);

    // Bullet & numbered lists
    sec.paragraphs
        .push(Paragraph::styled_text(bullet_ps, 0, "글머리 항목 하나"));
    sec.paragraphs
        .push(Paragraph::styled_text(bullet_ps, 0, "글머리 항목 둘"));
    sec.paragraphs
        .push(Paragraph::styled_text(number_ps, 0, "번호 항목 첫째"));
    sec.paragraphs
        .push(Paragraph::styled_text(number_ps, 0, "번호 항목 둘째"));

    // Merged table: 3 rows × 3 cols
    // Row 0: [col=0, col_span=2, header, shaded] "병합 헤더" | [col=2, header] "비고"
    // Row 1: [col=0, row_span=2] "세로 병합" | [col=1] "값 A" | [col=2] "100"
    // Row 2: (col=0 covered by rowspan)    | [col=1] "값 B" | [col=2] "200"
    let content_w = sec.page_def.content_width();
    let col_w = HwpUnit::new(content_w.raw() / 3);
    let mut table = Table::new_grid(1, 3, 3, content_w);

    let mut r0_c0 = TableCell::simple(0, 0, col_w + col_w, "병합 헤더");
    r0_c0.col_span = 2;
    r0_c0.is_header = true;
    r0_c0.border_fill_id = shaded_bf;
    let mut r0_c2 = TableCell::simple(2, 0, col_w, "비고");
    r0_c2.is_header = true;
    table.rows[0].cells = vec![r0_c0, r0_c2];

    let mut r1_c0 = TableCell::simple(0, 1, col_w, "세로 병합");
    r1_c0.row_span = 2;
    r1_c0.is_header = false;
    let mut r1_c1 = TableCell::simple(1, 1, col_w, "값 A");
    r1_c1.is_header = false;
    let mut r1_c2 = TableCell::simple(2, 1, col_w, "100");
    r1_c2.is_header = false;
    table.rows[1].cells = vec![r1_c0, r1_c1, r1_c2];

    let mut r2_c1 = TableCell::simple(1, 2, col_w, "값 B");
    r2_c1.is_header = false;
    let mut r2_c2 = TableCell::simple(2, 2, col_w, "200");
    r2_c2.is_header = false;
    table.rows[2].cells = vec![r2_c1, r2_c2];

    sec.paragraphs.push(Paragraph::with_table(table));

    // Embedded image paragraph
    let mut img_p = Paragraph::default();
    img_p.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: img_id,
            width: HwpUnit::from_mm(32.0),
            height: HwpUnit::from_mm(24.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "테스트 이미지".to_string(),
        }),
    ));
    sec.paragraphs.push(img_p);

    // Chapter 2 Heading 1 + Display Equation
    sec.paragraphs
        .push(Paragraph::styled_text(h1_ps, 0, "제2장 수식 및 결론"));
    sec.paragraphs
        .push(Paragraph::with_equation(EquationObject::new(
            "x = {-b +- sqrt{b^2 - 4ac}} over {2a}",
        )));

    doc
}

fn validate_xml_well_formed(xml: &str, label: &str) {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                stack.push(String::from_utf8_lossy(e.name().as_ref()).into_owned());
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let popped = stack.pop();
                assert_eq!(
                    popped.as_deref(),
                    Some(name.as_str()),
                    "Mismatched XML tag in {label}"
                );
            }
            Ok(Event::Eof) => break,
            Err(e) => panic!("Malformed XML in {label}: {e}"),
            _ => {}
        }
        buf.clear();
    }
    assert!(stack.is_empty(), "Unclosed XML tags in {label}: {stack:?}");
}

#[test]
fn docx_roundtrip_and_determinism() {
    let original = build_rich_interop_document();
    let bytes1 = export_docx(&original).expect("export_docx 1");
    let bytes2 = export_docx(&original).expect("export_docx 2");
    assert_eq!(
        bytes1, bytes2,
        "DOCX export must be 100% byte-deterministic"
    );

    // Verify required OOXML parts & valid XML
    let mut archive = ZipArchive::new(Cursor::new(&bytes1)).expect("open docx zip");
    for part in [
        "[Content_Types].xml",
        "_rels/.rels",
        "docProps/core.xml",
        "docProps/app.xml",
        "word/_rels/document.xml.rels",
        "word/styles.xml",
        "word/numbering.xml",
        "word/document.xml",
        "word/footnotes.xml",
        "word/header1.xml",
        "word/footer1.xml",
    ] {
        let mut s = String::new();
        archive
            .by_name(part)
            .unwrap_or_else(|_| panic!("missing DOCX part {part}"))
            .read_to_string(&mut s)
            .expect("read xml");
        validate_xml_well_formed(&s, part);
    }

    // Parse back into Document IR
    let parsed = parse_docx(&bytes1).expect("parse_docx");
    assert_eq!(parsed.summary.title, "상호운용성 보고서");
    assert_eq!(parsed.summary.author, "홍길동");
    assert_eq!(parsed.sections.len(), 1);
    let sec = &parsed.sections[0];

    // Headers & footers
    assert_eq!(sec.headers.len(), 1);
    assert!(
        sec.headers[0].paragraphs[0]
            .plain_text()
            .contains("상단 머리글")
    );
    assert_eq!(sec.footers.len(), 1);
    assert!(
        sec.footers[0].paragraphs[0]
            .plain_text()
            .contains("하단 바닥글")
    );

    // Headings & lists
    let all_text: String = sec
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all_text.contains("제1장 개요"));
    assert!(all_text.contains("강조된 한글 뷁"));
    assert!(all_text.contains("공식 사이트"));

    let h1 = &sec.paragraphs[0];
    let h1_ps = parsed.doc_info.para_shape(h1.para_shape_id);
    assert_eq!(h1_ps.heading_kind, HeadingKind::Outline);
    assert_eq!(h1_ps.heading_level, 0);

    let bullet_count = sec
        .paragraphs
        .iter()
        .filter(|p| parsed.doc_info.para_shape(p.para_shape_id).heading_kind == HeadingKind::Bullet)
        .count();
    let number_count = sec
        .paragraphs
        .iter()
        .filter(|p| parsed.doc_info.para_shape(p.para_shape_id).heading_kind == HeadingKind::Number)
        .count();
    assert_eq!(bullet_count, 2);
    assert_eq!(number_count, 2);

    // Styled run attributes (bold, italic, underline, strike, color, size, highlight)
    let styled_run = sec
        .paragraphs
        .iter()
        .flat_map(|p| p.runs.iter())
        .find(|r| r.text.contains("강조된 한글 뷁"))
        .expect("styled run");
    let cs = parsed.doc_info.char_shape(styled_run.char_shape_id);
    assert!(cs.bold);
    assert!(cs.italic);
    assert_eq!(cs.underline, UnderlineKind::Bottom);
    assert!(cs.strikeout);
    assert_eq!(cs.text_color, ColorRef::rgb(180, 30, 45));
    assert_eq!(cs.shade_color, Some(ColorRef::rgb(255, 245, 190)));
    assert!((cs.base_size.to_pt() - 14.0).abs() < 0.1);

    // Hyperlink & Footnote
    let has_hyperlink = sec.paragraphs.iter().flat_map(|p| p.runs.iter()).any(|r| {
        matches!(
            &r.control,
            Some(InlineControl::Field(f))
                if f.kind == FieldKind::Hyperlink && f.command == "https://example.org/hwp2x"
        )
    });
    assert!(has_hyperlink, "Hyperlink should round-trip through DOCX");

    let has_footnote = sec.paragraphs.iter().flat_map(|p| p.runs.iter()).any(|r| {
        matches!(
            &r.control,
            Some(InlineControl::Footnote(f))
                if f.paragraphs.iter().any(|fp| fp.plain_text().contains("표준 사양"))
        )
    });
    assert!(has_footnote, "Footnote should round-trip through DOCX");

    // Table with colspan=2, rowspan=2, shading
    let tbl = sec
        .paragraphs
        .iter()
        .flat_map(Paragraph::tables)
        .next()
        .expect("parsed table");
    assert_eq!(tbl.row_count, 3);
    assert_eq!(tbl.col_count, 3);
    let c00 = tbl.cell(0, 0).expect("cell (0,0)");
    assert_eq!(c00.col_span, 2);
    assert!(c00.plain_text().contains("병합 헤더"));
    let c00_bf = parsed.doc_info.border_fill(c00.border_fill_id);
    assert_eq!(c00_bf.background_color, Some(ColorRef::rgb(219, 234, 254)));

    let c10 = tbl.cell(1, 0).expect("cell (1,0)");
    assert_eq!(c10.row_span, 2);
    assert!(c10.plain_text().contains("세로 병합"));
    assert_eq!(
        tbl.rows[2].cells.len(),
        2,
        "row 2 should omit vertically merged col 0"
    );

    // Embedded PNG image preserved
    let pic = sec
        .paragraphs
        .iter()
        .flat_map(|p| p.runs.iter())
        .find_map(|r| match &r.control {
            Some(InlineControl::Picture(p)) => Some(p),
            _ => None,
        })
        .expect("parsed picture");
    let bin = parsed
        .doc_info
        .bin_data
        .iter()
        .find(|b| b.id == pic.bin_item_id)
        .expect("binary image payload");
    assert_eq!(bin.data, sample_png_bytes());
}

#[test]
fn odt_roundtrip_and_determinism() {
    let original = build_rich_interop_document();
    let bytes1 = export_odt(&original).expect("export_odt 1");
    let bytes2 = export_odt(&original).expect("export_odt 2");
    assert_eq!(bytes1, bytes2, "ODT export must be 100% byte-deterministic");

    // Verify ODF 1.2 container invariants: mimetype MUST be first & Stored uncompressed
    let mut archive = ZipArchive::new(Cursor::new(&bytes1)).expect("open odt zip");
    {
        let mut first = archive.by_index(0).expect("first entry");
        assert_eq!(first.name().expect("entry name"), "mimetype");
        assert_eq!(first.compression(), CompressionMethod::Stored);
        let mut mime = String::new();
        first.read_to_string(&mut mime).expect("read mimetype");
        assert_eq!(mime, "application/vnd.oasis.opendocument.text");
    }
    for part in [
        "META-INF/manifest.xml",
        "meta.xml",
        "styles.xml",
        "content.xml",
    ] {
        let mut s = String::new();
        archive
            .by_name(part)
            .unwrap_or_else(|_| panic!("missing ODT part {part}"))
            .read_to_string(&mut s)
            .expect("read xml");
        validate_xml_well_formed(&s, part);
    }

    // Parse back into Document IR
    let parsed = parse_odt(&bytes1).expect("parse_odt");
    assert_eq!(parsed.summary.title, "상호운용성 보고서");
    assert_eq!(parsed.summary.author, "홍길동");
    let sec = &parsed.sections[0];

    // Page margins round-trip
    assert!((sec.page_def.margins.left.to_mm() - 25.0).abs() < 0.2);

    // Headers/footers
    assert_eq!(sec.headers.len(), 1);
    assert!(
        sec.headers[0].paragraphs[0]
            .plain_text()
            .contains("상단 머리글")
    );
    assert_eq!(sec.footers.len(), 1);
    assert!(
        sec.footers[0].paragraphs[0]
            .plain_text()
            .contains("하단 바닥글")
    );

    // Headings & lists
    let h1_ps = parsed.doc_info.para_shape(sec.paragraphs[0].para_shape_id);
    assert_eq!(h1_ps.heading_kind, HeadingKind::Outline);
    assert_eq!(h1_ps.heading_level, 0);

    let bullet_count = sec
        .paragraphs
        .iter()
        .filter(|p| parsed.doc_info.para_shape(p.para_shape_id).heading_kind == HeadingKind::Bullet)
        .count();
    let number_count = sec
        .paragraphs
        .iter()
        .filter(|p| parsed.doc_info.para_shape(p.para_shape_id).heading_kind == HeadingKind::Number)
        .count();
    assert_eq!(bullet_count, 2);
    assert_eq!(number_count, 2);

    // Merged table spans & shading
    let tbl = sec
        .paragraphs
        .iter()
        .flat_map(Paragraph::tables)
        .next()
        .expect("odt table");
    assert_eq!(tbl.row_count, 3);
    assert_eq!(tbl.col_count, 3);
    let c00 = tbl.cell(0, 0).expect("cell (0,0)");
    assert_eq!(c00.col_span, 2);
    assert_eq!(
        parsed
            .doc_info
            .border_fill(c00.border_fill_id)
            .background_color,
        Some(ColorRef::rgb(219, 234, 254))
    );
    let c10 = tbl.cell(1, 0).expect("cell (1,0)");
    assert_eq!(c10.row_span, 2);

    // Hyperlink, footnote, and image
    let has_link = sec.paragraphs.iter().flat_map(|p| p.runs.iter()).any(|r| {
        matches!(
            &r.control,
            Some(InlineControl::Field(f))
                if f.kind == FieldKind::Hyperlink && f.command == "https://example.org/hwp2x"
        )
    });
    assert!(has_link, "Hyperlink should round-trip through ODT");

    let has_note = sec.paragraphs.iter().flat_map(|p| p.runs.iter()).any(|r| {
        matches!(
            &r.control,
            Some(InlineControl::Footnote(f))
                if f.paragraphs.iter().any(|fp| fp.plain_text().contains("표준 사양"))
        )
    });
    assert!(has_note, "Footnote should round-trip through ODT");

    let pic = sec
        .paragraphs
        .iter()
        .flat_map(|p| p.runs.iter())
        .find_map(|r| match &r.control {
            Some(InlineControl::Picture(p)) => Some(p),
            _ => None,
        })
        .expect("odt picture");
    let bin = parsed
        .doc_info
        .bin_data
        .iter()
        .find(|b| b.id == pic.bin_item_id)
        .expect("odt image bytes");
    assert_eq!(bin.data, sample_png_bytes());
}

#[test]
fn cp949_all_11172_hangul_syllables_roundtrip() {
    for cp in 0xAC00u32..=0xD7A3u32 {
        let ch = char::from_u32(cp).unwrap();
        let (b1, b2) = cp949_encode_char(ch)
            .unwrap_or_else(|| panic!("Hangul U+{cp:04X} ({ch}) failed to encode to CP949"));
        let decoded = cp949_decode_pair(b1, b2)
            .unwrap_or_else(|| panic!("CP949 ({b1:02X},{b2:02X}) failed to decode"));
        assert_eq!(
            decoded, ch,
            "CP949 mismatch for U+{cp:04X} ({ch}): bytes=({b1:02X},{b2:02X}) decoded={decoded}"
        );
    }
    // Verify well-known Korean CP949 byte values: "한" = 0xC7 0xD1, "글" = 0xB1 0xDB, "뷁" = 0x94 0xEE
    assert_eq!(cp949_encode_char('한'), Some((0xC7, 0xD1)));
    assert_eq!(cp949_encode_char('글'), Some((0xB1, 0xDB)));
    assert_eq!(cp949_decode_pair(0xC7, 0xD1), Some('한'));
    assert_eq!(cp949_decode_pair(0xB1, 0xDB), Some('글'));
}

#[test]
fn rtf_legacy_cp949_hex_escapes_only_parse() {
    // Legacy Korean RTF using pure CP949 \'xx\'yy escapes (no \u Unicode escapes)
    let raw_rtf = br"{\rtf1\ansi\ansicpg949\deff0{\fonttbl{\f0\fnil\fcharset129 Gulim;}}\pard\f0\fs24 \'c7\'d1\'b1\'db \b \'c5\'d7\'bd\'ba\'c6\'ae\b0\par}";
    let parsed = parse_rtf(raw_rtf).expect("parse legacy cp949 rtf");
    let text = parsed.sections[0].paragraphs[0].plain_text();
    assert_eq!(text, "한글 테스트");
    let bold_run = parsed.sections[0].paragraphs[0]
        .runs
        .iter()
        .find(|r| r.text == "테스트")
        .expect("bold run");
    assert!(parsed.doc_info.char_shape(bold_run.char_shape_id).bold);
}

#[test]
fn rtf_korean_roundtrip_and_determinism() {
    let original = build_rich_interop_document();
    let bytes1 = export_rtf(&original).expect("export_rtf 1");
    let bytes2 = export_rtf(&original).expect("export_rtf 2");
    assert_eq!(bytes1, bytes2, "RTF export must be 100% byte-deterministic");

    let rtf_str = std::str::from_utf8(&bytes1).expect("RTF output is clean 7-bit ASCII");
    assert!(rtf_str.starts_with("{\\rtf1\\ansi\\ansicpg949"));
    assert!(rtf_str.contains("\\fonttbl"));
    assert!(rtf_str.contains("\\colortbl"));
    assert!(rtf_str.contains("\\trowd"));
    assert!(rtf_str.contains("\\pngblip"));

    let parsed = parse_rtf(&bytes1).expect("parse_rtf");
    assert_eq!(parsed.summary.title, "상호운용성 보고서");
    assert_eq!(parsed.summary.author, "홍길동");

    let sec = &parsed.sections[0];
    assert_eq!(sec.headers.len(), 1);
    assert!(
        sec.headers[0].paragraphs[0]
            .plain_text()
            .contains("상단 머리글")
    );
    assert_eq!(sec.footers.len(), 1);
    assert!(
        sec.footers[0].paragraphs[0]
            .plain_text()
            .contains("하단 바닥글")
    );

    // Styled Korean + UHC character run
    let styled = sec
        .paragraphs
        .iter()
        .flat_map(|p| p.runs.iter())
        .find(|r| r.text.contains("강조된 한글 뷁"))
        .expect("rtf styled run");
    let cs = parsed.doc_info.char_shape(styled.char_shape_id);
    assert!(cs.bold);
    assert!(cs.italic);
    assert_eq!(cs.underline, UnderlineKind::Bottom);
    assert!(cs.strikeout);
    assert_eq!(cs.text_color, ColorRef::rgb(180, 30, 45));
    assert!((cs.base_size.to_pt() - 14.0).abs() < 0.1);

    // Table with colspan & rowspan
    let tbl = sec
        .paragraphs
        .iter()
        .flat_map(Paragraph::tables)
        .next()
        .expect("rtf table");
    assert_eq!(tbl.row_count, 3);
    assert_eq!(tbl.col_count, 3);
    let c00 = tbl.cell(0, 0).expect("cell (0,0)");
    assert_eq!(c00.col_span, 2);
    assert!(c00.plain_text().contains("병합 헤더"));
    let c10 = tbl.cell(1, 0).expect("cell (1,0)");
    assert_eq!(c10.row_span, 2);
    assert!(c10.plain_text().contains("세로 병합"));

    // Hyperlink, footnote, and hex-encoded PNG image
    let has_link = sec.paragraphs.iter().flat_map(|p| p.runs.iter()).any(|r| {
        matches!(
            &r.control,
            Some(InlineControl::Field(f))
                if f.kind == FieldKind::Hyperlink && f.command == "https://example.org/hwp2x"
        )
    });
    assert!(has_link, "Hyperlink should round-trip through RTF");

    let has_note = sec.paragraphs.iter().flat_map(|p| p.runs.iter()).any(|r| {
        matches!(
            &r.control,
            Some(InlineControl::Footnote(f))
                if f.paragraphs.iter().any(|fp| fp.plain_text().contains("표준 사양"))
        )
    });
    assert!(has_note, "Footnote should round-trip through RTF");

    let pic = sec
        .paragraphs
        .iter()
        .flat_map(|p| p.runs.iter())
        .find_map(|r| match &r.control {
            Some(InlineControl::Picture(p)) => Some(p),
            _ => None,
        })
        .expect("rtf picture");
    let bin = parsed
        .doc_info
        .bin_data
        .iter()
        .find(|b| b.id == pic.bin_item_id)
        .expect("rtf image bytes");
    assert_eq!(bin.data, sample_png_bytes());
}

#[test]
fn epub3_structure_xhtml_svg_and_determinism() {
    let doc = build_rich_interop_document();
    let opts = EpubOptions::default();
    let bytes1 = export_epub(&doc, &opts).expect("export_epub 1");
    let bytes2 = export_epub(&doc, &opts).expect("export_epub 2");
    assert_eq!(
        bytes1, bytes2,
        "EPUB 3 export must be 100% byte-deterministic"
    );

    let mut archive = ZipArchive::new(Cursor::new(&bytes1)).expect("open epub zip");
    // 1. mimetype MUST be first & Stored uncompressed
    {
        let mut first = archive.by_index(0).expect("first entry");
        assert_eq!(first.name().expect("entry name"), "mimetype");
        assert_eq!(first.compression(), CompressionMethod::Stored);
        let mut mime = String::new();
        first.read_to_string(&mut mime).expect("read mimetype");
        assert_eq!(mime, "application/epub+zip");
    }

    // 2. Validate XML/XHTML for container, OPF, nav, NCX, and both split H1 chapters
    let mut opf = String::new();
    archive
        .by_name("OEBPS/content.opf")
        .expect("content.opf")
        .read_to_string(&mut opf)
        .expect("read opf");
    validate_xml_well_formed(&opf, "OEBPS/content.opf");
    assert!(opf.contains("version=\"3.0\""));
    assert!(opf.contains("properties=\"nav\""));
    assert!(opf.contains("properties=\"svg\""));
    assert!(opf.contains("상호운용성 보고서"));

    for entry in [
        "META-INF/container.xml",
        "OEBPS/nav.xhtml",
        "OEBPS/toc.ncx",
        "OEBPS/chapter001.xhtml",
        "OEBPS/chapter002.xhtml",
    ] {
        let mut xml = String::new();
        archive
            .by_name(entry)
            .unwrap_or_else(|_| panic!("missing EPUB entry {entry}"))
            .read_to_string(&mut xml)
            .expect("read xml");
        validate_xml_well_formed(&xml, entry);
    }

    // Verify chapter 1 has merged table & image, chapter 2 has inline vector SVG equation
    let mut ch1 = String::new();
    archive
        .by_name("OEBPS/chapter001.xhtml")
        .unwrap()
        .read_to_string(&mut ch1)
        .unwrap();
    assert!(ch1.contains("colspan=\"2\""));
    assert!(ch1.contains("rowspan=\"2\""));
    assert!(ch1.contains("images/img1.png"));
    assert!(ch1.contains("epub:type=\"noteref\""));

    let mut ch2 = String::new();
    archive
        .by_name("OEBPS/chapter002.xhtml")
        .unwrap()
        .read_to_string(&mut ch2)
        .unwrap();
    assert!(ch2.contains("<svg class=\"hwp-equation\""));
    assert!(ch2.contains("제2장 수식 및 결론"));

    // Embedded image bytes present
    let mut img_bytes = Vec::new();
    archive
        .by_name("OEBPS/images/img1.png")
        .expect("embedded epub image")
        .read_to_end(&mut img_bytes)
        .unwrap();
    assert_eq!(img_bytes, sample_png_bytes());
}

#[test]
fn latex_document_and_equation_syntax_and_determinism() {
    let doc = build_rich_interop_document();
    let opts = LatexOptions {
        include_title_block: true,
        ..LatexOptions::default()
    };
    let tex1 = export_latex(&doc, &opts);
    let tex2 = export_latex(&doc, &opts);
    assert_eq!(tex1, tex2, "XeLaTeX export must be 100% deterministic");

    // Preamble & packages
    assert!(tex1.contains("\\documentclass[10pt]{article}"));
    assert!(tex1.contains("\\usepackage{kotex}"));
    assert!(tex1.contains("left=25.00mm,right=25.00mm,top=20.00mm,bottom=20.00mm"));
    assert!(tex1.contains("\\usepackage{amsmath,amssymb}"));
    assert!(tex1.contains("\\usepackage{booktabs,multirow,tabularx,colortbl}"));
    assert!(tex1.contains("\\usepackage{fancyhdr}"));
    assert!(tex1.contains("\\fancyhead[C]{상단 머리글 — hwp2x}"));
    assert!(tex1.contains("\\fancyfoot[C]{하단 바닥글 — 2026}"));

    // Structure & features
    assert!(tex1.contains("\\section{제1장 개요}"));
    assert!(tex1.contains("\\subsection{1.1 서론 및 특징}"));
    assert!(tex1.contains("\\textbf{\\textit{\\sout{\\uline{강조된 한글 뷁}}}}"));
    assert!(tex1.contains("\\href{https://example.org/hwp2x}{공식 사이트}"));
    assert!(tex1.contains("\\footnote{각주 설명: 표준 사양 준수}"));
    assert!(tex1.contains("\\begin{itemize}"));
    assert!(tex1.contains("\\begin{enumerate}"));
    assert!(tex1.contains("\\multicolumn{2}{l}"));
    assert!(tex1.contains("\\multirow{2}{*}"));
    assert!(tex1.contains("\\toprule"));
    assert!(tex1.contains("\\midrule"));
    assert!(tex1.contains("\\bottomrule"));
    assert!(tex1.contains("\\includegraphics[width=32.0mm]{images/image_1.png}"));

    // Equation translated to amsmath LaTeX
    assert!(tex1.contains("\\frac{-b"));
    assert!(tex1.contains("\\pm"));
    assert!(tex1.contains("\\sqrt{"));

    // Verify balanced \begin{...} / \end{...}
    let begins = tex1.matches("\\begin{").count();
    let ends = tex1.matches("\\end{").count();
    assert_eq!(begins, ends, "All LaTeX environments must be balanced");

    // Additional equation AST -> LaTeX verification
    let sum_tex = equation_script_to_latex("SUM FROM {i=1} TO n {1 OVER {i^2}}");
    assert!(sum_tex.contains("\\sum"));
    assert!(sum_tex.contains("\\frac{1}"));
    let mat_tex = equation_script_to_latex("PMATRIX { 1 & 2 # 3 & 4 }");
    assert!(mat_tex.contains("\\begin{pmatrix}"));
    assert!(mat_tex.contains("\\end{pmatrix}"));
    let cases_tex = equation_script_to_latex("CASES { x & x >= 0 # -x & x < 0 }");
    assert!(cases_tex.contains("\\begin{cases}"));
    assert!(cases_tex.contains("\\ge"));
}

#[test]
fn sample_demo_cross_format_determinism_smoke() {
    let demo = Document::sample_demo();

    let d1 = export_docx(&demo).expect("demo docx");
    assert_eq!(d1, export_docx(&demo).unwrap());
    let d_parsed = parse_docx(&d1).expect("demo docx parse");
    assert!(!d_parsed.sections[0].paragraphs.is_empty());

    let o1 = export_odt(&demo).expect("demo odt");
    assert_eq!(o1, export_odt(&demo).unwrap());
    let o_parsed = parse_odt(&o1).expect("demo odt parse");
    assert!(!o_parsed.sections[0].paragraphs.is_empty());

    let r1 = export_rtf(&demo).expect("demo rtf");
    assert_eq!(r1, export_rtf(&demo).unwrap());
    let r_parsed = parse_rtf(&r1).expect("demo rtf parse");
    assert!(!r_parsed.sections[0].paragraphs.is_empty());

    let e1 = export_epub(&demo, &EpubOptions::default()).expect("demo epub");
    assert_eq!(e1, export_epub(&demo, &EpubOptions::default()).unwrap());

    let l1 = export_latex(&demo, &LatexOptions::default());
    assert_eq!(l1, export_latex(&demo, &LatexOptions::default()));
    assert!(l1.contains("공공 문서 표준 보고서"));
}

#[test]
fn interop_page_margins_include_header_footer_and_odt_left_table_align() {
    // 1. Document WITHOUT headers/footers: ODT fo:margin-top = top + header_margin,
    //    DOCX w:top = top + header_margin & w:header = top, and parse_docx recovers both.
    let mut doc = Document::new_blank();
    doc.sections[0].page_def.margins.top = HwpUnit::from_mm(20.0);
    doc.sections[0].page_def.header_margin = HwpUnit::from_mm(15.0);
    doc.sections[0].page_def.margins.bottom = HwpUnit::from_mm(15.0);
    doc.sections[0].page_def.footer_margin = HwpUnit::from_mm(10.0);
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("Body paragraph"),
        Paragraph::with_table(Table::new_grid(1, 1, 2, HwpUnit::from_mm(100.0))),
    ];

    let odt_bytes = export_odt(&doc).expect("export odt no header");
    let mut odt_zip = ZipArchive::new(Cursor::new(&odt_bytes)).expect("open odt");
    let mut styles_xml = String::new();
    odt_zip
        .by_name("styles.xml")
        .expect("styles.xml")
        .read_to_string(&mut styles_xml)
        .expect("read styles.xml");
    assert!(styles_xml.contains("fo:margin-top=\"35.00mm\""));
    assert!(styles_xml.contains("fo:margin-bottom=\"25.00mm\""));
    let mut content_xml = String::new();
    odt_zip
        .by_name("content.xml")
        .expect("content.xml")
        .read_to_string(&mut content_xml)
        .expect("read content.xml");
    assert!(content_xml.contains("table:align=\"left\""));

    let docx_bytes = export_docx(&doc).expect("export docx");
    let reparsed = parse_docx(&docx_bytes).expect("parse docx");
    let rpd = &reparsed.sections[0].page_def;
    assert!((rpd.margins.top.to_mm() - 20.0).abs() < 0.2);
    assert!((rpd.header_margin.to_mm() - 15.0).abs() < 0.2);
    assert!((rpd.margins.bottom.to_mm() - 15.0).abs() < 0.2);
    assert!((rpd.footer_margin.to_mm() - 10.0).abs() < 0.2);

    // 2. Document WITH header & footer: ODT emits header-style / footer-style min-height.
    let mut doc_hf = doc.clone();
    doc_hf.sections[0].headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("Header")],
    });
    doc_hf.sections[0].footers.push(HeaderFooter {
        is_footer: true,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("Footer")],
    });
    let odt_hf = export_odt(&doc_hf).expect("export odt with hf");
    let mut odt_hf_zip = ZipArchive::new(Cursor::new(&odt_hf)).expect("open odt hf");
    let mut styles_hf = String::new();
    odt_hf_zip
        .by_name("styles.xml")
        .expect("styles.xml")
        .read_to_string(&mut styles_hf)
        .expect("read styles.xml");
    assert!(styles_hf.contains("fo:margin-top=\"20.00mm\""));
    assert!(
        styles_hf.contains(
            "<style:header-style><style:header-footer-properties fo:min-height=\"15.00mm\""
        )
    );
    assert!(
        styles_hf.contains(
            "<style:footer-style><style:header-footer-properties fo:min-height=\"10.00mm\""
        )
    );
}
