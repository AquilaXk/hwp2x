use super::*;
use crate::model::{
    Alignment, ApplyPageTarget, AutoNumKind, BinDataType, BorderLineStyle, CaptionSide,
    DrawingGeometry, FieldKind, FormControlKind, PageNumPosition, RichFieldKind, RichInlineControl,
    ScriptGroup, ShapeKind, UnderlineKind,
};
use crate::units::{ColorRef, HwpUnit};
use flate2::Compression;
use flate2::write::DeflateEncoder;
use std::io::{Cursor, Write};
use std::path::PathBuf;

use super::johab::{decode_hnchar_u16s, decode_kssm_str, pack_johab};
use super::records::{
    Hwp3DocInfoHeader, PARA_HEADER_LEN, PARA_SHAPE_LEN, parse_document_summary,
    parse_pre_body_info_blocks,
};

fn samples_dir() -> Option<PathBuf> {
    std::env::var_os("HWP2X_SAMPLES_DIR")
        .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
        .map(PathBuf::from)
        .filter(|p| p.exists())
}

fn build_structured_file(
    doc_info_bytes: [u8; DOC_INFO_LEN],
    summary_bytes: [u8; SUMMARY_INFO_LEN],
    pre_info_block: &[u8],
    body_uncompressed: &[u8],
    compress: bool,
) -> Vec<u8> {
    let mut di = doc_info_bytes;
    di[124] = u8::from(compress);
    di[126..128].copy_from_slice(&(pre_info_block.len() as u16).to_le_bytes());

    let mut file = Vec::new();
    file.extend_from_slice(HWP3_SIGNATURE);
    file.extend_from_slice(&di);
    file.extend_from_slice(&summary_bytes);
    file.extend_from_slice(pre_info_block);
    if compress {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(body_uncompressed).unwrap();
        file.extend_from_slice(&enc.finish().unwrap());
    } else {
        file.extend_from_slice(body_uncompressed);
    }
    file
}

#[allow(clippy::too_many_arguments)]
fn push_para_raw(
    out: &mut Vec<u8>,
    ps: Option<[u8; PARA_SHAPE_LEN]>,
    cs_bytes: [u8; 31],
    n_lines: u16,
    style_id: u8,
    flags: u8,
    n_chars_u16: u16,
    text_and_ctrl_bytes: &[u8],
) {
    let mut ph = [0u8; PARA_HEADER_LEN];
    ph[0] = u8::from(ps.is_none());
    ph[1..3].copy_from_slice(&n_chars_u16.to_le_bytes());
    ph[3..5].copy_from_slice(&n_lines.to_le_bytes());
    ph[5] = 0; // uniform char shape
    ph[6] = flags;
    ph[11] = style_id;
    ph[12..43].copy_from_slice(&cs_bytes);
    out.extend_from_slice(&ph);
    if let Some(p) = ps {
        out.extend_from_slice(&p);
    }
    for _ in 0..n_lines {
        out.extend_from_slice(&[0u8; 14]);
    }
    out.extend_from_slice(text_and_ctrl_bytes);
}

fn push_simple_text_para(out: &mut Vec<u8>, text: &str) {
    let mut units = encode_hnchar_string(text);
    units.push(0x000D);
    let mut bytes = Vec::with_capacity(units.len() * 2);
    for u in &units {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let mut cs = [0u8; 31];
    cs[0..2].copy_from_slice(&250u16.to_le_bytes());
    for b in &mut cs[9..16] {
        *b = 100;
    }
    push_para_raw(out, None, cs, 1, 0, 0, units.len() as u16, &bytes);
}

fn push_sentinel(out: &mut Vec<u8>) {
    out.extend_from_slice(&[0u8; PARA_HEADER_LEN]);
}

#[test]
fn hwp3_doc_info_margins_and_landscape_orientation() {
    let setup = Hwp3PageSetup {
        paper_kind: 3, // A4
        landscape: true,
        paper_height_hwp3: 21047, // ~297mm
        paper_width_hwp3: 14882,  // ~210mm
        margin_top_hwp3: 1417,    // ~20mm
        margin_bottom_hwp3: 1063, // ~15mm
        margin_left_hwp3: 2126,   // ~30mm
        margin_right_hwp3: 2126,
        margin_header_hwp3: 709,
        margin_footer_hwp3: 709,
        gutter_hwp3: 354,
    };
    let bytes = encode_hwp3_with_page_setup(
        "가로문서",
        "테스터",
        &["첫째 문단", "둘째 문단"],
        Some(setup),
        true,
    )
    .unwrap();
    let doc = parse_hwp3(&bytes).unwrap();
    let pd = doc.sections[0].page_def;
    assert!(pd.landscape);
    assert_eq!(pd.width, HwpUnit::new(14882 * 4));
    assert_eq!(pd.height, HwpUnit::new(21047 * 4));
    assert_eq!(pd.margins.left, HwpUnit::new(2126 * 4));
    assert_eq!(pd.margins.top, HwpUnit::new(1417 * 4));
    assert_eq!(pd.gutter, HwpUnit::new(354 * 4));
    assert_eq!(doc.sections[0].paragraphs.len(), 2);
}

#[test]
fn hwp3_special_control_tokens_tab_hyphen_nbsp_charshape_table_header_footer() {
    let mut out = Vec::new();
    out.extend_from_slice(HWP3_SIGNATURE);
    let doc_info = [0u8; DOC_INFO_LEN];
    out.extend_from_slice(&doc_info);
    let summary = [0u8; SUMMARY_INFO_LEN];
    out.extend_from_slice(&summary);

    let mut units: Vec<u16> = Vec::new();
    let hdr_u = encode_hnchar_string("머리글");
    units.push(0x0010);
    units.push(0);
    units.push(hdr_u.len() as u16);
    units.extend_from_slice(&hdr_u);

    let ftr_u = encode_hnchar_string("꼬리글");
    units.push(0x0010);
    units.push(1);
    units.push(ftr_u.len() as u16);
    units.extend_from_slice(&ftr_u);

    units.push(0x001B);
    units.push(350); // 14pt in 1/1800 inch
    units.push(0x02); // bold
    units.extend_from_slice(&encode_hnchar_string("제목"));
    units.push(0x0009);
    units.push(b'A' as u16);
    units.push(0x001E);
    units.push(b'B' as u16);
    units.push(0x001F);
    units.push(b'C' as u16);

    let c1 = encode_hnchar_string("셀1");
    let c2 = encode_hnchar_string("셀2");
    units.push(0x000A);
    units.push(1);
    units.push(2);
    units.push(c1.len() as u16);
    units.extend_from_slice(&c1);
    units.push(c2.len() as u16);
    units.extend_from_slice(&c2);

    out.extend_from_slice(&(units.len() as u16).to_le_bytes());
    for u in units {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out.extend_from_slice(&0x000Du16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    let doc = parse_hwp3(&out).unwrap();
    let sec = &doc.sections[0];
    assert_eq!(sec.headers.len(), 1);
    assert_eq!(sec.headers[0].paragraphs[0].plain_text(), "머리글");
    assert_eq!(sec.footers.len(), 1);
    assert_eq!(sec.footers[0].paragraphs[0].plain_text(), "꼬리글");

    let p = &sec.paragraphs[0];
    let pt = p.plain_text();
    assert!(
        pt.contains("제목\tA-B\u{00A0}C"),
        "unexpected plain text: {pt:?}"
    );
    let bold_run = p.runs.iter().find(|r| r.text == "제목").unwrap();
    let cs = doc.doc_info.char_shape(bold_run.char_shape_id);
    assert!(cs.bold);
    assert_eq!(cs.base_size, HwpUnit::from_pt(14.0));
    let tbl = p.tables().next().expect("expected inline HWP3 table");
    assert_eq!(tbl.row_count, 1);
    assert_eq!(tbl.col_count, 2);
    assert_eq!(tbl.cell(0, 0).unwrap().plain_text(), "셀1");
    assert_eq!(tbl.cell(0, 1).unwrap().plain_text(), "셀2");
}

#[test]
fn hwp3_structured_multi_paragraph_and_charshape_decode() {
    let mut body = Vec::new();
    // Group 0 (Hangul): 1 font "신명조"
    body.extend_from_slice(&1u16.to_le_bytes());
    let mut font_buf = [0u8; 40];
    font_buf[..9].copy_from_slice("신명조".as_bytes());
    body.extend_from_slice(&font_buf);
    for _ in 1..7 {
        body.extend_from_slice(&0u16.to_le_bytes());
    }
    // 0 styles
    body.extend_from_slice(&0u16.to_le_bytes());

    // Paragraph 1: bold 12pt (300 hwp3 units), centered ParaShape (real HWP3 offsets: +6..8=160, +11=3)
    let p1_units: Vec<u16> = {
        let mut v = encode_hnchar_string("제목");
        v.extend_from_slice(&[0x0009, 0, 0, 0x0009]); // 4-slot real HWP3 tab
        v.push(b'1' as u16);
        v.push(0x001E);
        v.push(b'2' as u16);
        v.push(0x001F);
        v.push(b'3' as u16);
        v.push(0x000D);
        v
    };
    let mut cs1 = [0u8; 31];
    cs1[0..2].copy_from_slice(&300u16.to_le_bytes()); // 12pt
    cs1[26] = 0x02; // bold
    let mut ps1 = [0u8; 187];
    ps1[6..8].copy_from_slice(&160u16.to_le_bytes());
    ps1[11] = 3; // Center
    let mut p1_bytes = Vec::new();
    for u in &p1_units {
        p1_bytes.extend_from_slice(&u.to_le_bytes());
    }
    push_para_raw(
        &mut body,
        Some(ps1),
        cs1,
        1,
        0,
        0,
        p1_units.len() as u16,
        &p1_bytes,
    );

    // Paragraph 2: reuse prev ParaShape, regular 10pt, "본문 두번째"
    push_simple_text_para(&mut body, "본문 두번째");
    push_sentinel(&mut body);

    let file = build_structured_file(
        [0u8; DOC_INFO_LEN],
        [0u8; SUMMARY_INFO_LEN],
        &[],
        &body,
        false,
    );
    let doc = parse_hwp3(&file).unwrap();
    assert_eq!(doc.doc_info.fonts[0].name, "신명조");
    assert_eq!(doc.sections[0].paragraphs.len(), 2);
    assert_eq!(
        doc.sections[0].paragraphs[0].plain_text(),
        "제목\t1-2\u{00A0}3"
    );
    assert_eq!(doc.sections[0].paragraphs[1].plain_text(), "본문 두번째");
    let ps = doc
        .doc_info
        .para_shape(doc.sections[0].paragraphs[0].para_shape_id);
    assert_eq!(ps.alignment, Alignment::Center);
    let cs = doc
        .doc_info
        .char_shape(doc.sections[0].paragraphs[0].runs[0].char_shape_id);
    assert!(cs.bold);
    assert_eq!(cs.base_size, HwpUnit::from_pt(12.0));
}

#[test]
fn johab_modern_old_hangul_araea_hanja_and_symbols_roundtrip() {
    // 1. Modern Hangul + ASCII + Compatibility Jamo
    let modern = "한글 2026 가힣 ㄱㅎㅏㅣ";
    let enc = encode_hnchar_string(modern);
    assert_eq!(decode_hnchar_u16s(&enc), modern);

    // 2. Old Hangul / Araea combinations -> Unicode Jamo sequences
    // ㅎ(cho=20) + ㆍ(jung=30) + ㄴ(jong=5) -> \u{1112}\u{119E}\u{11AB}
    let old_han_code = pack_johab(20, 30, 5);
    let old_han = decode_hnchar_u16s(&[old_han_code]);
    assert_eq!(old_han, "\u{1112}\u{119E}\u{11AB}");
    // Round-trip back through encode_hnchar_string
    assert_eq!(encode_hnchar_string(&old_han), vec![old_han_code]);

    // Pansios ᅀ(21) + Araea ㆍ(30) + Extended-B Jong ퟋ(31)
    let ext_old = pack_johab(21, 30, 31);
    let ext_str = decode_hnchar_u16s(&[ext_old]);
    assert_eq!(ext_str, "\u{1140}\u{119E}\u{D7CB}");
    assert_eq!(encode_hnchar_string(&ext_str), vec![ext_old]);

    // Extended-A Cho ꥠ(31) + Ssang-Araea ᆢ(31)
    let ext_a = pack_johab(31, 31, 1);
    let ext_a_str = decode_hnchar_u16s(&[ext_a]);
    assert_eq!(ext_a_str, "\u{A960}\u{11A2}");
    assert_eq!(encode_hnchar_string(&ext_a_str), vec![ext_a]);

    // 3. KS C 5601 Hanja (0x4000..=0x5317): 代理人
    assert_eq!(decode_hnchar_u16s(&[0x4388, 0x4507, 0x4CAC]), "代理人");
    assert_eq!(encode_hnchar_string("代理人"), vec![0x4388, 0x4507, 0x4CAC]);

    // 4. Extended symbols (0x3400..=0x37FF): math, box drawing, Greek, Cyrillic, Hiragana, Katakana, circled
    let syms = "·…‘’“”±×÷≠≤≥∞─│┌┐┘└ΑΩαωАЯаяあいアイ①⑳㉠";
    let sym_enc = encode_hnchar_string(syms);
    assert_eq!(decode_hnchar_u16s(&sym_enc), syms);

    // 5. KSSM big-endian Johab font name decode ("신명조", "바탕글")
    assert_eq!(
        decode_kssm_str(&[0xAF, 0xA5, 0xA1, 0x77, 0xB9, 0xA1, 0x00]),
        "신명조"
    );
    assert_eq!(
        decode_kssm_str(&[0xA4, 0x61, 0xC8, 0x77, 0x8B, 0x69, 0x00]),
        "바탕글"
    );
}

#[test]
fn hwp3_7script_fonts_styles_summary_and_prebody_info_blocks() {
    let mut di = [0u8; DOC_INFO_LEN];
    di[0..2].copy_from_slice(&3u16.to_le_bytes()); // cursor_line
    di[2..4].copy_from_slice(&12u16.to_le_bytes()); // cursor_col
    di[30..32].copy_from_slice(&2u16.to_le_bytes()); // 2 columns
    di[32..34].copy_from_slice(&300u16.to_le_bytes()); // gap
    di[98..100].copy_from_slice(&5u16.to_le_bytes()); // page_start_num = 5
    di[100..102].copy_from_slice(&7u16.to_le_bytes()); // footnote_start_num = 7

    let mut summary = [0u8; SUMMARY_INFO_LEN];
    write_hnchar_field(&mut summary[0..112], "문서 제목");
    write_hnchar_field(&mut summary[112..224], "주제");
    write_hnchar_field(&mut summary[224..336], "홍길동");
    write_hnchar_field(&mut summary[336..448], "2026-12-21");
    write_hnchar_field(&mut summary[448..560], "키워드1");
    write_hnchar_field(&mut summary[560..672], "키워드2");
    write_hnchar_field(&mut summary[672..784], "설명 첫줄");
    write_hnchar_field(&mut summary[784..896], "설명 둘줄");

    // Pre-body info blocks: id=1 (1 bookmark entry = 38B) + id=99 (unknown 4B)
    let mut pre = Vec::new();
    pre.extend_from_slice(&1u16.to_le_bytes());
    pre.extend_from_slice(&38u16.to_le_bytes());
    let mut bm = [0u8; 38];
    write_hnchar_field(&mut bm[0..32], "책갈피1");
    pre.extend_from_slice(&bm);
    pre.extend_from_slice(&99u16.to_le_bytes());
    pre.extend_from_slice(&4u16.to_le_bytes());
    pre.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);

    // Structured body: 7 script fonts + 1 style + 1 paragraph
    let mut body = Vec::new();
    let script_names = [
        "신명조",
        "Times New Roman",
        "한자명조",
        "MS Mincho",
        "Arial Unicode",
        "Symbol",
        "UserFont",
    ];
    for name in script_names {
        body.extend_from_slice(&1u16.to_le_bytes());
        let mut f = [0u8; 40];
        let b = name.as_bytes();
        f[..b.len()].copy_from_slice(b);
        body.extend_from_slice(&f);
    }
    // 1 Style (238 bytes)
    body.extend_from_slice(&1u16.to_le_bytes());
    let mut style = [0u8; 238];
    style[..6].copy_from_slice(&[0xA4, 0x61, 0xC8, 0x77, 0x8B, 0x69]); // 바탕글
    style[20..22].copy_from_slice(&275u16.to_le_bytes()); // 11pt
    style[20 + 24] = 4; // red
    style[20 + 26] = 0x01 | 0x02 | 0x04 | 0x08 | 0x10 | 0x40; // italic+bold+ul+outline+shadow+sup
    style[20 + 27] = 0x01; // strikeout
    style[51 + 6..51 + 8].copy_from_slice(&180u16.to_le_bytes()); // 180% line spacing
    style[51 + 11] = 2; // Right align
    style[51 + 174] = 0x02 | 0x08; // keep_with_next + widow_orphan
    body.extend_from_slice(&style);

    push_simple_text_para(&mut body, "스타일 테스트");
    push_sentinel(&mut body);

    let file = build_structured_file(di, summary, &pre, &body, true);
    let lossless = parse_hwp3_lossless(&file, None).unwrap();

    assert_eq!(lossless.summary_info.title, "문서 제목");
    assert_eq!(lossless.summary_info.subject, "주제");
    assert_eq!(lossless.summary_info.author, "홍길동");
    assert_eq!(lossless.summary_info.keywords, "키워드1, 키워드2");
    assert_eq!(lossless.summary_info.comments, "설명 첫줄\n설명 둘줄");
    assert_eq!(lossless.doc_properties.page_start_num, 5);
    assert_eq!(lossless.doc_properties.footnote_start_num, 7);
    assert_eq!(lossless.doc_properties.caret_para_id, 3);
    assert_eq!(lossless.doc_properties.caret_char_pos, 12);
    assert_eq!(lossless.document.sections[0].column_def.count, 2);

    // All 7 script buckets populated
    for (idx, expected) in script_names.iter().enumerate() {
        let sg = ScriptGroup::from_index(idx).unwrap();
        assert_eq!(
            lossless.doc_info_ext.fonts_by_script.bucket(sg)[0].name,
            *expected
        );
    }

    // Style table + CharShape + ParaShape
    assert_eq!(lossless.document.doc_info.styles.len(), 1);
    assert_eq!(lossless.document.doc_info.styles[0].name, "바탕글");
    assert_eq!(lossless.doc_info_ext.rich_styles.len(), 1);
    let cs = lossless
        .document
        .doc_info
        .char_shape(lossless.document.doc_info.styles[0].char_shape_id);
    assert!(cs.bold && cs.italic && cs.outline && cs.shadow && cs.superscript && cs.strikeout);
    assert_eq!(cs.underline, UnderlineKind::Bottom);
    assert_eq!(cs.text_color, ColorRef::rgb(200, 0, 0));
    let ps = lossless
        .document
        .doc_info
        .para_shape(lossless.document.doc_info.styles[0].para_shape_id);
    assert_eq!(ps.alignment, Alignment::Right);
    assert_eq!(ps.line_spacing_value, 180);
    assert!(ps.keep_with_next && ps.widow_orphan);

    // Pre-body info blocks preserved
    assert_eq!(lossless.preservation.raw_records.len(), 2);
    assert_eq!(
        lossless.preservation.raw_records[1].data,
        vec![0xDE, 0xAD, 0xBE, 0xEF]
    );
}

#[test]
fn hwp3_all_special_controls_tables_drawings_equations_notes_and_ole() {
    let mut body = Vec::new();
    // 7 empty font tables + 0 styles
    for _ in 0..7 {
        body.extend_from_slice(&0u16.to_le_bytes());
    }
    body.extend_from_slice(&0u16.to_le_bytes());

    // Build a single rich paragraph containing controls:
    // 5 (Field ClickHere), 6 (Bookmark), 7 (DateFmt), 8 (DateStr), 9 (Tab),
    // 10 (Table 2x2 with col_span=2 header + caption), 10 (TextBox), 10 (Equation), 10 (Button),
    // 11 (Picture linked to trailing PNG), 11 (Drawing Group with Line + Rect + TextBox), 11 (OLE),
    // 14 (Horizontal Rule), 15 (Hidden Comment), 16 (Footer Odd), 17 (Footnote + Endnote),
    // 18 (AutoNum), 19 (NewNum), 20 (PageNumPos), 21 (PageHide + OddEven),
    // 22 (MailMerge), 23 (CharOverlap), 25 (Hyphen), 26 (IndexMark), 28 (Outline), 29 (Ruby)
    let mut stream = Vec::new();
    let mut n_chars: u16 = 0;

    let push_u16s = |buf: &mut Vec<u8>, cnt: &mut u16, vals: &[u16]| {
        for &v in vals {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        *cnt += vals.len() as u16;
    };

    // 5: Field (ClickHere)
    push_u16s(&mut stream, &mut n_chars, &[5, 0, 0, 5]);
    let mut f_payload = Vec::new();
    f_payload.extend_from_slice(&1u16.to_le_bytes()); // ClickHere
    for u in encode_hnchar_string("작성자") {
        f_payload.extend_from_slice(&u.to_le_bytes());
    }
    f_payload.extend_from_slice(&0u16.to_le_bytes());
    for u in encode_hnchar_string("이름 입력") {
        f_payload.extend_from_slice(&u.to_le_bytes());
    }
    f_payload.extend_from_slice(&0u16.to_le_bytes());
    for u in encode_hnchar_string("김철수") {
        f_payload.extend_from_slice(&u.to_le_bytes());
    }
    stream.extend_from_slice(&(f_payload.len() as u32).to_le_bytes());
    stream.extend_from_slice(&f_payload);

    // 6: Bookmark
    push_u16s(&mut stream, &mut n_chars, &[6, 0, 6]);
    let mut bm = [0u8; 34];
    write_hnchar_field(&mut bm[0..32], "intro");
    stream.extend_from_slice(&bm);

    // 7: DateFormat
    push_u16s(&mut stream, &mut n_chars, &[7, 0, 7]);
    let mut df = [0u8; 40];
    write_hnchar_field(&mut df, "YYYY-MM-DD");
    stream.extend_from_slice(&df);

    // 8: DateString
    push_u16s(&mut stream, &mut n_chars, &[8, 0, 8]);
    let mut ds = [0u8; 46];
    write_hnchar_field(&mut ds[0..40], "YYYY-MM-DD");
    ds[40..42].copy_from_slice(&2026u16.to_le_bytes());
    ds[42] = 12;
    ds[43] = 21;
    stream.extend_from_slice(&ds);

    // 9: Tab
    push_u16s(&mut stream, &mut n_chars, &[9, 500, 1, 9]);

    // 10: Merged-cell Table (3 cells: top row merged col_span=2, bottom row 2 cells) + Caption
    push_u16s(&mut stream, &mut n_chars, &[10, 0, 0, 10]);
    let mut tbl_hdr = [0u8; 84];
    tbl_hdr[42..44].copy_from_slice(&2000u16.to_le_bytes()); // width
    tbl_hdr[44..46].copy_from_slice(&600u16.to_le_bytes()); // height
    tbl_hdr[74..76].copy_from_slice(&1u16.to_le_bytes()); // caption_pos = Top
    tbl_hdr[80..82].copy_from_slice(&3u16.to_le_bytes()); // n_cells = 3
    tbl_hdr[82..84].copy_from_slice(&0u16.to_le_bytes()); // box_type = Table
    stream.extend_from_slice(&tbl_hdr);
    // Cell 0: x=0, y=0, w=2000, h=300 (col_span=2)
    let mut c0 = [0u8; 27];
    c0[4..6].copy_from_slice(&0u16.to_le_bytes());
    c0[6..8].copy_from_slice(&0u16.to_le_bytes());
    c0[8..10].copy_from_slice(&2000u16.to_le_bytes());
    c0[10..12].copy_from_slice(&300u16.to_le_bytes());
    c0[19..23].copy_from_slice(&[1, 1, 1, 1]);
    c0[24] = 20; // shading
    stream.extend_from_slice(&c0);
    // Cell 1: x=0, y=300, w=1000, h=300
    let mut c1 = [0u8; 27];
    c1[0] = 0;
    c1[1] = 1;
    c1[4..6].copy_from_slice(&0u16.to_le_bytes());
    c1[6..8].copy_from_slice(&300u16.to_le_bytes());
    c1[8..10].copy_from_slice(&1000u16.to_le_bytes());
    c1[10..12].copy_from_slice(&300u16.to_le_bytes());
    c1[19..23].copy_from_slice(&[1, 1, 1, 1]);
    stream.extend_from_slice(&c1);
    // Cell 2: x=1000, y=300, w=1000, h=300
    let mut c2 = [0u8; 27];
    c2[0] = 1;
    c2[1] = 1;
    c2[4..6].copy_from_slice(&1000u16.to_le_bytes());
    c2[6..8].copy_from_slice(&300u16.to_le_bytes());
    c2[8..10].copy_from_slice(&1000u16.to_le_bytes());
    c2[10..12].copy_from_slice(&300u16.to_le_bytes());
    c2[19..23].copy_from_slice(&[1, 1, 1, 1]);
    stream.extend_from_slice(&c2);
    // Cell paragraphs + Caption
    push_simple_text_para(&mut stream, "병합헤더");
    push_sentinel(&mut stream);
    push_simple_text_para(&mut stream, "좌셀");
    push_sentinel(&mut stream);
    push_simple_text_para(&mut stream, "우셀");
    push_sentinel(&mut stream);
    push_simple_text_para(&mut stream, "표 1. 요약");
    push_sentinel(&mut stream);

    // 10: TextBox (box_type=1)
    push_u16s(&mut stream, &mut n_chars, &[10, 0, 0, 10]);
    let mut tb_hdr = [0u8; 84];
    tb_hdr[42..44].copy_from_slice(&1000u16.to_le_bytes());
    tb_hdr[44..46].copy_from_slice(&400u16.to_le_bytes());
    tb_hdr[80..82].copy_from_slice(&1u16.to_le_bytes());
    tb_hdr[82..84].copy_from_slice(&1u16.to_le_bytes());
    stream.extend_from_slice(&tb_hdr);
    stream.extend_from_slice(&[0u8; 27]);
    push_simple_text_para(&mut stream, "글상자 내용");
    push_sentinel(&mut stream);
    push_sentinel(&mut stream); // empty caption

    // 10: Equation (box_type=2)
    push_u16s(&mut stream, &mut n_chars, &[10, 0, 0, 10]);
    let mut eq_hdr = [0u8; 84];
    eq_hdr[42..44].copy_from_slice(&800u16.to_le_bytes());
    eq_hdr[44..46].copy_from_slice(&300u16.to_le_bytes());
    eq_hdr[80..82].copy_from_slice(&1u16.to_le_bytes());
    eq_hdr[82..84].copy_from_slice(&2u16.to_le_bytes());
    stream.extend_from_slice(&eq_hdr);
    stream.extend_from_slice(&[0u8; 27]);
    push_simple_text_para(&mut stream, "E = m c^2");
    push_sentinel(&mut stream);
    push_sentinel(&mut stream);

    // 10: Button (box_type=3)
    push_u16s(&mut stream, &mut n_chars, &[10, 0, 0, 10]);
    let mut btn_hdr = [0u8; 84];
    btn_hdr[80..82].copy_from_slice(&1u16.to_le_bytes());
    btn_hdr[82..84].copy_from_slice(&3u16.to_le_bytes());
    stream.extend_from_slice(&btn_hdr);
    stream.extend_from_slice(&[0u8; 27]);
    push_simple_text_para(&mut stream, "확인");
    push_sentinel(&mut stream);
    push_sentinel(&mut stream);

    // 11: Embedded Picture linked to trailing id=1 PNG
    push_u16s(&mut stream, &mut n_chars, &[11, 0, 0, 11]);
    let mut pic_hdr = [0u8; 348];
    pic_hdr[26..28].copy_from_slice(&10u16.to_le_bytes()); // crop_left
    pic_hdr[42..44].copy_from_slice(&1200u16.to_le_bytes()); // width
    pic_hdr[44..46].copy_from_slice(&800u16.to_le_bytes()); // height
    pic_hdr[56] = 1; // Solid border
    pic_hdr[74..76].copy_from_slice(&2u16.to_le_bytes()); // Bottom caption
    pic_hdr[82] = 0; // raster pic
    pic_hdr[83..95].copy_from_slice(b"E$$00000.PNG");
    stream.extend_from_slice(&pic_hdr);
    push_simple_text_para(&mut stream, "그림 1");
    push_sentinel(&mut stream);

    // 11: Drawing Object Tree (pic_type=3, Group containing Line + TextBox)
    push_u16s(&mut stream, &mut n_chars, &[11, 0, 0, 11]);
    let mut draw_children = Vec::new();
    draw_children.extend_from_slice(&2u16.to_le_bytes()); // 2 children
    // Child 1: Line (kind=1)
    let mut ch_line = [0u8; 16];
    ch_line[0..2].copy_from_slice(&1u16.to_le_bytes());
    ch_line[6..8].copy_from_slice(&400u16.to_le_bytes());
    ch_line[8..10].copy_from_slice(&200u16.to_le_bytes());
    ch_line[10] = 4; // red
    ch_line[13] = 1; // solid
    draw_children.extend_from_slice(&ch_line);
    // Child 2: TextBox (kind=8)
    let mut tb_body = Vec::new();
    push_simple_text_para(&mut tb_body, "도형글");
    push_sentinel(&mut tb_body);
    let mut ch_tb = [0u8; 16];
    ch_tb[0..2].copy_from_slice(&8u16.to_le_bytes());
    ch_tb[6..8].copy_from_slice(&500u16.to_le_bytes());
    ch_tb[8..10].copy_from_slice(&300u16.to_le_bytes());
    ch_tb[14..16].copy_from_slice(&(tb_body.len() as u16).to_le_bytes());
    draw_children.extend_from_slice(&ch_tb);
    draw_children.extend_from_slice(&tb_body);

    let mut draw_root = Vec::new();
    let mut root_hdr = [0u8; 16];
    root_hdr[0..2].copy_from_slice(&7u16.to_le_bytes()); // Group
    root_hdr[6..8].copy_from_slice(&1000u16.to_le_bytes());
    root_hdr[8..10].copy_from_slice(&600u16.to_le_bytes());
    root_hdr[14..16].copy_from_slice(&(draw_children.len() as u16).to_le_bytes());
    draw_root.extend_from_slice(&root_hdr);
    draw_root.extend_from_slice(&draw_children);

    let mut dpic_hdr = [0u8; 348];
    dpic_hdr[0..4].copy_from_slice(&(draw_root.len() as u32).to_le_bytes());
    dpic_hdr[42..44].copy_from_slice(&1000u16.to_le_bytes());
    dpic_hdr[44..46].copy_from_slice(&600u16.to_le_bytes());
    dpic_hdr[82] = 3; // drawing tree
    stream.extend_from_slice(&dpic_hdr);
    stream.extend_from_slice(&draw_root);
    push_sentinel(&mut stream);

    // 11: OLE object (pic_type=2) linked to trailing CFB
    push_u16s(&mut stream, &mut n_chars, &[11, 0, 0, 11]);
    let mut ole_hdr = [0u8; 348];
    ole_hdr[42..44].copy_from_slice(&600u16.to_le_bytes());
    ole_hdr[44..46].copy_from_slice(&400u16.to_le_bytes());
    ole_hdr[82] = 2; // OLE
    stream.extend_from_slice(&ole_hdr);
    push_sentinel(&mut stream);

    // 14: Horizontal Rule
    push_u16s(&mut stream, &mut n_chars, &[14, 0, 0, 14]);
    let mut hr = [0u8; 84];
    hr[42..44].copy_from_slice(&3000u16.to_le_bytes());
    hr[44..46].copy_from_slice(&10u16.to_le_bytes());
    hr[80] = 1; // Solid
    stream.extend_from_slice(&hr);

    // 15: Hidden Comment
    push_u16s(&mut stream, &mut n_chars, &[15, 0, 0, 15]);
    stream.extend_from_slice(&[0u8; 8]);
    push_simple_text_para(&mut stream, "숨은 설명");
    push_sentinel(&mut stream);

    // 16: Footer (Odd pages)
    push_u16s(&mut stream, &mut n_chars, &[16, 0, 0, 16]);
    let mut hf = [0u8; 10];
    hf[8] = 1; // footer
    hf[9] = 2; // odd
    stream.extend_from_slice(&hf);
    push_simple_text_para(&mut stream, "홀수 꼬리말");
    push_sentinel(&mut stream);

    // 17: Footnote + Endnote
    push_u16s(&mut stream, &mut n_chars, &[17, 0, 0, 17]);
    let mut fn_hdr = [0u8; 14];
    fn_hdr[8..10].copy_from_slice(&1u16.to_le_bytes());
    fn_hdr[10..12].copy_from_slice(&0u16.to_le_bytes()); // footnote
    stream.extend_from_slice(&fn_hdr);
    push_simple_text_para(&mut stream, "각주 내용");
    push_sentinel(&mut stream);

    push_u16s(&mut stream, &mut n_chars, &[17, 0, 0, 17]);
    let mut en_hdr = [0u8; 14];
    en_hdr[8..10].copy_from_slice(&2u16.to_le_bytes());
    en_hdr[10..12].copy_from_slice(&1u16.to_le_bytes()); // endnote
    stream.extend_from_slice(&en_hdr);
    push_simple_text_para(&mut stream, "미주 내용");
    push_sentinel(&mut stream);

    // 18: AutoNum (Table = 4)
    push_u16s(&mut stream, &mut n_chars, &[18, 4, 3, 18]);
    // 19: NewNum (Page = 0, value = 10)
    push_u16s(&mut stream, &mut n_chars, &[19, 0, 10, 19]);
    // 20: PageNumPos (BottomCenter = 5, side_char = '-')
    push_u16s(&mut stream, &mut n_chars, &[20, 5, b'-' as u16, 20]);
    // 21: PageHide (hide_header | hide_footer) + starts_on = Odd (1)
    push_u16s(&mut stream, &mut n_chars, &[21, 0x03, 1, 21]);
    // 22: MailMerge
    push_u16s(&mut stream, &mut n_chars, &[22, 0, 0, 22]);
    let mut mm = [0u8; 20];
    mm[..5].copy_from_slice(b"EMAIL");
    stream.extend_from_slice(&mm);
    // 23: CharOverlap ('A', 'B')
    push_u16s(
        &mut stream,
        &mut n_chars,
        &[23, b'A' as u16, b'B' as u16, 0, 23],
    );
    // 25: Hyphen
    push_u16s(&mut stream, &mut n_chars, &[25, 1, 0, 25]);
    // 26: IndexMark
    let k1 = encode_hnchar_string("색인1");
    let k2 = encode_hnchar_string("하위");
    push_u16s(
        &mut stream,
        &mut n_chars,
        &[26, k1.len() as u16, k2.len() as u16, 26],
    );
    for u in k1.iter().chain(k2.iter()) {
        stream.extend_from_slice(&u.to_le_bytes());
    }
    // 28: Outline numbering
    push_u16s(&mut stream, &mut n_chars, &[28, 1, 2, 28]);
    // 29: Dutmal/Ruby
    let rm = encode_hnchar_string("漢字");
    let rr = encode_hnchar_string("한자");
    push_u16s(
        &mut stream,
        &mut n_chars,
        &[29, rm.len() as u16, rr.len() as u16, 29],
    );
    for u in rm.iter().chain(rr.iter()) {
        stream.extend_from_slice(&u.to_le_bytes());
    }
    // Terminate paragraph
    push_u16s(&mut stream, &mut n_chars, &[0x000D]);

    let mut default_cs = [0u8; 31];
    default_cs[0..2].copy_from_slice(&250u16.to_le_bytes());
    push_para_raw(&mut body, None, default_cs, 1, 0, 0x01, n_chars, &stream);
    push_sentinel(&mut body);

    // Trailing Additional Info Blocks:
    // id=1: Embedded PNG ("E$$00000.PNG")
    let mut pic_block = vec![0u8; 32];
    pic_block[..12].copy_from_slice(b"E$$00000.PNG");
    pic_block.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    body.extend_from_slice(&1u32.to_le_bytes());
    body.extend_from_slice(&(pic_block.len() as u32).to_le_bytes());
    body.extend_from_slice(&pic_block);

    // id=2: Nested CFB OLE container with non-zero Root Entry CLSID
    let mut cfb_buf = Cursor::new(Vec::new());
    {
        let mut comp = cfb::CompoundFile::create(&mut cfb_buf).unwrap();
        comp.create_stream("Contents")
            .unwrap()
            .write_all(b"OLE!")
            .unwrap();
    }
    let mut ole_bytes = cfb_buf.into_inner();
    // Patch the 16-byte Root Entry CLSID at the Root Entry directory record (+80 bytes from "R\0o\0o\0t\0")
    if let Some(root_off) = ole_bytes.windows(8).position(|w| w == b"R\0o\0o\0t\0")
        && root_off + 96 <= ole_bytes.len()
    {
        ole_bytes[root_off + 80..root_off + 96]
            .copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    }
    body.extend_from_slice(&2u32.to_le_bytes());
    body.extend_from_slice(&(ole_bytes.len() as u32).to_le_bytes());
    body.extend_from_slice(&ole_bytes);

    // id=0 terminator
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());

    let file = build_structured_file(
        [0u8; DOC_INFO_LEN],
        [0u8; SUMMARY_INFO_LEN],
        &[],
        &body,
        true,
    );
    let lossless = parse_hwp3_lossless(&file, None).unwrap();

    let sec = &lossless.document.sections[0];
    let para = &sec.paragraphs[0];
    assert!(para.page_break);
    let ext = lossless
        .paragraph_exts
        .get(&(0, 0))
        .expect("expected ParagraphExt");

    // Table with merged cells & caption
    assert_eq!(lossless.rich_tables.len(), 1);
    let rt = lossless.rich_tables.values().next().unwrap();
    assert_eq!(rt.row_count, 2);
    assert_eq!(rt.col_count, 2);
    assert_eq!(rt.rows[0][0].cell.col_span, 2);
    assert_eq!(rt.rows[0][0].cell.plain_text(), "병합헤더");
    assert_eq!(rt.rows[1][0].cell.plain_text(), "좌셀");
    assert_eq!(rt.rows[1][1].cell.plain_text(), "우셀");
    assert_eq!(rt.caption.as_ref().unwrap().side, CaptionSide::Top);
    assert_eq!(
        rt.caption.as_ref().unwrap().paragraphs[0].plain_text(),
        "표 1. 요약"
    );

    // Equation, TextBox, Picture (linked!), Drawing Group, Horizontal Rule, Footnote & Endnote
    assert!(para.runs.iter().any(
        |r| matches!(&r.control, Some(InlineControl::Equation(e)) if e.script == "E = m c^2")
    ));
    assert!(para.runs.iter().any(|r| matches!(&r.control, Some(InlineControl::TextBox(t)) if t.paragraphs[0].plain_text() == "글상자 내용")));
    assert!(para.runs.iter().any(|r| matches!(&r.control, Some(InlineControl::Picture(p)) if p.bin_item_id == 1 && p.alt_text == "E$$00000.PNG")));
    assert!(
        para.runs.iter().any(
            |r| matches!(&r.control, Some(InlineControl::Shape(s)) if s.kind == ShapeKind::Line)
        )
    );
    assert!(para.runs.iter().any(|r| matches!(&r.control, Some(InlineControl::Footnote(f)) if !f.is_endnote && f.paragraphs[0].plain_text() == "각주 내용")));
    assert!(para.runs.iter().any(|r| matches!(&r.control, Some(InlineControl::Footnote(f)) if f.is_endnote && f.paragraphs[0].plain_text() == "미주 내용")));
    assert!(para.runs.iter().any(|r| matches!(&r.control, Some(InlineControl::Field(f)) if f.kind == FieldKind::ClickHere && f.text == "김철수")));

    // Footer Odd
    assert_eq!(sec.footers.len(), 1);
    assert_eq!(sec.footers[0].target, ApplyPageTarget::Odd);
    assert_eq!(sec.footers[0].paragraphs[0].plain_text(), "홀수 꼬리말");

    // Rich controls in ParagraphExt
    assert!(
        ext.rich_controls
            .iter()
            .any(|c| matches!(c, RichInlineControl::Bookmark(b) if b.name == "intro"))
    );
    assert!(ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::HiddenComment(h) if h.paragraphs[0].plain_text() == "숨은 설명")));
    assert!(ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::AutoNum(a) if a.kind == AutoNumKind::Table && a.assigned_number == 3)));
    assert!(
        ext.rich_controls
            .iter()
            .any(|c| matches!(c, RichInlineControl::NewNum(n) if n.number == 10))
    );
    assert!(ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::PageNumPos(p) if p.position == PageNumPosition::BottomCenter && p.dash)));
    assert!(
        ext.rich_controls.iter().any(
            |c| matches!(c, RichInlineControl::PageHiding(h) if h.hide_header && h.hide_footer)
        )
    );
    assert!(ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::PageNumCtrl(c) if c.page_starts_on == ApplyPageTarget::Odd)));
    assert!(ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::Field(f) if f.kind == RichFieldKind::MailMerge && f.name == "EMAIL")));
    assert!(
        ext.rich_controls
            .iter()
            .any(|c| matches!(c, RichInlineControl::CharOverlap(o) if o.chars == "AB"))
    );
    assert!(ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::IndexMark(i) if i.first_key == "색인1" && i.second_key == "하위")));
    assert!(ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::Ruby(r) if r.main_text == "漢字" && r.ruby_text == "한자")));
    assert!(ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::Shape(s) if matches!(&s.geometry, DrawingGeometry::Form(f) if f.kind == FormControlKind::Button && f.caption == "확인"))));
    assert!(ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::Shape(s) if matches!(&s.geometry, DrawingGeometry::Container(g) if g.children.len() == 2))));
    assert!(ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::Shape(s) if matches!(&s.geometry, DrawingGeometry::Picture(p) if p.bin_data_id == 1 && p.crop.left == 40 && p.border_edge.style == BorderLineStyle::Solid))));
    assert!(ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::Shape(s) if matches!(&s.geometry, DrawingGeometry::Ole(o) if o.bin_data_id == 2 && o.root_clsid == Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16])))));

    // BinData + RichBinData (PNG + OLE storage)
    assert_eq!(lossless.document.doc_info.bin_data.len(), 2);
    assert_eq!(lossless.doc_info_ext.rich_bin_data[0].extension, "png");
    assert_eq!(
        lossless.doc_info_ext.rich_bin_data[1].data_type,
        BinDataType::Storage
    );
}

#[test]
fn hwp3_compression_and_encryption_edge_cases() {
    // 1. Truncated compressed stream (0 bytes after summary)
    let mut trunc = Vec::new();
    trunc.extend_from_slice(HWP3_SIGNATURE);
    let mut di = [0u8; DOC_INFO_LEN];
    di[124] = 1; // compressed
    trunc.extend_from_slice(&di);
    trunc.extend_from_slice(&[0u8; SUMMARY_INFO_LEN]);
    let err = parse_hwp3(&trunc).unwrap_err();
    assert!(matches!(err.root_cause(), Hwp2xError::InvalidFormat(_)));

    // 2. Corrupt deflate payload
    let mut corrupt = trunc.clone();
    corrupt.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    let err = parse_hwp3(&corrupt).unwrap_err();
    assert!(matches!(err.root_cause(), Hwp2xError::InvalidFormat(_)));

    // 3. Zip-bomb ratio guard (4 MiB of zeros compresses to ~4 KiB -> >256x ratio)
    let zeros = vec![0u8; 4 * 1024 * 1024];
    let bomb = build_structured_file(
        [0u8; DOC_INFO_LEN],
        [0u8; SUMMARY_INFO_LEN],
        &[],
        &zeros,
        true,
    );
    let err = parse_hwp3(&bomb).unwrap_err();
    assert!(
        matches!(err.root_cause(), Hwp2xError::LimitExceeded(msg) if msg.contains("ratio")),
        "expected zip-bomb ratio rejection, got: {err:?}"
    );

    // 4. Encrypted document without password vs with password
    let mut enc_di = [0u8; DOC_INFO_LEN];
    enc_di[96..98].copy_from_slice(&2u16.to_le_bytes());
    let enc_file = build_structured_file(enc_di, [0u8; SUMMARY_INFO_LEN], &[], b"cipher", false);
    let err_no_pw = parse_hwp3_with_password(&enc_file, None).unwrap_err();
    assert!(
        matches!(err_no_pw.root_cause(), Hwp2xError::Unsupported(msg) if msg.contains("PasswordRequired"))
    );
    let err_with_pw = parse_hwp3_with_password(&enc_file, Some("secret")).unwrap_err();
    assert!(
        matches!(err_with_pw.root_cause(), Hwp2xError::Unsupported(msg) if msg.contains("WrongPassword"))
    );
}

#[test]
fn real_sample_hwp3_sample_full_lossless_parse() {
    let Some(dir) = samples_dir() else {
        return;
    };
    let path = dir.join("hwp3-sample.hwp");
    if !path.exists() {
        return;
    }
    let bytes = std::fs::read(&path).unwrap();
    let lossless = parse_hwp3_lossless(&bytes, None).unwrap();
    let doc = &lossless.document;
    let sec = &doc.sections[0];

    // Verify exact top-level paragraph count and text decoding
    assert_eq!(sec.paragraphs.len(), 195);
    assert!(
        sec.paragraphs[0]
            .plain_text()
            .contains("Creating Linux Virtual Servers")
    );

    // Verify 7-script font table & 11-entry style table
    assert_eq!(
        lossless
            .doc_info_ext
            .fonts_by_script
            .bucket(ScriptGroup::Hangul)
            .len(),
        5
    );
    assert_eq!(
        lossless
            .doc_info_ext
            .fonts_by_script
            .bucket(ScriptGroup::Latin)
            .len(),
        5
    );
    assert_eq!(
        lossless
            .doc_info_ext
            .fonts_by_script
            .bucket(ScriptGroup::Hanja)
            .len(),
        3
    );
    assert_eq!(doc.doc_info.fonts[0].name, "신명조");
    assert_eq!(doc.doc_info.styles.len(), 11);
    assert_eq!(doc.doc_info.styles[0].name, "바탕글");

    // Verify KSC 5601 Hanja decoding ("代理人")
    let all_text: String = sec
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        all_text.contains("代理人"),
        "expected KSC 5601 Hanja 代理人 in hwp3-sample.hwp"
    );

    // Verify 6 tables including the 22-cell merged-cell table (5 rows x 6 cols, row0 col_span=6, row2 col0 row_span=2)
    assert_eq!(lossless.rich_tables.len(), 6);
    let first_tbl = lossless.rich_tables.values().next().unwrap();
    assert_eq!(first_tbl.row_count, 5);
    assert_eq!(first_tbl.col_count, 6);
    assert_eq!(first_tbl.rows[0][0].cell.col_span, 6);
    assert_eq!(first_tbl.rows[2][0].cell.row_span, 2);

    // Verify 5 embedded pictures extracted from trailing Additional Info Blocks and linked!
    assert_eq!(doc.doc_info.bin_data.len(), 5);
    assert_eq!(doc.doc_info.bin_data[0].name, "E$$00000.JPG");
    assert_eq!(doc.doc_info.bin_data[0].ext, "jpg");
    assert_eq!(lossless.doc_info_ext.rich_bin_data.len(), 5);

    // Verify header/footer with embedded linked picture
    assert_eq!(sec.headers.len() + sec.footers.len(), 1);
    let hf_has_linked_pic = sec
        .headers
        .iter()
        .chain(sec.footers.iter())
        .flat_map(|h| &h.paragraphs)
        .flat_map(|p| &p.runs)
        .any(|r| matches!(&r.control, Some(InlineControl::Picture(pic)) if pic.bin_item_id == 1));
    assert!(
        hf_has_linked_pic,
        "expected E$$00000.JPG linked inside header/footer"
    );

    // Verify trailing unknown info blocks (id=4, 5, 6) preserved
    assert!(lossless.preservation.raw_records.len() >= 3);
}

#[test]
fn real_sample_hwp3_sample5_full_lossless_parse() {
    let Some(dir) = samples_dir() else {
        return;
    };
    let path = dir.join("hwp3-sample5.hwp");
    if !path.exists() {
        return;
    }
    let bytes = std::fs::read(&path).unwrap();
    let lossless = parse_hwp3_lossless(&bytes, None).unwrap();
    let doc = &lossless.document;
    let sec = &doc.sections[0];

    assert_eq!(sec.paragraphs.len(), 1931);
    assert_eq!(doc.doc_info.styles.len(), 16);
    assert_eq!(doc.doc_info.styles[0].name, "바탕글");
    assert_eq!(doc.doc_info.styles[2].name, "개요 1");

    // 7 embedded GIF pictures extracted & linked
    assert_eq!(doc.doc_info.bin_data.len(), 7);
    assert!(doc.doc_info.bin_data.iter().all(|b| b.ext == "gif"));
    let linked_pic_count = sec
        .paragraphs
        .iter()
        .flat_map(|p| &p.runs)
        .filter(|r| matches!(&r.control, Some(InlineControl::Picture(p)) if p.bin_item_id > 0))
        .count();
    assert_eq!(linked_pic_count, 7);

    // Trailing blocks (id=4, 5, 6) preserved
    assert!(lossless.preservation.raw_records.len() >= 3);
}

#[test]
fn real_sample_hwp3_password_123456_detection_and_header_inspection() {
    let Some(dir) = samples_dir() else {
        return;
    };
    let path = dir.join("HWP3-password-123456.hwp");
    if !path.exists() {
        return;
    }
    let bytes = std::fs::read(&path).unwrap();

    // Unencrypted header, summary, and pre-body bookmark info block are cleanly parseable
    let hdr = Hwp3DocInfoHeader::parse(&bytes[30..30 + DOC_INFO_LEN]).unwrap();
    assert_eq!(hdr.encryption_mode, 2);
    assert!(hdr.compressed);
    assert_eq!(hdr.info_block_len, 422);

    let (sum, sum_info) =
        parse_document_summary(&bytes[30 + DOC_INFO_LEN..30 + DOC_INFO_LEN + SUMMARY_INFO_LEN]);
    assert!(
        sum.title.contains("97"),
        "unexpected title: {:?}",
        sum.title
    );
    assert!(
        sum_info.author.contains("한글과컴퓨터"),
        "unexpected author: {:?}",
        sum_info.author
    );

    let pre_start = 30 + DOC_INFO_LEN + SUMMARY_INFO_LEN;
    let pre = parse_pre_body_info_blocks(&bytes[pre_start..pre_start + hdr.info_block_len]);
    assert_eq!(pre.bookmarks.len(), 11);

    // Parser rejects encrypted body clearly for both None and Some("123456")
    let err_none = parse_hwp3(&bytes).unwrap_err();
    assert!(
        matches!(err_none.root_cause(), Hwp2xError::Unsupported(msg) if msg.contains("PasswordRequired"))
    );
    let err_pw = parse_hwp3_with_password(&bytes, Some("123456")).unwrap_err();
    assert!(
        matches!(err_pw.root_cause(), Hwp2xError::Unsupported(msg) if msg.contains("WrongPassword"))
    );
}
