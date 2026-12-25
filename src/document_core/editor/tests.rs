//! Comprehensive Unit & Integration Test Suite for the WYSIWYG Editor Kernel (`document_core::editor`).

use super::*;
use crate::document_core::DocumentCore;
use crate::document_core::builder::DocumentBuilder;
use crate::model::{
    Alignment, ApplyPageTarget, BinDataItem, CharShape, Document, EquationObject, FontFace,
    FootnoteObject, HeaderFooter, HeadingKind, InlineControl, ParaShape, Paragraph, PictureObject,
    Run, Table, TextBoxObject, TextWrapMode, UnderlineKind,
};
use crate::paint::{SelectionRect, TextSourceId};
use crate::units::{ColorRef, HwpUnit, RectPx};

#[test]
fn editor_session_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<EditorSession>();
    assert_send::<ImeSession>();
    assert_send::<ClipboardPayload>();
}

// ---------------------------------------------------------------------------
// 1. Universal Container Cursor & UAX #29 Grapheme / UTF-16 / Soft-Wrap Tests
// ---------------------------------------------------------------------------

#[test]
fn universal_node_path_resolves_nested_tables_headers_notes_and_textboxes() {
    let mut doc = Document::new_blank();

    // Build an inner 2x2 table nested inside outer 2x2 table cell (1, 1)
    let mut inner_tbl = Table::new_grid(20, 2, 2, HwpUnit::from_mm(60.0));
    inner_tbl.cell_mut(1, 0).unwrap().paragraphs = vec![Paragraph::from_text("중첩 표 셀 텍스트")];

    let mut outer_tbl = Table::new_grid(10, 2, 2, HwpUnit::from_mm(150.0));
    outer_tbl.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::from_text("외부 셀")];
    outer_tbl.cell_mut(1, 1).unwrap().paragraphs = vec![
        Paragraph::from_text("중첩 전 문단"),
        Paragraph::with_table(inner_tbl),
    ];

    doc.sections[0].headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("머리말 본문")],
    });
    doc.sections[0].footers.push(HeaderFooter {
        is_footer: true,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("꼬리말 본문")],
    });

    let mut note_and_tb_para = Paragraph::from_text("본문 ");
    note_and_tb_para.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("각주 내용")],
        })),
    ));
    note_and_tb_para.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: true,
            paragraphs: vec![Paragraph::from_text("미주 내용")],
        })),
    ));
    note_and_tb_para.runs.push(Run::control(
        0,
        InlineControl::TextBox(Box::new(TextBoxObject {
            width: HwpUnit::from_mm(50.0),
            height: HwpUnit::from_mm(20.0),
            border_fill_id: 1,
            treat_as_char: false,
            wrap_mode: TextWrapMode::Square,
            paragraphs: vec![Paragraph::from_text("글상자 내부")],
        })),
    ));

    doc.sections[0].paragraphs = vec![Paragraph::with_table(outer_tbl), note_and_tb_para];

    // Verify arbitrarily nested table cell (depth 2!)
    let nested_path = NodePath::nested_table_cell(
        0,
        0,
        vec![CellStep::at_para(0, 0, 1, 1), CellStep::at_para(1, 0, 1, 0)],
        0,
    );
    assert_eq!(
        resolve_paragraph(&doc, &nested_path).unwrap().plain_text(),
        "중첩 표 셀 텍스트"
    );

    // Header & Footer
    assert_eq!(
        resolve_paragraph(&doc, &NodePath::header_footer(0, false, 0, 0))
            .unwrap()
            .plain_text(),
        "머리말 본문"
    );
    assert_eq!(
        resolve_paragraph(&doc, &NodePath::header_footer(0, true, 0, 0))
            .unwrap()
            .plain_text(),
        "꼬리말 본문"
    );

    // Footnote, Endnote, TextBox
    assert_eq!(
        resolve_paragraph(&doc, &NodePath::note(0, 1, 0, false, 0))
            .unwrap()
            .plain_text(),
        "각주 내용"
    );
    assert_eq!(
        resolve_paragraph(&doc, &NodePath::note(0, 1, 0, true, 0))
            .unwrap()
            .plain_text(),
        "미주 내용"
    );
    assert_eq!(
        resolve_paragraph(&doc, &NodePath::textbox(0, 1, 0, 0))
            .unwrap()
            .plain_text(),
        "글상자 내부"
    );
}

#[test]
fn uax29_grapheme_clusters_and_utf8_utf16_math() {
    // 1. Precomposed Hangul + Decomposed Hangul Jamo (L+V+T) + Combining Mark + Emoji ZWJ + Flag pairs + CRLF
    let decomposed_han = "\u{1112}\u{1161}\u{11AB}"; // ㅎ + ㅏ + ㄴ (NFD Hangul)
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let flags = "🇰🇷🇺🇸";
    let accent = "e\u{0301}";
    let sample = format!("한{decomposed_han}{accent}{family}{flags}\r\nA");

    let clusters = split_graphemes(&sample);
    assert_eq!(
        clusters,
        vec![
            "한",
            decomposed_han,
            accent,
            family,
            "🇰🇷",
            "🇺🇸",
            "\r\n",
            "A"
        ]
    );

    // 2. O(log N) UTF-8 <-> UTF-16 <-> Grapheme round-trip
    let map = TextCoordinateMap::build(&sample);
    assert_eq!(map.grapheme_count(), 8);
    assert_eq!(map.utf8_len(), sample.len());
    assert_eq!(map.utf16_len(), sample.encode_utf16().count());

    for g in 0..=map.grapheme_count() {
        let u8_off = map.grapheme_to_utf8(g);
        let u16_off = map.grapheme_to_utf16(g);
        assert_eq!(map.utf8_to_grapheme(u8_off), g);
        assert_eq!(map.utf16_to_grapheme(u16_off), g);
        assert_eq!(map.utf8_to_utf16(u8_off), u16_off);
        assert_eq!(map.utf16_to_utf8(u16_off), u8_off);
    }

    // 3. Surrogate-pair interior UTF-16 offset must snap safely without splitting surrogate or cluster!
    let family_start_u16 = map.grapheme_to_utf16(3);
    let family_start_u8 = map.grapheme_to_utf8(3);
    assert_eq!(
        map.utf16_to_grapheme_utf8(family_start_u16 + 1),
        family_start_u8,
        "interior UTF-16 surrogate offset must snap to grapheme start"
    );

    // 4. HWP5 raw PARA_TEXT 8-unit control slot mapping
    let mut para = Paragraph::default();
    para.runs.push(Run::text(0, "AB"));
    para.runs.push(Run::control(
        0,
        InlineControl::Equation(EquationObject::new("x+1")),
    ));
    para.runs.push(Run::text(0, "한"));
    let slot_map = ParaSlotMap::from_paragraph(&para);
    assert_eq!(slot_map.total_logical_stops(), 4); // A, B, [Eq], 한
    assert_eq!(slot_map.total_raw_utf16_units(), 2 + 8 + 1);
    assert_eq!(slot_map.logical_to_raw_utf16(2), 2); // start of Eq control
    assert_eq!(slot_map.logical_to_raw_utf16(3), 10); // '한' after 8-unit control!
    assert_eq!(slot_map.raw_utf16_to_logical(10), 3);
}

#[test]
fn soft_wrap_caret_affinity_and_sticky_preferred_x_navigation() {
    let lines = vec![
        WrappedLineSpan {
            line_idx: 0,
            start_byte: 0,
            end_byte: 10,
            x_start_pt: 72.0,
            width_pt: 200.0,
            y_pt: 100.0,
            height_pt: 14.0,
            is_rtl: false,
            is_vertical: false,
        },
        WrappedLineSpan {
            line_idx: 1,
            start_byte: 10,
            end_byte: 20,
            x_start_pt: 72.0,
            width_pt: 200.0,
            y_pt: 114.0,
            height_pt: 14.0,
            is_rtl: false,
            is_vertical: false,
        },
    ];

    // At soft-wrap boundary byte 10: Trailing -> end of line 0; Leading -> start of line 1!
    let (l_trail, x_trail) =
        resolve_caret_on_wrapped_lines(&lines, 10, CaretAffinity::Trailing).unwrap();
    let (l_lead, x_lead) =
        resolve_caret_on_wrapped_lines(&lines, 10, CaretAffinity::Leading).unwrap();
    assert_eq!(l_trail, 0);
    assert!((x_trail - 272.0).abs() < 1e-6);
    assert_eq!(l_lead, 1);
    assert!((x_lead - 72.0).abs() < 1e-6);

    // Sticky preferred_x_pt preserved across a short middle paragraph!
    let doc = DocumentBuilder::new()
        .paragraph("0123456789ABCDEF")
        .paragraph("hi")
        .paragraph("0123456789ABCDEF")
        .build();
    let mut sess = EditorSession::from_document(doc);
    sess.set_caret(EditorPosition::body(0, 0, 12)); // col 12 -> preferred_x = 72pt

    sess.move_down(false, None).unwrap();
    let p_mid = sess.selection().primary_position().unwrap();
    assert_eq!(p_mid.path, NodePath::body(0, 1));
    assert_eq!(p_mid.byte_offset, 2); // clamped to short line length 2
    assert!(sess.preferred_x_pt.is_some());

    sess.move_down(false, None).unwrap();
    let p_bot = sess.selection().primary_position().unwrap();
    assert_eq!(p_bot.path, NodePath::body(0, 2));
    assert_eq!(
        p_bot.byte_offset, 12,
        "sticky preferred_x_pt must restore column 12 after passing short line"
    );

    // Horizontal movement clears preferred_x_pt
    sess.move_left(false).unwrap();
    assert!(sess.preferred_x_pt.is_none());
}

// ---------------------------------------------------------------------------
// 2. Multi-Range & Merged-Cell Fixed-Point Closure Tests
// ---------------------------------------------------------------------------

#[test]
fn merged_cell_fixed_point_expansion_handles_cascading_interlocking_spans() {
    // Construct a 4x4 table with interlocking merged cells that force multi-pass fixed-point closure:
    // - (0, 0) spans 1x2 -> covers (0,0)..(0,1)
    // - (0, 1) is shadowed by (0,0); let's place:
    //   - Merge A: (0, 0) row_span=2, col_span=1 -> covers (0,0),(1,0)
    //   - Merge B: (1, 0) shadowed, so put Merge B at (1, 1) row_span=1, col_span=2 -> covers (1,1),(1,2)
    //   - Merge C: (0, 2) row_span=3, col_span=1 -> covers (0,2),(1,2)? No, avoid overlap!
    // Valid non-overlapping interlocking pinwheel on 4x4:
    //   - M1: (0, 0) rs=1, cs=2 -> (0,0),(0,1)
    //   - M2: (0, 2) rs=2, cs=1 -> (0,2),(1,2)
    //   - M3: (1, 0) rs=2, cs=1 -> (1,0),(2,0)
    //   - M4: (2, 1) rs=1, cs=2 -> (2,1),(2,2)
    //   - Center (1,1) is 1x1.
    // Selecting (0, 1) to (1, 1) touches M1 -> expands to col 0 -> touches M3 at (1,0) ->
    // expands to row 2 -> touches M4 at (2,1) -> expands to col 2 -> touches M2 at (1,2) ->
    // full fixed-point closure = [0..=2, 0..=2]!
    let mut table = Table::new_grid(1, 4, 4, HwpUnit::from_mm(120.0));
    // Remove covered shadow cells and set spans cleanly
    table.rows[0].cells.retain(|c| c.col != 1);
    table.rows[0]
        .cells
        .iter_mut()
        .find(|c| c.col == 0)
        .unwrap()
        .col_span = 2; // M1
    table.rows[0]
        .cells
        .iter_mut()
        .find(|c| c.col == 2)
        .unwrap()
        .row_span = 2; // M2

    table.rows[1].cells.retain(|c| c.col != 2);
    table.rows[1]
        .cells
        .iter_mut()
        .find(|c| c.col == 0)
        .unwrap()
        .row_span = 2; // M3

    table.rows[2].cells.retain(|c| c.col != 0 && c.col != 2);
    table.rows[2]
        .cells
        .iter_mut()
        .find(|c| c.col == 1)
        .unwrap()
        .col_span = 2; // M4

    let expanded = expand_cell_range_for_spans(&table, 0, 1, 1, 1);
    assert_eq!(expanded.bounds, GridRect::new(0, 2, 0, 2));
    assert!(
        expanded.iterations >= 2,
        "cascading pinwheel merge should take multiple fixed-point iterations"
    );
    assert_eq!(
        expanded.covered_anchors,
        vec![(0, 0), (0, 2), (1, 0), (1, 1), (2, 1)]
    );

    // Selecting row 3 only (unmerged) stays tight at [3..=3, 0..=1]
    let unmerged = expand_cell_range_for_spans(&table, 3, 0, 3, 1);
    assert_eq!(unmerged.bounds, GridRect::new(3, 3, 0, 1));
    assert_eq!(unmerged.covered_anchors, vec![(3, 0), (3, 1)]);
}

#[test]
fn multi_range_selection_normalizes_and_yields_reverse_doc_order() {
    let mut set = SelectionSet::single(TextSelectionRange::new(
        EditorPosition::body(0, 0, 5),
        EditorPosition::body(0, 0, 10),
    ));
    // Add disjoint earlier range (backward selection!)
    set.add_range(TextSelectionRange::new(
        EditorPosition::body(0, 0, 3),
        EditorPosition::body(0, 0, 1),
    ));
    assert_eq!(set.len(), 2);
    assert!(set.ranges()[0].is_backward());

    // Add overlapping range that merges into second range
    set.add_range(TextSelectionRange::new(
        EditorPosition::body(0, 0, 8),
        EditorPosition::body(0, 0, 15),
    ));
    assert_eq!(set.len(), 2);
    assert_eq!(set.ranges()[1].ordered().0.byte_offset, 5);
    assert_eq!(set.ranges()[1].ordered().1.byte_offset, 15);

    // Reverse document order puts [5..15] before [1..3]
    let rev = set.ranges_in_reverse_doc_order();
    assert_eq!(rev[0].ordered().0.byte_offset, 5);
    assert_eq!(rev[1].ordered().0.byte_offset, 1);
}

// ---------------------------------------------------------------------------
// 3. Live Korean IME Composition Session Tests (Zero Undo Pollution!)
// ---------------------------------------------------------------------------

#[test]
fn korean_ime_composition_zero_undo_pollution_cancel_and_atomic_commit() {
    let mut sess =
        EditorSession::from_document(DocumentBuilder::new().paragraph("안녕 세상").build());
    let initial_rev = sess.revision();
    assert_eq!(sess.core.undo_stack_summary().len(), 0);

    // Select "세상" (starts after "안녕 " = 7 bytes in UTF-8)
    let start_b = "안녕 ".len();
    let end_b = "안녕 세상".len();
    sess.set_selection(EditorSelection::text_range(
        EditorPosition::body(0, 0, start_b),
        EditorPosition::body(0, 0, end_b),
    ));

    // Start IME composition over selection — ZERO revision bump, ZERO undo push!
    sess.composition_start(Some("ㅎ")).unwrap();
    assert_eq!(sess.revision(), initial_rev);
    assert_eq!(sess.core.undo_stack_summary().len(), 0);
    assert_eq!(
        sess.document().sections[0].paragraphs[0].plain_text(),
        "안녕 세상"
    );

    // Step through intermediate Korean Jamo states: ㅎ -> 하 -> 한 -> 한ㄱ -> 한글
    for pre in ["하", "한", "한ㄱ", "한글"] {
        let u16_len = pre.encode_utf16().count();
        let overlay = sess
            .composition_update(
                pre,
                vec![ImeClause::new(0, u16_len, ImeClauseStyle::ActiveTarget)],
                u16_len,
            )
            .expect("preview overlay should exist during composition");
        assert_eq!(overlay.composed_paragraph_preview, format!("안녕 {pre}"));
        assert_eq!(overlay.decoration_spans.len(), 1);
        assert_eq!(
            sess.revision(),
            initial_rev,
            "IME preedit update must NOT bump DocumentCore.revision"
        );
        assert_eq!(
            sess.core.undo_stack_summary().len(),
            0,
            "IME preedit update must NOT pollute undo stack"
        );
        // Underlying committed document remains untouched!
        assert_eq!(
            sess.document().sections[0].paragraphs[0].plain_text(),
            "안녕 세상"
        );
    }

    // Cancel composition -> restores original selection with ZERO revision or undo mutation!
    assert!(sess.composition_cancel());
    assert!(!sess.ime.is_composing());
    assert_eq!(sess.revision(), initial_rev);
    assert_eq!(sess.core.undo_stack_summary().len(), 0);
    assert_eq!(
        sess.document().sections[0].paragraphs[0].plain_text(),
        "안녕 세상"
    );
    assert!(matches!(sess.selection(), EditorSelection::TextRange(_)));

    // Now compose again and commit atomically!
    sess.composition_start(Some("ㅎ")).unwrap();
    sess.composition_update("하", vec![], 1);
    sess.composition_update("한", vec![], 1);
    sess.composition_update("한ㄱ", vec![], 2);
    let commit = sess.composition_commit(Some("한글")).unwrap().unwrap();
    assert_eq!(commit.committed_text, "한글");
    assert!(commit.had_replaced_selection);
    assert_eq!(
        sess.document().sections[0].paragraphs[0].plain_text(),
        "안녕 한글"
    );
    assert_eq!(sess.revision(), initial_rev + 1);
    assert_eq!(
        sess.core.undo_stack_summary().len(),
        1,
        "entire Korean IME sequence must produce exactly ONE Undo frame!"
    );

    // Single Undo restores original "안녕 세상" cleanly!
    assert!(sess.undo().unwrap());
    assert_eq!(
        sess.document().sections[0].paragraphs[0].plain_text(),
        "안녕 세상"
    );

    // Mid-composition interruption by Enter commits preedit then splits paragraph!
    sess.set_caret(EditorPosition::body(0, 0, "안녕 세상".len()));
    sess.composition_start(Some("끝")).unwrap();
    sess.handle_enter().unwrap();
    assert!(!sess.ime.is_composing());
    assert_eq!(sess.document().sections[0].paragraphs.len(), 2);
    assert_eq!(
        sess.document().sections[0].paragraphs[0].plain_text(),
        "안녕 세상끝"
    );
    assert_eq!(sess.document().sections[0].paragraphs[1].plain_text(), "");
}

// ---------------------------------------------------------------------------
// 4. 5-Format Clipboard Round-Trip & Foreign `DocInfo` Remapping Tests
// ---------------------------------------------------------------------------

#[test]
fn five_format_clipboard_roundtrip_and_foreign_doc_info_remapping() {
    // Source document with custom font, custom red bold CharShape, custom centered ParaShape, and embedded PNG BinData
    let mut src_doc = Document::new_blank();
    src_doc.doc_info.fonts.push(FontFace::new(2, "나눔고딕"));
    let custom_cs = src_doc.doc_info.push_char_shape(CharShape {
        font_ids: [2; 7],
        base_size: HwpUnit::from_pt(14.0),
        bold: true,
        italic: true,
        underline: UnderlineKind::Bottom,
        text_color: ColorRef::rgb(200, 30, 40),
        ..CharShape::default()
    });
    let custom_ps = src_doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Center,
        ..ParaShape::default()
    });
    src_doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4],
    });

    let mut p0 = Paragraph {
        para_shape_id: custom_ps,
        ..Paragraph::default()
    };
    p0.runs.push(Run::text(custom_cs, "중요한 한글 보고서"));
    p0.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 1,
            width: HwpUnit::from_mm(20.0),
            height: HwpUnit::from_mm(10.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "로고".to_string(),
        }),
    ));
    src_doc.sections[0].paragraphs = vec![p0];

    let sel = EditorSelection::text_range(
        EditorPosition::body(0, 0, 0),
        EditorPosition::body(0, 0, "중요한 한글 보고서".len()),
    );
    let payload = copy_selection(&src_doc, &sel, &ClipboardOptions::default());

    // Verify all 5 formats were emitted non-empty and well-formed!
    assert_eq!(payload.plain_text, "중요한 한글 보고서");
    assert!(payload.html.contains("<!--StartFragment-->"));
    assert!(payload.html.contains("font-weight:bold"));
    assert!(payload.html.to_ascii_lowercase().contains("#c81e28"));
    assert!(payload.html.contains("data:image/png;base64,"));
    assert!(payload.markdown.contains("***중요한 한글 보고서***"));
    assert!(payload.rtf.starts_with("{\\rtf1\\ansi\\ansicpg949"));
    assert!(payload.rtf.contains("\\u"));
    assert!(payload.hwpx_fragment.contains("<hwp2x-fragment"));

    // Destination document with DIFFERENT conflicting IDs at char_shape_id=1 and bin_data id=1!
    let mut dst_doc = Document::new_blank();
    let dst_blue_cs = dst_doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(11.0),
        text_color: ColorRef::rgb(0, 0, 255),
        ..CharShape::default()
    });
    assert_eq!(
        dst_blue_cs, custom_cs,
        "intentionally collide IDs before paste"
    );
    dst_doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: vec![0xFF, 0xFE, 0xFD], // different image at ID 1!
    });
    dst_doc.sections[0].paragraphs = vec![Paragraph::styled_text(0, dst_blue_cs, "기존: ")];

    let mut dst_sess = EditorSession::from_document(dst_doc);
    dst_sess.set_caret(EditorPosition::body(0, 0, "기존: ".len()));

    // First paste: remaps foreign font, CharShape, BinData to fresh non-colliding IDs!
    let res1 = dst_sess.paste(&payload, PasteMode::Default).unwrap();
    assert_eq!(res1.source_format, "hwpx_fragment");
    assert_eq!(res1.remap_report.fonts_added, 1);
    assert_eq!(res1.remap_report.char_shapes_added, 1);
    assert_eq!(res1.remap_report.bin_data_added, 1);

    let p_after = &dst_sess.document().sections[0].paragraphs[0];
    assert_eq!(p_after.plain_text(), "기존: 중요한 한글 보고서");
    // Original blue CharShape at ID 1 must remain intact!
    assert_eq!(
        dst_sess
            .document()
            .doc_info
            .char_shape(dst_blue_cs)
            .text_color,
        ColorRef::rgb(0, 0, 255)
    );
    // Pasted run must point to the newly remapped red bold CharShape!
    let pasted_run = p_after
        .runs
        .iter()
        .find(|r| r.text.contains("중요한"))
        .unwrap();
    let pasted_cs = dst_sess
        .document()
        .doc_info
        .char_shape(pasted_run.char_shape_id);
    assert!(pasted_cs.bold);
    assert_eq!(pasted_cs.text_color, ColorRef::rgb(200, 30, 40));

    // Second paste of same payload must REUSE (deduplicate) all previously interned DocInfo entries!
    let res2 = dst_sess.paste(&payload, PasteMode::Default).unwrap();
    assert_eq!(res2.remap_report.fonts_added, 0);
    assert_eq!(res2.remap_report.char_shapes_added, 0);
    assert_eq!(res2.remap_report.bin_data_added, 0);
    assert!(res2.remap_report.char_shapes_reused >= 1);
    assert!(res2.remap_report.bin_data_reused >= 1);
}

#[test]
fn clipboard_parses_html_rtf_markdown_and_transposed_table_paste() {
    // 1. HTML5 paste with XSS script stripping & equation attribute
    let html = r#"<!--StartFragment--><script>alert(1)</script><p><a href="javascript:evil()">bad</a><b>굵게</b> <span data-hwp-eq="a^2 + b^2 = c^2">eq</span></p><!--EndFragment-->"#;
    let html_frag = parse_html_to_fragment(html);
    assert_eq!(html_frag.paragraphs.len(), 1);
    let pt = html_frag.paragraphs[0].plain_text();
    assert!(!pt.contains("alert"), "script block must be stripped");
    assert!(pt.contains("굵게"));
    assert!(pt.contains("a^2 + b^2 = c^2"));

    // 2. RTF 1.9 paste with Korean signed 16-bit \uN? escapes ('한' = U+D55C = -10916i16, '글' = U+AE00 = -20992i16)
    let rtf = r#"{\rtf1\ansi\ansicpg949\uc1{\b \u-10916?\u-20992?} test\par Second}"#;
    let rtf_frag = parse_rtf_to_fragment(rtf);
    assert_eq!(rtf_frag.paragraphs.len(), 2);
    assert_eq!(rtf_frag.paragraphs[0].plain_text(), "한글 test");
    assert_eq!(rtf_frag.paragraphs[1].plain_text(), "Second");

    // 3. GFM Markdown paste with heading, bold, and pipe table
    let md = "# 제목\n\n**중요** 내용 $x+y$\n\n| A | B |\n| --- | --- |\n| 1 | 2 |";
    let md_frag = parse_markdown_to_fragment(md);
    assert_eq!(md_frag.paragraphs.len(), 3);
    assert_eq!(
        md_frag
            .doc_info
            .para_shape(md_frag.paragraphs[0].para_shape_id)
            .heading_kind,
        HeadingKind::Outline
    );
    let tbl = md_frag.paragraphs[2].tables().next().unwrap();
    assert_eq!(tbl.rows.len(), 2);
    assert_eq!(tbl.cell(1, 1).unwrap().plain_text(), "2");

    // 4. Transposed TSV table paste into a 2x2 table (auto-expands cleanly!)
    let mut doc = Document::new_blank();
    let tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    doc.sections[0].paragraphs = vec![Paragraph::with_table(tbl)];
    let mut sess = EditorSession::from_document(doc);
    sess.set_caret(EditorPosition::new(
        NodePath::table_cell(0, 0, 0, 0, 0, 0),
        0,
    ));

    // 2x3 TSV pasted with TransposeTable -> becomes 3x2!
    let tsv = ClipboardPayload::from_plain_text("R0C0\tR0C1\tR0C2\nR1C0\tR1C1\tR1C2");
    let res = sess.paste(&tsv, PasteMode::TransposeTable).unwrap();
    assert_eq!(res.cells_written, 6);
    let t = sess.document().sections[0].paragraphs[0]
        .tables()
        .next()
        .unwrap();
    assert_eq!(t.rows.len(), 3);
    assert_eq!(t.col_count, 2);
    assert_eq!(t.cell(0, 1).unwrap().plain_text(), "R1C0");
    assert_eq!(t.cell(2, 0).unwrap().plain_text(), "R0C2");
    assert_eq!(t.cell(2, 1).unwrap().plain_text(), "R1C2");
}

// ---------------------------------------------------------------------------
// 5. Smart Structural Editing Semantics Tests
// ---------------------------------------------------------------------------

#[test]
fn smart_enter_resets_heading_exits_empty_list_and_splits_table_cell_paragraphs() {
    let mut doc = Document::new_blank();
    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 0,
        ..ParaShape::default()
    });
    let bullet_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Bullet,
        heading_level: 0,
        ..ParaShape::default()
    });
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    tbl.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::from_text("셀문단")];

    doc.sections[0].paragraphs = vec![
        Paragraph::styled_text(h1_ps, 0, "제1장 서론"),
        Paragraph::styled_text(bullet_ps, 0, "항목1"),
        Paragraph::with_table(tbl),
    ];

    let mut sess = EditorSession::from_document(doc);

    // 1. Enter at end of Heading -> inserts Normal Body paragraph (`heading_kind == None`)!
    sess.set_caret(EditorPosition::body(0, 0, "제1장 서론".len()));
    sess.handle_enter().unwrap();
    assert_eq!(sess.document().sections[0].paragraphs.len(), 4);
    let new_body_ps = sess
        .document()
        .doc_info
        .para_shape(sess.document().sections[0].paragraphs[1].para_shape_id);
    assert_eq!(new_body_ps.heading_kind, HeadingKind::None);

    // 2. Enter at end of non-empty list item (now para 2) -> continues Bullet list!
    sess.set_caret(EditorPosition::body(0, 2, "항목1".len()));
    sess.handle_enter().unwrap();
    assert_eq!(sess.document().sections[0].paragraphs.len(), 5);
    assert_eq!(
        sess.document()
            .doc_info
            .para_shape(sess.document().sections[0].paragraphs[3].para_shape_id)
            .heading_kind,
        HeadingKind::Bullet
    );

    // 3. Enter again on that empty list item (para 3) -> exits list without adding another paragraph!
    sess.handle_enter().unwrap();
    assert_eq!(sess.document().sections[0].paragraphs.len(), 5);
    assert_eq!(
        sess.document()
            .doc_info
            .para_shape(sess.document().sections[0].paragraphs[3].para_shape_id)
            .heading_kind,
        HeadingKind::None
    );

    // 4. Enter inside table cell (now para 4) splits cell paragraph cleanly!
    sess.set_caret(EditorPosition::new(
        NodePath::table_cell(0, 4, 0, 0, 0, 0),
        "셀".len(),
    ));
    sess.handle_enter().unwrap();
    let t = sess.document().sections[0].paragraphs[4]
        .tables()
        .next()
        .unwrap();
    let cell = t.cell(0, 0).unwrap();
    assert_eq!(cell.paragraphs.len(), 2);
    assert_eq!(cell.paragraphs[0].plain_text(), "셀");
    assert_eq!(cell.paragraphs[1].plain_text(), "문단");
}

#[test]
fn smart_backspace_delete_respects_graphemes_list_unindent_and_table_boundaries() {
    let mut doc = Document::new_blank();
    let bullet_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Bullet,
        heading_level: 1,
        margin_left: HwpUnit::new(DEFAULT_INDENT_STEP_HU),
        ..ParaShape::default()
    });
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    tbl.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("끝셀")];

    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("A👨\u{200D}👩\u{200D}👧\u{200D}👦B"),
        Paragraph::styled_text(bullet_ps, 0, "목록"),
        Paragraph::with_table(tbl),
        Paragraph::from_text("표 다음 문단"),
    ];

    let mut sess = EditorSession::from_document(doc);

    // 1. Backspace right after ZWJ family emoji deletes the ENTIRE emoji cluster in 1 press!
    let after_emoji = "A👨\u{200D}👩\u{200D}👧\u{200D}👦".len();
    sess.set_caret(EditorPosition::body(0, 0, after_emoji));
    sess.handle_backspace().unwrap();
    assert_eq!(sess.document().sections[0].paragraphs[0].plain_text(), "AB");

    // 2. Backspace at offset 0 of level-1 bullet unindents to level 0 without merging!
    sess.set_caret(EditorPosition::body(0, 1, 0));
    sess.handle_backspace().unwrap();
    assert_eq!(sess.document().sections[0].paragraphs.len(), 4);
    assert_eq!(
        sess.document()
            .doc_info
            .para_shape(sess.document().sections[0].paragraphs[1].para_shape_id)
            .heading_level,
        0
    );

    // 3. Backspace at offset 0 right after non-empty Table moves caret INTO last cell (protects table!)
    sess.set_caret(EditorPosition::body(0, 3, 0));
    sess.handle_backspace().unwrap();
    assert_eq!(sess.document().sections[0].paragraphs.len(), 4);
    let pos_in_cell = sess.selection().primary_position().unwrap();
    assert!(pos_in_cell.path.is_in_table());
    assert_eq!(pos_in_cell.byte_offset, "끝셀".len());

    // 4. Backspace at offset 0 of cell_para == 0 is a strict no-op (protects cell boundary!)
    sess.set_caret(EditorPosition::new(
        NodePath::table_cell(0, 2, 0, 0, 0, 0),
        0,
    ));
    let rev_before = sess.revision();
    sess.handle_backspace().unwrap();
    assert_eq!(sess.revision(), rev_before);

    // 5. Delete on active TableCellRange clears cell contents without deleting table!
    sess.select_table_cells(TableAddress::top_level(0, 2, 0), (1, 1), (1, 1))
        .unwrap();
    sess.handle_delete().unwrap();
    let t = sess.document().sections[0].paragraphs[2]
        .tables()
        .next()
        .unwrap();
    assert_eq!(t.rows.len(), 2);
    assert_eq!(t.cell(1, 1).unwrap().plain_text(), "");
}

#[test]
fn smart_tab_indents_lists_navigates_table_and_auto_appends_row_at_bottom_right() {
    let mut doc = Document::new_blank();
    let bullet_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Bullet,
        heading_level: 0,
        ..ParaShape::default()
    });

    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    tbl.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::from_text("10")];
    tbl.cell_mut(0, 1).unwrap().paragraphs = vec![Paragraph::from_text("20")];
    tbl.cell_mut(1, 0).unwrap().paragraphs = vec![Paragraph::from_text("30")];
    tbl.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("40")];

    doc.sections[0].paragraphs = vec![
        Paragraph::styled_text(bullet_ps, 0, "리스트"),
        Paragraph::with_table(tbl),
    ];

    let mut sess = EditorSession::from_document(doc);

    // 1. Tab / Shift+Tab on list item adjusts heading_level 0..9
    sess.set_caret(EditorPosition::body(0, 0, 0));
    sess.handle_tab().unwrap();
    assert_eq!(
        sess.document()
            .doc_info
            .para_shape(sess.document().sections[0].paragraphs[0].para_shape_id)
            .heading_level,
        1
    );
    sess.handle_shift_tab().unwrap();
    assert_eq!(
        sess.document()
            .doc_info
            .para_shape(sess.document().sections[0].paragraphs[0].para_shape_id)
            .heading_level,
        0
    );

    // 2. Inside table: Tab walks (0,0) -> (0,1) -> (1,0) -> (1,1) -> auto-appends row 2 -> (2,0)!
    sess.set_caret(EditorPosition::new(
        NodePath::table_cell(0, 1, 0, 0, 0, 0),
        0,
    ));
    sess.handle_tab().unwrap();
    assert_eq!(
        sess.selection().primary_position().unwrap().path,
        NodePath::table_cell(0, 1, 0, 0, 1, 0)
    );
    sess.handle_tab().unwrap();
    assert_eq!(
        sess.selection().primary_position().unwrap().path,
        NodePath::table_cell(0, 1, 0, 1, 0, 0)
    );
    sess.handle_tab().unwrap();
    assert_eq!(
        sess.selection().primary_position().unwrap().path,
        NodePath::table_cell(0, 1, 0, 1, 1, 0)
    );

    // Bottom-right cell Tab auto-appends a 3rd row!
    sess.handle_tab().unwrap();
    let t = sess.document().sections[0].paragraphs[1]
        .tables()
        .next()
        .unwrap();
    assert_eq!(t.rows.len(), 3);
    assert_eq!(t.row_count, 3);
    assert_eq!(
        sess.selection().primary_position().unwrap().path,
        NodePath::table_cell(0, 1, 0, 2, 0, 0)
    );

    // Shift+Tab moves back to (1,1)
    sess.handle_shift_tab().unwrap();
    assert_eq!(
        sess.selection().primary_position().unwrap().path,
        NodePath::table_cell(0, 1, 0, 1, 1, 0)
    );
}

// ---------------------------------------------------------------------------
// 6. Viewport, 256×256 Dirty Tiles, 8-Point Handles & Korean Stats Tests
// ---------------------------------------------------------------------------

#[test]
fn viewport_visible_pages_dirty_tile_masks_and_object_8_point_handles() {
    // 1. Visible page window across 10 A4 pages (1123 px each, 16px gap, zoom 1.0)
    let heights = vec![1123.0; 10];
    let win = visible_pages(&heights, 2300.0, 900.0, 1.0);
    assert_eq!(win.first_visible, 2);
    assert_eq!(win.last_visible, 2);
    assert_eq!(win.overscan_first, 1);
    assert_eq!(win.overscan_last, 3);

    // 2. 256x256 dirty tile mask for small line edit + selection XOR diff
    let report = compute_dirty_tile_mask_for_rects(
        0,
        794.0,
        1123.0,
        1.0,
        &[RectPx {
            x: 70.0,
            y: 100.0,
            width: 120.0,
            height: 18.0,
        }],
    );
    assert_eq!(report.cols, 4);
    assert_eq!(report.rows, 5);
    assert_eq!(report.dirty_tile_indices, vec![0]);
    assert!(!report.full_page_dirty);

    let r1 = SelectionRect {
        page_idx: 0,
        x: 50.0,
        y: 50.0,
        width: 100.0,
        height: 20.0,
        baseline_y: 65.0,
        source_id: TextSourceId(0),
    };
    let r2 = SelectionRect {
        page_idx: 0,
        x: 50.0,
        y: 600.0,
        width: 100.0,
        height: 20.0,
        baseline_y: 615.0,
        source_id: TextSourceId(1),
    };
    let diff = compute_selection_diff_tile_mask(0, 794.0, 1123.0, 1.0, &[r1], &[r1, r2]);
    // Only r2's tile (row 2, col 0 -> idx = 2*4 + 0 = 8) should be dirty!
    assert_eq!(diff.dirty_tile_indices, vec![8]);

    // 3. 8-point resize handles + rotation handle + zero-drift rotated resize preview
    let obj = ObjectBounds {
        object_id: 42,
        page_idx: 0,
        kind: SceneObjectKind::Picture,
        x: 100.0,
        y: 200.0,
        width: 200.0,
        height: 100.0,
        rotation_deg: 90.0,
        z_plane: ObjectZPlane::InFrontOfText,
    };
    let handles = compute_object_handles(obj, 1.0);
    assert_eq!(handles.resize_handles.len(), 8);
    // Center is (200, 250). At 90° clockwise, local N (100, 0) -> offset (0, -50) rotated 90° -> (+50, 0) => (250, 250)!
    let h_n = &handles.resize_handles[1];
    assert_eq!(h_n.kind, ResizeHandleKind::N);
    assert!((h_n.x - 250.0).abs() < 1e-6);
    assert!((h_n.y - 250.0).abs() < 1e-6);
    assert_eq!(h_n.cursor_css, "ew-resize"); // N rotated 90° becomes East-West!

    // Rotation handle is 24px past N -> (274, 250)!
    assert!((handles.rotate_handle.x - 274.0).abs() < 1e-6);
    assert!((handles.rotate_handle.y - 250.0).abs() < 1e-6);

    // Resizing rotated object by dragging SE handle must keep opposite NW anchor stationary!
    let nw_before = obj.local_to_page(0.0, 0.0);
    let resized =
        compute_resize_preview(&obj, ResizeHandleKind::SE, 10.0, 30.0, false, false, 10.0);
    let nw_after = resized.local_to_page(0.0, 0.0);
    assert!(
        (nw_before.0 - nw_after.0).abs() < 1e-6 && (nw_before.1 - nw_after.1).abs() < 1e-6,
        "opposite anchor must remain stationary during rotated resize"
    );

    // 15° snap rotation preview
    let snapped = compute_rotate_preview(&obj, 250.0, 200.0, true); // 45° NE of center (200, 250)
    assert!((snapped - 45.0).abs() < 1e-6);

    // Reverse paint-order scene hit-test: Selected RotateHandle beats everything!
    let hit = hit_test_scene(
        0,
        handles.rotate_handle.x,
        handles.rotate_handle.y,
        2.0,
        1.0,
        &EditorSelection::object(42),
        &[obj],
        None,
    );
    assert_eq!(hit, SceneHitTest::RotateHandle { object_id: 42 });
}

#[test]
fn live_toc_and_korean_manuscript_stats_200_wonkoji() {
    let mut doc = Document::new_blank();
    let h1 = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 0,
        ..ParaShape::default()
    });
    let h2 = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        ..ParaShape::default()
    });

    // Build exact text: 205 chars including spaces -> ceil(205 / 200) = 2 sheets of 200자 원고지!
    let body_line = "대한민국 韓國 Korea ".repeat(10); // 14 chars * 10 = 140 chars
    let filler = "가나다라마바사아자차카타파하 ".repeat(4); // 15 chars * 4 = 60 chars

    doc.sections[0].paragraphs = vec![
        Paragraph::styled_text(h1, 0, "서론"), // 2 chars, 1 eojeol
        Paragraph::styled_text(h2, 0, "배경"), // 2 chars, 1 eojeol
        Paragraph::from_text(&body_line), // 140 chars, 30 eojeol (10 Hangul + 10 Hanja + 10 Latin)
        Paragraph::from_text(&filler),    // 60 chars, 4 eojeol
        Paragraph::styled_text(h1, 0, "결론"), // 2 chars, 1 eojeol
    ];
    // Total chars with spaces = 2 + 2 + 140 + 60 + 2 = 206 -> manuscript_200_pages == 2!

    let core = DocumentCore::new(doc);
    let toc = query_live_toc(&core);
    assert_eq!(toc.len(), 3);
    assert_eq!(toc[0].prefix, "1");
    assert_eq!(toc[0].title, "서론");
    assert_eq!(toc[0].page_number, 1);
    assert_eq!(toc[1].prefix, "1.1");
    assert_eq!(toc[1].title, "배경");
    assert_eq!(toc[2].prefix, "2");
    assert_eq!(toc[2].title, "결론");

    let stats = query_document_stats(&core);
    assert_eq!(stats.section_count, 1);
    assert_eq!(stats.paragraph_count, 5);
    assert_eq!(stats.char_count_with_spaces, 206);
    assert_eq!(stats.eojeol_count, 37);
    assert_eq!(stats.word_count, 37);
    assert_eq!(stats.hanja_count, 20); // "韓國" * 10
    assert_eq!(stats.latin_word_count, 10); // "Korea" * 10
    assert!(stats.char_count_no_spaces < stats.char_count_with_spaces);
    assert_eq!(stats.manuscript_200_pages, 2);
}

#[test]
fn korean_ime_inside_table_cell_and_undo_cancels_preedit_only() {
    let mut doc = Document::new_blank();
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    tbl.cell_mut(0, 1).unwrap().paragraphs = vec![Paragraph::from_text("초기")];
    doc.sections[0].paragraphs = vec![Paragraph::with_table(tbl)];

    let mut sess = EditorSession::from_document(doc);
    let cell_path = NodePath::table_cell(0, 0, 0, 0, 1, 0);
    sess.set_caret(EditorPosition::new(cell_path.clone(), "초기".len()));

    // Commit a prior edit so undo stack has 1 entry
    sess.insert_text("값").unwrap();
    assert_eq!(sess.core.undo_stack_summary().len(), 1);
    assert_eq!(
        resolve_paragraph(sess.document(), &cell_path)
            .unwrap()
            .plain_text(),
        "초기값"
    );

    // Start IME composition inside table cell
    sess.composition_start(Some("입")).unwrap();
    sess.composition_update("입력", vec![], 2);
    assert_eq!(
        sess.ime_preview().unwrap().composed_paragraph_preview,
        "초기값입력"
    );

    // Default ImeUndoPolicy::CancelPreeditOnly cancels active preedit WITHOUT popping prior undo frame!
    assert!(sess.undo().unwrap());
    assert!(!sess.ime.is_composing());
    assert_eq!(sess.core.undo_stack_summary().len(), 1);
    assert_eq!(
        resolve_paragraph(sess.document(), &cell_path)
            .unwrap()
            .plain_text(),
        "초기값"
    );

    // Now compose & commit inside the cell
    sess.composition_start(Some("완")).unwrap();
    sess.composition_commit(Some("완료")).unwrap();
    assert_eq!(
        resolve_paragraph(sess.document(), &cell_path)
            .unwrap()
            .plain_text(),
        "초기값완료"
    );
    assert_eq!(sess.core.undo_stack_summary().len(), 2);
}

#[test]
fn smart_backspace_allows_empty_table_delete_and_clears_page_break_first() {
    let mut doc = Document::new_blank();
    let empty_tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    let mut p_break = Paragraph::from_text("새 페이지");
    p_break.page_break = true;

    doc.sections[0].paragraphs = vec![
        Paragraph::with_table(empty_tbl),
        Paragraph::from_text(""),
        p_break,
    ];

    let mut sess = EditorSession::from_document(doc);

    // 1. Backspace at offset 0 of page_break paragraph clears page_break first without merging!
    sess.set_caret(EditorPosition::body(0, 2, 0));
    sess.handle_backspace().unwrap();
    assert_eq!(sess.document().sections[0].paragraphs.len(), 3);
    assert!(!sess.document().sections[0].paragraphs[2].page_break);

    // 2. Backspace on empty paragraph directly after a completely empty table deletes the empty table!
    sess.set_caret(EditorPosition::body(0, 1, 0));
    sess.handle_backspace().unwrap();
    assert_eq!(sess.document().sections[0].paragraphs.len(), 2);
    assert!(
        sess.document().sections[0].paragraphs[0]
            .tables()
            .next()
            .is_none()
    );
}

#[test]
fn f5_progressive_table_selection_and_rtf_table_roundtrip() {
    let mut doc = Document::new_blank();
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    tbl.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::from_text("항목")];
    tbl.cell_mut(0, 1).unwrap().paragraphs = vec![Paragraph::from_text("수량")];
    tbl.cell_mut(1, 0).unwrap().paragraphs = vec![Paragraph::from_text("사과")];
    tbl.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("5")];
    doc.sections[0].paragraphs = vec![Paragraph::with_table(tbl)];

    let mut sess = EditorSession::from_document(doc);
    sess.set_caret(EditorPosition::new(
        NodePath::table_cell(0, 0, 0, 0, 0, 0),
        0,
    ));

    // F5 tap 1 & 2 select single cell (0,0); tap 3 selects entire 2x2 table!
    sess.tap_f5().unwrap();
    sess.tap_f5().unwrap();
    if let EditorSelection::TableCellRange(cr) = sess.selection() {
        assert_eq!(cr.covered_anchors, vec![(0, 0)]);
    } else {
        panic!("expected TableCellRange after F5");
    }
    sess.tap_f5().unwrap();
    if let EditorSelection::TableCellRange(cr) = sess.selection() {
        assert_eq!(cr.start_row, 0);
        assert_eq!(cr.end_row, 1);
        assert_eq!(cr.start_col, 0);
        assert_eq!(cr.end_col, 1);
        assert_eq!(cr.covered_anchors.len(), 4);
    } else {
        panic!("expected full TableCellRange after 3rd F5");
    }

    // Copy entire table -> verify RTF table round-trip!
    let payload = sess.copy();
    assert!(payload.rtf.contains("\\trowd"));
    assert!(payload.rtf.contains("\\cell"));
    assert!(payload.rtf.contains("\\row"));
    let rtf_back = parse_rtf_to_fragment(&payload.rtf);
    let parsed_tbl = rtf_back
        .paragraphs
        .iter()
        .find_map(|p| p.tables().next())
        .expect("RTF table must parse back into Table IR");
    assert_eq!(parsed_tbl.rows.len(), 2);
    assert_eq!(parsed_tbl.cell(0, 0).unwrap().plain_text(), "항목");
    assert_eq!(parsed_tbl.cell(1, 1).unwrap().plain_text(), "5");
}

#[test]
fn editor_session_dirty_tile_tracking_and_lock_aspect_resize() {
    let mut sess = EditorSession::from_document(DocumentBuilder::new().paragraph("테스트").build());
    sess.clear_dirty_tiles();
    sess.mark_page_rect_dirty(
        0,
        RectPx {
            x: 260.0,
            y: 260.0,
            width: 50.0,
            height: 20.0,
        },
    );
    let report = sess.dirty_tile_mask(0);
    assert_eq!(report.dirty_tile_indices.len(), 1);
    assert!(report.tile_mask.is_dirty(1, 1));
    assert!(!report.tile_mask.is_dirty(0, 0));

    // Aspect-ratio locked corner resize keeps exact 2:1 ratio
    let obj = ObjectBounds {
        object_id: 7,
        page_idx: 0,
        kind: SceneObjectKind::Shape,
        x: 50.0,
        y: 50.0,
        width: 200.0,
        height: 100.0,
        rotation_deg: 0.0,
        z_plane: ObjectZPlane::Body,
    };
    let locked = compute_resize_preview(&obj, ResizeHandleKind::SE, 100.0, 10.0, true, false, 10.0);
    assert!((locked.width / locked.height - 2.0).abs() < 1e-6);
}
