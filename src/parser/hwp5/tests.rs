//! Comprehensive deep unit & black-box tests for `parser::hwp5`.

use crate::model::{
    ApplyPageTarget, ArrowSize, ArrowStyle, BinDataItem, BorderLineStyle, CaptionSide,
    CellBreakMode, CellLineWrap, CharOverlapBorder, ChartKind, CheckState, ColumnDirection,
    ColumnType, DiagonalShape, DrawingGeometry, EquationLineMode, FormControlKind,
    LineNumberRestart, NumberFormat, PageBorderBasis, PageFillArea, PageNumPosition,
    ParameterValue, RichBorderFill, RichFieldKind, RichInlineControl, RubyAlign, RubyPosition,
    ScrollBarOrientation, SeparatorLength, TextArtAlign, TextArtShapeType, TrackChangeMarkerKind,
    VerticalAlign, VerticalTextMode,
};
use crate::parser::hwp5::record::{encode_utf16le, tags, write_record};
use crate::parser::hwp5::{docinfo, parse_hwp5_lossless, section, shapes};
use crate::units::{ColorRef, HwpUnit};
use std::io::{Cursor, Write};
use std::path::PathBuf;

fn make_para_header(char_count: u32, is_last: bool) -> Vec<u8> {
    let mut ph = vec![0u8; 22];
    let wire = (char_count & 0x7FFF_FFFF) | if is_last { 0x8000_0000 } else { 0 };
    ph[0..4].copy_from_slice(&wire.to_le_bytes());
    ph
}

fn ctrl_wire(id: [u8; 4]) -> [u8; 4] {
    [id[3], id[2], id[1], id[0]]
}

#[test]
fn parses_all_30_plus_ctrl_ids_and_secd_furniture() {
    let mut raw = Vec::new();
    write_record(&mut raw, tags::PARA_HEADER, 0, &make_para_header(16, true));
    write_record(&mut raw, tags::PARA_CHAR_SHAPE, 1, &[0u8; 8]);

    // 1. secd with PAGE_DEF, 28B FootnoteShape, 30B EndnoteShape, 3x PAGE_BORDER_FILL, LINE_NUMBER_SHAPE, MasterPage
    let mut secd_ch = vec![0u8; 30];
    secd_ch[0..4].copy_from_slice(&ctrl_wire(*b"secd"));
    secd_ch[4..8].copy_from_slice(&((1u32 << 2) | (1u32 << 16)).to_le_bytes()); // hide_master_page + vertical
    secd_ch[8..10].copy_from_slice(&2000u16.to_le_bytes()); // col spacing
    secd_ch[14..18].copy_from_slice(&4000u32.to_le_bytes()); // default tab
    secd_ch[20..22].copy_from_slice(&5u16.to_le_bytes()); // page start = 5
    write_record(&mut raw, tags::CTRL_HEADER, 1, &secd_ch);

    let mut page_def = vec![0u8; 40];
    page_def[0..4].copy_from_slice(&59528u32.to_le_bytes());
    page_def[4..8].copy_from_slice(&84188u32.to_le_bytes());
    page_def[36..40].copy_from_slice(&((1u32 << 0) | (1u32 << 1)).to_le_bytes()); // landscape + DuplexSided
    write_record(&mut raw, tags::PAGE_DEF, 2, &page_def);

    // 28B FootnoteShape (1st)
    let mut fn_shape = vec![0u8; 28];
    fn_shape[0..4].copy_from_slice(&(1u32 | (1u32 << 12)).to_le_bytes()); // CircledDigit + superscript
    fn_shape[8..10].copy_from_slice(&(')' as u16).to_le_bytes());
    fn_shape[10..12].copy_from_slice(&3u16.to_le_bytes()); // start = 3
    fn_shape[12..16].copy_from_slice(&(-2i32).to_le_bytes()); // FiveCm
    fn_shape[22] = 1; // Solid
    fn_shape[23] = 4; // 0.25mm
    fn_shape[24..28].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
    write_record(&mut raw, tags::FOOTNOTE_SHAPE, 2, &fn_shape);

    // 30B EndnoteShape (2nd) with 2B undocumented unknown field
    let mut en_shape = vec![0u8; 30];
    en_shape[0..4].copy_from_slice(&(2u32 | (1u32 << 8)).to_le_bytes()); // UpperRoman + EndOfSection
    en_shape[10..12].copy_from_slice(&1u16.to_le_bytes());
    en_shape[12..16].copy_from_slice(&(-3i32).to_le_bytes()); // FullColumn
    en_shape[22..24].copy_from_slice(&0x1234u16.to_le_bytes()); // raw_unknown
    en_shape[24] = 2; // Dash
    en_shape[25] = 5; // 0.3mm
    en_shape[26..30].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
    write_record(&mut raw, tags::FOOTNOTE_SHAPE, 2, &en_shape);

    // 3x PAGE_BORDER_FILL (Both, Even, Odd)
    for (idx, bf_id) in [(0usize, 1u16), (1, 2), (2, 3)] {
        let mut pbf = vec![0u8; 14];
        pbf[0..4].copy_from_slice(&(1u32 | (1u32 << 1) | (2u32 << 3)).to_le_bytes()); // PaperBased | header_inside | Content
        pbf[12..14].copy_from_slice(&bf_id.to_le_bytes());
        write_record(&mut raw, tags::PAGE_BORDER_FILL, 2, &pbf);
        let _ = idx;
    }

    // LINE_NUMBER_SHAPE
    let mut lns = vec![0u8; 16];
    lns[0..4].copy_from_slice(&1u32.to_le_bytes()); // RestartPage
    lns[4..8].copy_from_slice(&5u32.to_le_bytes()); // count_by = 5
    lns[8..12].copy_from_slice(&1500i32.to_le_bytes());
    lns[12..16].copy_from_slice(&10u32.to_le_bytes());
    write_record(&mut raw, tags::LINE_NUMBER_SHAPE, 2, &lns);

    // MasterPage LIST_HEADER + sibling PARA_HEADER
    let mut mp_lh = vec![0u8; 18];
    mp_lh[0..2].copy_from_slice(&1u16.to_le_bytes());
    mp_lh[6..10].copy_from_slice(&(1u32 | (1u32 << 2) | (1u32 << 3)).to_le_bytes()); // Even | overlap | master_front
    write_record(&mut raw, tags::LIST_HEADER, 2, &mp_lh);
    write_record(&mut raw, tags::PARA_HEADER, 2, &make_para_header(6, true));
    let mut mp_txt = encode_utf16le("바탕쪽");
    mp_txt.extend_from_slice(&13u16.to_le_bytes());
    write_record(&mut raw, tags::PARA_TEXT, 3, &mp_txt);
    write_record(&mut raw, tags::PARA_CHAR_SHAPE, 3, &[0u8; 8]);

    // 2. cold with 32768 proportional weights + styled separator
    let mut cold = Vec::new();
    cold.extend_from_slice(&ctrl_wire(*b"cold"));
    // BalancedNewspaper(1) | count=2 (<<2) | RightToLeft(1<<10) | same_width=false
    let col_props: u16 = 1 | (2 << 2) | (1 << 10);
    cold.extend_from_slice(&col_props.to_le_bytes());
    cold.extend_from_slice(&2000u16.to_le_bytes()); // gap
    // 2 proportional (w, g) pairs summing to 32768: (12000, 768) + (20000, 0)
    cold.extend_from_slice(&12000u16.to_le_bytes());
    cold.extend_from_slice(&768u16.to_le_bytes());
    cold.extend_from_slice(&20000u16.to_le_bytes());
    cold.extend_from_slice(&0u16.to_le_bytes());
    cold.extend_from_slice(&0u16.to_le_bytes()); // props2
    cold.push(3); // BorderLineStyle::Dot
    cold.push(4); // 0.25mm
    cold.extend_from_slice(&0x0011_2233u32.to_le_bytes());
    write_record(&mut raw, tags::CTRL_HEADER, 1, &cold);

    // 3. atno, nwno, pgnp, pgct, pghd
    let mut atno = vec![0u8; 16];
    atno[0..4].copy_from_slice(&ctrl_wire(*b"atno"));
    atno[4..8].copy_from_slice(&(4u32 | (8u32 << 4) | (1u32 << 12)).to_le_bytes()); // Table | HangulSyllable | sup
    atno[8..10].copy_from_slice(&2u16.to_le_bytes());
    write_record(&mut raw, tags::CTRL_HEADER, 1, &atno);

    let mut nwno = vec![0u8; 10];
    nwno[0..4].copy_from_slice(&ctrl_wire(*b"nwno"));
    nwno[4..8].copy_from_slice(&0u32.to_le_bytes()); // Page
    nwno[8..10].copy_from_slice(&10u16.to_le_bytes());
    write_record(&mut raw, tags::CTRL_HEADER, 1, &nwno);

    let mut pgnp = vec![0u8; 12];
    pgnp[0..4].copy_from_slice(&ctrl_wire(*b"pgnp"));
    pgnp[4..8].copy_from_slice(&(3u32 | (5u32 << 8)).to_le_bytes()); // LowerRoman | BottomCenter(5)
    pgnp[8..10].copy_from_slice(&('-' as u16).to_le_bytes());
    write_record(&mut raw, tags::CTRL_HEADER, 1, &pgnp);

    let mut pgct = vec![0u8; 8];
    pgct[0..4].copy_from_slice(&ctrl_wire(*b"pgct"));
    pgct[4..8].copy_from_slice(&2u32.to_le_bytes()); // Odd
    write_record(&mut raw, tags::CTRL_HEADER, 1, &pgct);

    let mut pghd = vec![0u8; 8];
    pghd[0..4].copy_from_slice(&ctrl_wire(*b"pghd"));
    pghd[4..8].copy_from_slice(&0x3Fu32.to_le_bytes()); // hide all 6
    write_record(&mut raw, tags::CTRL_HEADER, 1, &pghd);

    // 4. tcmt (HiddenComment)
    write_record(&mut raw, tags::CTRL_HEADER, 1, &ctrl_wire(*b"tcmt"));
    write_record(&mut raw, tags::PARA_HEADER, 2, &make_para_header(4, true));
    let mut c_txt = encode_utf16le("숨김");
    c_txt.extend_from_slice(&13u16.to_le_bytes());
    write_record(&mut raw, tags::PARA_TEXT, 3, &c_txt);
    write_record(&mut raw, tags::PARA_CHAR_SHAPE, 3, &[0u8; 8]);

    // 5. bokm + CTRL_DATA (tag 87)
    write_record(&mut raw, tags::CTRL_HEADER, 1, &ctrl_wire(*b"bokm"));
    let mut bcd = Vec::new();
    bcd.extend_from_slice(&1u16.to_le_bytes());
    bcd.extend_from_slice(&1i16.to_le_bytes());
    bcd.extend_from_slice(&0x4000u16.to_le_bytes());
    bcd.extend_from_slice(&0x0001u16.to_le_bytes());
    let bname = encode_utf16le("SecBookmark");
    bcd.extend_from_slice(&((bname.len() / 2) as u16).to_le_bytes());
    bcd.extend_from_slice(&bname);
    write_record(&mut raw, tags::CTRL_DATA, 2, &bcd);

    // 6. idxm, tdut (Ruby), tcps (CharOverlap), tcin (TrackChangeMarker)
    let mut idxm = Vec::new();
    idxm.extend_from_slice(&ctrl_wire(*b"idxm"));
    let k1 = encode_utf16le("색인1");
    let k2 = encode_utf16le("색인2");
    idxm.extend_from_slice(&((k1.len() / 2) as u16).to_le_bytes());
    idxm.extend_from_slice(&k1);
    idxm.extend_from_slice(&((k2.len() / 2) as u16).to_le_bytes());
    idxm.extend_from_slice(&k2);
    write_record(&mut raw, tags::CTRL_HEADER, 1, &idxm);

    let mut dut = Vec::new();
    dut.extend_from_slice(&ctrl_wire(*b"tdut"));
    dut.extend_from_slice(&1u32.to_le_bytes()); // Bottom
    dut.extend_from_slice(&3u32.to_le_bytes()); // Center
    let dm = encode_utf16le("大韓");
    let dr = encode_utf16le("대한");
    dut.extend_from_slice(&((dm.len() / 2) as u16).to_le_bytes());
    dut.extend_from_slice(&dm);
    dut.extend_from_slice(&((dr.len() / 2) as u16).to_le_bytes());
    dut.extend_from_slice(&dr);
    dut.extend_from_slice(&60u32.to_le_bytes()); // sz_ratio = 60
    write_record(&mut raw, tags::CTRL_HEADER, 1, &dut);

    let mut tcps = Vec::new();
    tcps.extend_from_slice(&ctrl_wire(*b"tcps"));
    let ov_u = encode_utf16le("①");
    tcps.extend_from_slice(&((ov_u.len() / 2) as u16).to_le_bytes());
    tcps.extend_from_slice(&ov_u);
    tcps.extend_from_slice(&1u32.to_le_bytes()); // Circle
    tcps.extend_from_slice(&80i32.to_le_bytes());
    tcps.extend_from_slice(&110i32.to_le_bytes());
    tcps.push(1);
    tcps.extend_from_slice(&2u32.to_le_bytes());
    write_record(&mut raw, tags::CTRL_HEADER, 1, &tcps);

    let mut tcin = vec![0u8; 12];
    tcin[0..4].copy_from_slice(&ctrl_wire(*b"tcin"));
    tcin[4..8].copy_from_slice(&42u32.to_le_bytes());
    write_record(&mut raw, tags::CTRL_HEADER, 1, &tcin);

    // 7. Fields (`%hlk`, `%dte`, `%frm`, `%sum`, `%xrf`, `%mmg`, `%bib`, `%idx`, `%%me` + MEMO_LIST)
    for (fid, cmd) in [
        (*b"%hlk", "https://hwp2x.org"),
        (*b"%dte", "yyyy-MM-dd"),
        (*b"%frm", "SUM(A1:A3)"),
        (*b"%sum", "title"),
        (*b"%xrf", "ref1"),
        (*b"%mmg", "recipient"),
        (*b"%bib", "cite1"),
        (*b"%idx", "idx1"),
    ] {
        let mut fc = Vec::new();
        fc.extend_from_slice(&ctrl_wire(fid));
        fc.extend_from_slice(&0u32.to_le_bytes());
        fc.push(0);
        let cu = encode_utf16le(cmd);
        fc.extend_from_slice(&((cu.len() / 2) as u16).to_le_bytes());
        fc.extend_from_slice(&cu);
        fc.extend_from_slice(&[0u8; 12]);
        write_record(&mut raw, tags::CTRL_HEADER, 1, &fc);
    }

    // Memo field (`%%me`) + MEMO_LIST (tag 93)
    let mut me = vec![0u8; 23];
    me[0..4].copy_from_slice(&ctrl_wire(*b"%%me"));
    write_record(&mut raw, tags::CTRL_HEADER, 1, &me);
    write_record(&mut raw, tags::MEMO_LIST, 2, &7u32.to_le_bytes());
    write_record(&mut raw, tags::PARA_HEADER, 2, &make_para_header(5, true));
    let mut m_txt = encode_utf16le("메모내용");
    m_txt.extend_from_slice(&13u16.to_le_bytes());
    write_record(&mut raw, tags::PARA_TEXT, 3, &m_txt);
    write_record(&mut raw, tags::PARA_CHAR_SHAPE, 3, &[0u8; 8]);

    // 8. Unknown CtrlID preserved verbatim
    write_record(&mut raw, tags::CTRL_HEADER, 1, &ctrl_wire(*b"z999"));

    let mut next_tid = 0u32;
    let parsed = section::parse_section_lossless(0, &raw, &[], &[], &mut next_tid)
        .expect("parse all controls");
    let sd = &parsed.section_def;
    let p_ext = &parsed.paragraph_exts[&0];

    // Verify SectionDef furniture
    assert_eq!(sd.start_numbers.page, 5);
    assert_eq!(sd.text_direction, VerticalTextMode::VerticalRotateLatin);
    assert!(sd.page_def.page.landscape);
    assert_eq!(sd.footnote_shape.number_format, NumberFormat::CircledDigit);
    assert_eq!(sd.footnote_shape.separator_length, SeparatorLength::FiveCm);
    assert_eq!(sd.endnote_shape.number_format, NumberFormat::UpperRoman);
    assert_eq!(sd.endnote_shape.raw_unknown, Some(0x1234));
    assert_eq!(sd.page_border_fills[0].basis, PageBorderBasis::PaperBased);
    assert_eq!(sd.page_border_fills[0].fill_area, PageFillArea::Content);
    assert_eq!(sd.page_border_fills[2].border_fill_id, 3);
    let lns_p = sd.line_number_shape.expect("line_number_shape");
    assert_eq!(lns_p.restart_type, LineNumberRestart::RestartPage);
    assert_eq!(lns_p.count_by, 5);
    assert_eq!(sd.master_pages.len(), 1);
    assert!(sd.master_pages[0].master_front);
    assert_eq!(sd.master_pages[0].paragraphs[0].plain_text(), "바탕쪽");

    // Verify ColDef proportional weights + Dot separator
    assert_eq!(sd.col_def.column_type, ColumnType::BalancedNewspaper);
    assert_eq!(sd.col_def.direction, ColumnDirection::RightToLeft);
    assert_eq!(
        sd.col_def.proportional_weights,
        Some(vec![(12000, 768), (20000, 0)])
    );
    assert_eq!(sd.col_def.separator_line.style, BorderLineStyle::Dot);

    // Verify inline rich controls
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::AutoNum(a) if a.format == NumberFormat::HangulSyllable && a.assigned_number == 2
    )));
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::NewNum(n) if n.number == 10
    )));
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::PageNumPos(p) if p.position == PageNumPosition::BottomCenter && p.dash
    )));
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::PageNumCtrl(p) if p.page_starts_on == ApplyPageTarget::Odd
    )));
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::PageHiding(h) if h.hide_header && h.hide_page_num
    )));
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::HiddenComment(hc) if hc.paragraphs[0].plain_text() == "숨김"
    )));
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::Bookmark(b) if b.name == "SecBookmark"
    )));
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::IndexMark(im) if im.first_key == "색인1" && im.second_key == "색인2"
    )));
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::Ruby(r) if r.main_text == "大韓" && r.ruby_text == "대한" && r.pos_type == RubyPosition::Bottom && r.align == RubyAlign::Center && r.sz_ratio == 60
    )));
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::CharOverlap(o) if o.chars == "①" && o.border_type == CharOverlapBorder::Circle
    )));
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::Memo(m) if m.number == 7 && m.paragraphs[0].plain_text() == "메모내용"
    )));
    assert!(p_ext.rich_controls.iter().any(|c| matches!(
        c,
        RichInlineControl::Unknown(u) if u.ctrl_id == *b"z999"
    )));
    assert_eq!(p_ext.track_change_markers.len(), 1);
    assert_eq!(p_ext.track_change_markers[0].tc_id, 42);
    assert_eq!(
        p_ext.track_change_markers[0].kind,
        TrackChangeMarkerKind::InsertBegin
    );

    // Check all 8 field kinds decoded cleanly
    let field_kinds: Vec<RichFieldKind> = p_ext
        .rich_controls
        .iter()
        .filter_map(|c| match c {
            RichInlineControl::Field(f) => Some(f.kind.clone()),
            _ => None,
        })
        .collect();
    for expected in [
        RichFieldKind::Hyperlink,
        RichFieldKind::Date,
        RichFieldKind::Formula,
        RichFieldKind::Summary,
        RichFieldKind::CrossRef,
        RichFieldKind::MailMerge,
        RichFieldKind::Bibliography,
        RichFieldKind::Index,
        RichFieldKind::Memo,
    ] {
        assert!(
            field_kinds.contains(&expected),
            "missing field kind {expected:?}"
        );
    }
}

#[test]
fn parses_all_7_classic_form_controls_shapes_picture_crop_textart_and_rich_table() {
    // 1. All 7 classic FormObject controls
    for (fourcc, props, expected_kind) in [
        (b"+pb ", "Name=btn1;Caption=확인;", FormControlKind::Button),
        (
            b"+cb ",
            "Name=chk1;Caption=선택;Value=1;",
            FormControlKind::CheckBox,
        ),
        (
            b"+rb ",
            "Name=rad1;Caption=옵션A;Value=1;",
            FormControlKind::RadioButton,
        ),
        (
            b"+cmb",
            "Name=cmb1;Items=서울|부산|대구;",
            FormControlKind::ComboBox,
        ),
        (
            b"+lb ",
            "Name=lst1;Items=항목1|항목2;",
            FormControlKind::ListBox,
        ),
        (
            b"+ed ",
            "Name=edt1;Text=입력값;Multiline=true;ReadOnly=1;",
            FormControlKind::Edit,
        ),
        (
            b"+sb ",
            "Name=scr1;Orientation=Horizontal;Min=0;Max=200;Value=50;PageStep=25;",
            FormControlKind::ScrollBar,
        ),
    ] {
        let mut buf = Vec::new();
        buf.extend_from_slice(&ctrl_wire(*fourcc));
        buf.extend_from_slice(&ctrl_wire(*fourcc));
        let u = encode_utf16le(props);
        buf.extend_from_slice(&((u.len() / 2) as u16).to_le_bytes());
        buf.extend_from_slice(&u);
        let parsed = shapes::parse_form_record(&buf);
        assert_eq!(parsed.kind, expected_kind);
        assert!(!parsed.name.is_empty());
        if expected_kind == FormControlKind::CheckBox {
            assert_eq!(parsed.check_state, CheckState::Checked);
        }
        if expected_kind == FormControlKind::ComboBox {
            assert_eq!(parsed.items, vec!["서울", "부산", "대구"]);
        }
        if expected_kind == FormControlKind::Edit {
            assert!(parsed.multiline && parsed.read_only);
        }
        if expected_kind == FormControlKind::ScrollBar {
            assert_eq!(parsed.scroll_orientation, ScrollBarOrientation::Horizontal);
            assert_eq!(parsed.scroll_max, 200);
            assert_eq!(parsed.scroll_value, 50);
            assert_eq!(parsed.scroll_page_step, 25);
        }
    }

    // 2. SHAPE_COMPONENT arrowheads + LINE + RECTANGLE (rounded) + PICTURE (interleaved corners + crop + glow) + TEXTART
    let mut sc = vec![0u8; 8 + 42 + 2 + 48 + 13];
    sc[0..4].copy_from_slice(&ctrl_wire(*b"$lin"));
    sc[4..8].copy_from_slice(&ctrl_wire(*b"$lin"));
    sc[8 + 20..8 + 24].copy_from_slice(&5000i32.to_le_bytes());
    sc[8 + 24..8 + 28].copy_from_slice(&(-1000i32).to_le_bytes());
    let line_off = 8 + 42 + 2 + 48;
    sc[line_off..line_off + 4].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // blue
    sc[line_off + 4..line_off + 8].copy_from_slice(&140i32.to_le_bytes());
    // Solid(1) | head Arrow(1<<10) | tail FilledDiamond(7<<16) | head MediumLarge(5<<22) | tail LargeLarge(8<<26) | head_filled | tail_filled
    let b_attr: u32 = 1 | (1 << 10) | (7 << 16) | (5 << 22) | (8 << 26) | (1 << 30) | (1 << 31);
    sc[line_off + 8..line_off + 12].copy_from_slice(&b_attr.to_le_bytes());
    let (parsed_sc, compact) = shapes::parse_shape_component(&sc);
    assert!(!compact);
    assert_eq!(parsed_sc.current_height, -1000);
    assert!(parsed_sc.is_effectively_flipped_v());
    assert_eq!(parsed_sc.border_line.head_arrow.style, ArrowStyle::Arrow);
    assert_eq!(
        parsed_sc.border_line.head_arrow.size,
        ArrowSize::MediumLarge
    );
    assert_eq!(
        parsed_sc.border_line.tail_arrow.style,
        ArrowStyle::FilledDiamond
    );
    assert_eq!(parsed_sc.border_line.tail_arrow.size, ArrowSize::LargeLarge);
    assert!(parsed_sc.border_line.head_arrow.filled && parsed_sc.border_line.tail_arrow.filled);

    // Rounded Rectangle
    let mut rect_b = vec![0u8; 33];
    rect_b[0] = 25; // 25% corner radius
    rect_b[1..5].copy_from_slice(&0i32.to_le_bytes());
    rect_b[5..9].copy_from_slice(&10000i32.to_le_bytes());
    rect_b[9..13].copy_from_slice(&10000i32.to_le_bytes());
    rect_b[13..17].copy_from_slice(&0i32.to_le_bytes());
    rect_b[17..21].copy_from_slice(&0i32.to_le_bytes());
    rect_b[21..25].copy_from_slice(&0i32.to_le_bytes());
    rect_b[25..29].copy_from_slice(&4000i32.to_le_bytes());
    rect_b[29..33].copy_from_slice(&4000i32.to_le_bytes());
    let rect = shapes::parse_rect_record(&rect_b);
    assert_eq!(rect.corner_radius_ratio, 25);
    assert_eq!(rect.corners[2], (10000, 4000));

    // Interleaved Picture with crop & glow effect
    let mut pic_b = vec![0u8; 94];
    pic_b[12..16].copy_from_slice(&10i32.to_le_bytes());
    pic_b[16..20].copy_from_slice(&20i32.to_le_bytes());
    pic_b[44..48].copy_from_slice(&100i32.to_le_bytes()); // crop left
    pic_b[48..52].copy_from_slice(&200i32.to_le_bytes()); // crop top
    pic_b[68] = 15u8; // brightness
    pic_b[69] = (-10i8) as u8; // contrast
    pic_b[70] = 1; // GrayScale
    pic_b[71..73].copy_from_slice(&3u16.to_le_bytes()); // bin_data_id = 3
    pic_b[73] = 220; // border opacity
    pic_b[78..82].copy_from_slice(&2u32.to_le_bytes()); // Glow flag
    pic_b[82..86].copy_from_slice(&0.8f32.to_le_bytes());
    pic_b[86..90].copy_from_slice(&6.0f32.to_le_bytes());
    pic_b[90..94].copy_from_slice(&0x0000_FFFFu32.to_le_bytes());
    let pic = shapes::parse_picture_record(&pic_b);
    assert_eq!(pic.corners[0], (10, 20));
    assert_eq!(pic.crop.left, 100);
    assert_eq!(pic.crop.top, 200);
    assert_eq!(pic.bin_data_id, 3);
    assert_eq!(pic.border_opacity, 220);
    assert!(pic.effects.glow.is_some());

    // TextArt
    let mut ta_b = Vec::new();
    for s in ["한글글맵시", "함초롬돋움", "BOLD", "TTF"] {
        let u = encode_utf16le(s);
        ta_b.extend_from_slice(&((u.len() / 2) as u16).to_le_bytes());
        ta_b.extend_from_slice(&u);
    }
    ta_b.extend_from_slice(&4u16.to_le_bytes()); // ArchUp
    ta_b.extend_from_slice(&120i32.to_le_bytes());
    ta_b.extend_from_slice(&10i32.to_le_bytes());
    ta_b.extend_from_slice(&1u32.to_le_bytes()); // Center
    let ta = shapes::parse_textart_record(&ta_b);
    assert_eq!(ta.text, "한글글맵시");
    assert_eq!(ta.font_name, "함초롬돋움");
    assert_eq!(ta.shape_type, TextArtShapeType::ArchUp);
    assert_eq!(ta.align, TextArtAlign::Center);

    // 3. Rich Table with Caption, TableZone, CellBreakMode, CellRotation, Diagonal Borders & EQEDIT(88)
    let mut bf = RichBorderFill {
        id: 2,
        ..RichBorderFill::default()
    };
    bf.apply_hwp5_attr(2 << 2); // Slash diagonal
    let mut raw = Vec::new();
    write_record(&mut raw, tags::PARA_HEADER, 0, &make_para_header(12, true));
    let pt: Vec<u16> = vec![
        11,
        u16::from_le_bytes(*b" l"),
        u16::from_le_bytes(*b"bt"),
        0,
        0,
        0,
        0,
        11,
        11,
        u16::from_le_bytes(*b"de"),
        u16::from_le_bytes(*b"qe"),
        0,
        0,
        0,
        0,
        11,
        13,
    ];
    let pt_bytes: Vec<u8> = pt.iter().flat_map(|u| u.to_le_bytes()).collect();
    write_record(&mut raw, tags::PARA_TEXT, 1, &pt_bytes);
    write_record(&mut raw, tags::PARA_CHAR_SHAPE, 1, &[0u8; 8]);

    let mut tbl_ch = vec![0u8; 44];
    tbl_ch[0..4].copy_from_slice(&ctrl_wire(*b"tbl "));
    tbl_ch[4..8].copy_from_slice(&(1u32 | (1u32 << 13)).to_le_bytes()); // treat_as_char + flow_with_text
    tbl_ch[16..20].copy_from_slice(&30000u32.to_le_bytes());
    tbl_ch[20..24].copy_from_slice(&10000u32.to_le_bytes());
    tbl_ch[40..44].copy_from_slice(&1i32.to_le_bytes()); // prevent_page_break = 1
    write_record(&mut raw, tags::CTRL_HEADER, 1, &tbl_ch);

    // Caption LIST_HEADER before TABLE
    let mut cap_lh = vec![0u8; 20];
    cap_lh[0..2].copy_from_slice(&1u16.to_le_bytes());
    cap_lh[6..10].copy_from_slice(&2u32.to_le_bytes()); // Top
    write_record(&mut raw, tags::LIST_HEADER, 2, &cap_lh);
    write_record(&mut raw, tags::PARA_HEADER, 2, &make_para_header(4, true));
    let mut cap_t = encode_utf16le("표 1");
    cap_t.extend_from_slice(&13u16.to_le_bytes());
    write_record(&mut raw, tags::PARA_TEXT, 3, &cap_t);
    write_record(&mut raw, tags::PARA_CHAR_SHAPE, 3, &[0u8; 8]);

    // TABLE record with 1 TableZone
    let mut tdata = Vec::new();
    tdata.extend_from_slice(&(2u32 | (1u32 << 2)).to_le_bytes()); // RowBreak(2) + repeat_header
    tdata.extend_from_slice(&1u16.to_le_bytes()); // rows=1
    tdata.extend_from_slice(&1u16.to_le_bytes()); // cols=1
    tdata.extend_from_slice(&100i16.to_le_bytes()); // cell_spacing
    tdata.extend_from_slice(&[0u8; 8]); // inner_margin
    tdata.extend_from_slice(&1u16.to_le_bytes()); // row_sizes[0]=1
    tdata.extend_from_slice(&1u16.to_le_bytes()); // border_fill_id
    tdata.extend_from_slice(&1u16.to_le_bytes()); // zone_count = 1
    for v in [0u16, 0, 0, 0, 2] {
        tdata.extend_from_slice(&v.to_le_bytes());
    }
    write_record(&mut raw, tags::TABLE, 2, &tdata);

    // Cell LIST_HEADER with vertical text direction (rot 90), Squeeze line_wrap, Bottom align, is_header, bf=2
    let mut cell_lh = vec![0u8; 34];
    cell_lh[0..2].copy_from_slice(&1u16.to_le_bytes());
    let la: u32 = (1 << 16) | (2 << 19) | (2 << 21); // VerticalRotateLatin | Squeeze | Bottom
    cell_lh[2..6].copy_from_slice(&la.to_le_bytes());
    cell_lh[6] = 0x05; // protect | is_header
    cell_lh[12..14].copy_from_slice(&1u16.to_le_bytes());
    cell_lh[14..16].copy_from_slice(&1u16.to_le_bytes());
    cell_lh[16..20].copy_from_slice(&30000u32.to_le_bytes());
    cell_lh[20..24].copy_from_slice(&10000u32.to_le_bytes());
    cell_lh[32..34].copy_from_slice(&2u16.to_le_bytes()); // border_fill_id = 2 (slash diagonal!)
    write_record(&mut raw, tags::LIST_HEADER, 2, &cell_lh);
    write_record(&mut raw, tags::PARA_HEADER, 2, &make_para_header(3, true));
    let mut ct = encode_utf16le("셀A");
    ct.extend_from_slice(&13u16.to_le_bytes());
    write_record(&mut raw, tags::PARA_TEXT, 3, &ct);
    write_record(&mut raw, tags::PARA_CHAR_SHAPE, 3, &[0u8; 8]);

    // Equation (`eqed` + EQEDIT tag 88 with version & font_name)
    let mut eq_ch = vec![0u8; 44];
    eq_ch[0..4].copy_from_slice(&ctrl_wire(*b"eqed"));
    write_record(&mut raw, tags::CTRL_HEADER, 1, &eq_ch);
    let mut eq_data = Vec::new();
    eq_data.extend_from_slice(&1u32.to_le_bytes()); // EquationLineMode::Line
    let es = encode_utf16le("int_0^1 x^2 dx");
    eq_data.extend_from_slice(&((es.len() / 2) as u16).to_le_bytes());
    eq_data.extend_from_slice(&es);
    eq_data.extend_from_slice(&1100u32.to_le_bytes());
    eq_data.extend_from_slice(&0x0000_0000u32.to_le_bytes());
    eq_data.extend_from_slice(&85i16.to_le_bytes());
    eq_data.extend_from_slice(&0u16.to_le_bytes()); // undocumented 2B zero
    let ev = encode_utf16le("Equation Version 60");
    eq_data.extend_from_slice(&((ev.len() / 2) as u16).to_le_bytes());
    eq_data.extend_from_slice(&ev);
    let ef = encode_utf16le("HYhwpEQ");
    eq_data.extend_from_slice(&((ef.len() / 2) as u16).to_le_bytes());
    eq_data.extend_from_slice(&ef);
    write_record(&mut raw, tags::EQEDIT, 2, &eq_data);

    let mut next_tid = 0u32;
    let parsed = section::parse_section_lossless(0, &raw, &[], &[bf], &mut next_tid)
        .expect("parse rich table & equation");
    let rt = &parsed.rich_tables[&0];
    assert_eq!(rt.break_mode, CellBreakMode::RowBreak);
    assert!(rt.repeat_header);
    assert!(rt.common.flow_with_text);
    assert_eq!(rt.common.prevent_page_break, 1);
    assert_eq!(rt.zones.len(), 1);
    assert_eq!(rt.caption.as_ref().unwrap().side, CaptionSide::Top);
    assert_eq!(
        rt.caption.as_ref().unwrap().paragraphs[0].plain_text(),
        "표 1"
    );
    let cell0 = &rt.rows[0][0];
    assert_eq!(cell0.text_direction, VerticalTextMode::VerticalRotateLatin);
    assert_eq!(cell0.rotation_deg, 90);
    assert_eq!(cell0.line_wrap, CellLineWrap::Squeeze);
    assert_eq!(cell0.cell.vertical_align, VerticalAlign::Bottom);
    assert!(cell0.cell.is_header && cell0.protect);
    assert_eq!(cell0.diagonal_slash.shape, DiagonalShape::Slash);
    assert!(cell0.diagonal_edge.is_some());

    let eq_shape = parsed.paragraph_exts[&0]
        .rich_controls
        .iter()
        .find_map(|c| match c {
            RichInlineControl::Shape(s) => match &s.geometry {
                DrawingGeometry::Equation(e) => Some(e),
                _ => None,
            },
            _ => None,
        })
        .expect("rich equation");
    assert_eq!(eq_shape.script, "int_0^1 x^2 dx");
    assert_eq!(eq_shape.line_mode, EquationLineMode::Line);
    assert_eq!(eq_shape.version, "Equation Version 60");
    assert_eq!(eq_shape.font_name, "HYhwpEQ");
    let _ = pt.len();
}

#[test]
fn ole_routes_legacy_vtchart_and_extracts_root_clsid() {
    // Build a synthetic nested OLE2 CFB container with a legacy `Contents` (`VtChart` + `VtDataGrid`) stream
    // AND a non-zero 16-byte Root CLSID!
    let mut vt = Vec::new();
    vt.extend_from_slice(&[0u8; 16]);
    vt.extend_from_slice(b"VtChart\0");
    vt.extend_from_slice(&6u16.to_le_bytes()); // VtChart v6
    vt.extend_from_slice(b"VtDataGrid\0");
    vt.extend_from_slice(b"VtObject\0");
    vt.extend_from_slice(&1u16.to_le_bytes()); // ver
    vt.extend_from_slice(&2u16.to_le_bytes()); // rows = 2
    vt.extend_from_slice(&2u16.to_le_bytes()); // cols = 2

    // Helper: write VtString / VtDouble cells
    let push_class = |buf: &mut Vec<u8>, name: &str| {
        let len = (name.len() + 1) as u16;
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(name.as_bytes());
        buf.push(0);
        buf.extend_from_slice(&1u16.to_le_bytes());
    };
    let push_str_cell = |buf: &mut Vec<u8>, first: bool, text: &str| {
        buf.extend_from_slice(&1u32.to_le_bytes()); // obj_id
        buf.extend_from_slice(&2u32.to_le_bytes()); // string class_id = 2
        if first {
            push_class(buf, "VtString");
        }
        let mut payload = text.as_bytes().to_vec();
        payload.push(0);
        buf.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        buf.extend_from_slice(&payload);
    };
    let push_num_cell = |buf: &mut Vec<u8>, first: bool, val: f64| {
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&3u32.to_le_bytes()); // double class_id = 3
        if first {
            push_class(buf, "VtDouble");
        }
        buf.extend_from_slice(&val.to_le_bytes());
        buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    };

    vt.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // (0,0) empty
    push_str_cell(&mut vt, true, "Q1"); // (0,1)
    push_str_cell(&mut vt, false, "Sales"); // (1,0)
    push_num_cell(&mut vt, true, 125.5); // (1,1)

    let mut inner_cfb = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    inner_cfb
        .create_stream("/Contents")
        .unwrap()
        .write_all(&vt)
        .unwrap();
    let mut inner_bytes = inner_cfb.into_inner().into_inner();

    // Stamp a non-zero 16-byte Root Entry CLSID at directory sector offset +80
    let sector_shift = u16::from_le_bytes([inner_bytes[30], inner_bytes[31]]);
    let sector_size = 1usize << sector_shift;
    let header_size = sector_size.max(512);
    let first_dir_sec = u32::from_le_bytes([
        inner_bytes[48],
        inner_bytes[49],
        inner_bytes[50],
        inner_bytes[51],
    ]) as usize;
    let clsid_off = header_size + first_dir_sec * sector_size + 80;
    let expected_clsid = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    inner_bytes[clsid_off..clsid_off + 16].copy_from_slice(&expected_clsid);

    // Wrap with Hancom's 4-byte length prefix
    let mut raw_ole = (inner_bytes.len() as u32).to_le_bytes().to_vec();
    raw_ole.extend_from_slice(&inner_bytes);

    assert_eq!(
        shapes::extract_ole_root_clsid(&raw_ole),
        Some(expected_clsid)
    );

    let bin_data = vec![BinDataItem {
        id: 1,
        name: "BIN0001.OLE".to_string(),
        ext: "OLE".to_string(),
        data: raw_ole,
    }];

    // Build section with `gso ` -> SHAPE_COMPONENT_OLE(bin_id=1)
    let mut sec_raw = Vec::new();
    write_record(
        &mut sec_raw,
        tags::PARA_HEADER,
        0,
        &make_para_header(9, true),
    );
    let pt: Vec<u16> = vec![
        11,
        u16::from_le_bytes(*b" o"),
        u16::from_le_bytes(*b"sg"),
        0,
        0,
        0,
        0,
        11,
        13,
    ];
    let pt_bytes: Vec<u8> = pt.iter().flat_map(|u| u.to_le_bytes()).collect();
    write_record(&mut sec_raw, tags::PARA_TEXT, 1, &pt_bytes);
    write_record(&mut sec_raw, tags::PARA_CHAR_SHAPE, 1, &[0u8; 8]);
    let mut gso_ch = vec![0u8; 44];
    gso_ch[0..4].copy_from_slice(&ctrl_wire(*b"gso "));
    gso_ch[16..20].copy_from_slice(&28000u32.to_le_bytes());
    gso_ch[20..24].copy_from_slice(&16000u32.to_le_bytes());
    write_record(&mut sec_raw, tags::CTRL_HEADER, 1, &gso_ch);
    let mut ole_rec = vec![0u8; 26];
    ole_rec[12..14].copy_from_slice(&1u16.to_le_bytes());
    write_record(&mut sec_raw, tags::SHAPE_COMPONENT_OLE, 3, &ole_rec);

    let mut next_tid = 0u32;
    let parsed = section::parse_section_lossless(0, &sec_raw, &bin_data, &[], &mut next_tid)
        .expect("parse legacy VtChart OLE");
    let chart = parsed.section.paragraphs[0]
        .runs
        .iter()
        .find_map(|r| match &r.control {
            Some(crate::model::InlineControl::Chart(c)) => Some(c.as_ref()),
            _ => None,
        })
        .expect("decoded legacy VtChart via ooxml_chart::extract_chart_from_ole");
    assert_eq!(chart.kind, ChartKind::Column);
    assert_eq!(chart.categories, vec!["Q1"]);
    assert_eq!(chart.series[0].name, "Sales");
    assert_eq!(chart.series[0].values, vec![125.5]);
}

#[test]
fn blackbox_real_hwp5_chart_and_template_corpus() {
    let Some(base) = std::env::var_os("HWP2X_CORPUS_DIR")
        .or_else(|| std::env::var_os("HWP2X_SAMPLES_DIR"))
        .map(PathBuf::from)
        .filter(|p| p.exists())
    else {
        return;
    };

    // Check real template `.hwp` files (all should parse with sealed DocInfo + Section0)
    let tpl_dir = base.join("template");
    if tpl_dir.exists() {
        for name in [
            "empty.hwp",
            "blank-batang.hwp",
            "blank-malgun-times.hwp",
            "111111.hwp",
        ] {
            let p = tpl_dir.join(name);
            if p.exists() {
                let bytes = std::fs::read(&p).unwrap();
                let res = parse_hwp5_lossless(&bytes)
                    .unwrap_or_else(|e| panic!("failed template {name}: {e}"));
                assert!(!res.document.sections.is_empty());
                assert!(!res.doc_info_ext.fonts_by_script.buckets[0].is_empty());
            }
        }
    }

    // Check real `samples/chart/**/*.hwp` files parse cleanly without panics
    let chart_dir = base.join("samples/chart");
    if chart_dir.exists() {
        let mut stack = vec![chart_dir];
        let mut checked = 0usize;
        while let Some(dir) = stack.pop() {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                    } else if path.extension().and_then(|e| e.to_str()) == Some("hwp") {
                        let bytes = std::fs::read(&path).unwrap();
                        if bytes.starts_with(&crate::parser::hwp5::OLE2_MAGIC) {
                            let res = parse_hwp5_lossless(&bytes).unwrap_or_else(|e| {
                                panic!("failed chart sample {}: {e}", path.display())
                            });
                            assert!(!res.document.sections.is_empty());
                            checked += 1;
                        }
                    }
                }
            }
        }
        assert!(
            checked > 0,
            "expected real .hwp chart samples to be checked"
        );
    }

    // Check docinfo direct parsing invariants on 10-level NUMBERING + BULLET
    let mut di = Vec::new();
    let mut num = Vec::new();
    for lvl in 1..=7u8 {
        let attr: u32 = (u32::from(lvl % 3)) | (1 << 2) | (u32::from(lvl) << 5);
        num.extend_from_slice(&attr.to_le_bytes());
        num.extend_from_slice(&0i16.to_le_bytes());
        num.extend_from_slice(&50i16.to_le_bytes());
        num.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let f = encode_utf16le(&format!("^{lvl}."));
        num.extend_from_slice(&((f.len() / 2) as u16).to_le_bytes());
        num.extend_from_slice(&f);
    }
    num.extend_from_slice(&1u16.to_le_bytes()); // start
    for s in 1..=7u32 {
        num.extend_from_slice(&s.to_le_bytes());
    }
    for lvl in 8..=10u8 {
        num.extend_from_slice(&0u32.to_le_bytes());
        num.extend_from_slice(&0i16.to_le_bytes());
        num.extend_from_slice(&50i16.to_le_bytes());
        num.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let f = encode_utf16le(&format!("^{lvl})"));
        num.extend_from_slice(&((f.len() / 2) as u16).to_le_bytes());
        num.extend_from_slice(&f);
    }
    for s in 8..=10u32 {
        num.extend_from_slice(&s.to_le_bytes());
    }
    write_record(&mut di, tags::NUMBERING, 1, &num);

    let mut bul = vec![0u8; 25];
    bul[8..12].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    bul[12..14].copy_from_slice(&('■' as u16).to_le_bytes());
    bul[14..18].copy_from_slice(&1i32.to_le_bytes()); // use_image
    bul[21..23].copy_from_slice(&2u16.to_le_bytes()); // bin_data_id = 2
    bul[23..25].copy_from_slice(&('☑' as u16).to_le_bytes()); // check_bullet_char
    write_record(&mut di, tags::BULLET, 1, &bul);

    let parsed_di =
        docinfo::parse_doc_info_lossless(&di).expect("parse 10-level numbering & bullet");
    let rn = &parsed_di.doc_info_ext.rich_numberings[0];
    assert_eq!(rn.levels[0].format_string, "^1.");
    assert_eq!(rn.levels[9].format_string, "^10)");
    assert_eq!(rn.levels[9].start_number, 10);
    let rb = &parsed_di.doc_info_ext.rich_bullets[0];
    assert_eq!(rb.bullet_char, '■');
    assert_eq!(rb.check_bullet_char, Some('☑'));
    assert!(rb.use_image);
    assert_eq!(rb.image_fill.as_ref().unwrap().bin_data_id, 2);

    // Keep unused imports checked cleanly
    let _ = (ColorRef::BLACK, HwpUnit::ZERO, ParameterValue::Null);
}
