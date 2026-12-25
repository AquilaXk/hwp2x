use hwp2x::document_core::{
    DiffKind, DocumentBuilder, DocumentCore, EditCommand, ParagraphStyle, QueryExpr,
    diff_documents, run_linear_scan,
};
use hwp2x::error::{DiagnosticContext, Hwp2xError, Hwp2xResultExt};
use hwp2x::model::{
    Alignment, ApplyPageTarget, BinDataItem, BorderEdge, BorderFill, BorderLineKind, CharShape,
    ColumnDef, Document, FootnoteObject, HeaderFooter, HeadingKind, InlineControl, LineSeg,
    MasterPage, Paragraph, PictureObject, Run, ShapeKind, ShapeObject, Table, TablePageBreak,
    TextBoxObject, TextWrapMode, UnderlineKind, VerticalAlign, VerticalTextMode,
};
use hwp2x::paint::{self, PaintOp};
use hwp2x::parser;
use hwp2x::parser::hwp5::record::{
    CharShapeAttrBits, ParaShapeAttrBits, RecordCursor, encode_utf16le, find_next_ctrl_u16,
    find_next_ctrl_utf16le_bytes, write_record,
};
use hwp2x::renderer::{equation, font_metrics, layout, pdf};
use hwp2x::serializer;
use hwp2x::units::{ColorRef, HwpUnit};
use std::sync::Arc;
use std::time::Instant;

// ============================================================================
// 1. Parser / Serializer Parity & Bit-Level Optimizations
// ============================================================================

#[test]
fn zero_copy_record_cursor_extended_and_truncated() {
    let mut stream = Vec::new();
    let small_payload = b"hello-hwp5";
    let large_payload = vec![0xABu8; 5000]; // forces extended 0xFFF 32-bit length header
    write_record(&mut stream, 66, 0, small_payload);
    write_record(&mut stream, 67, 1, &large_payload);
    // Append a deliberately truncated trailing record claiming 200 bytes with only 5 bytes present.
    let truncated_header: u32 = 68u32 | (2u32 << 10) | (200u32 << 20);
    stream.extend_from_slice(&truncated_header.to_le_bytes());
    stream.extend_from_slice(&[1, 2, 3, 4, 5]);

    let base_ptr = stream.as_ptr() as usize;
    let end_ptr = base_ptr + stream.len();

    let records: Vec<_> = RecordCursor::new(&stream).collect();
    assert_eq!(records.len(), 3);

    // Zero-copy proof: every yielded payload slice borrows directly inside `stream`.
    for rec in &records {
        let p = rec.data.as_ptr() as usize;
        assert!(p >= base_ptr && p + rec.data.len() <= end_ptr);
    }

    assert_eq!(records[0].tag_id, 66);
    assert_eq!(records[0].level, 0);
    assert_eq!(records[0].data, small_payload);

    assert_eq!(records[1].tag_id, 67);
    assert_eq!(records[1].level, 1);
    assert_eq!(records[1].data.len(), 5000);
    assert!(records[1].data.iter().all(|&b| b == 0xAB));

    // Lenient truncation recovery: clamped cleanly to the 5 remaining bytes without panic.
    assert_eq!(records[2].tag_id, 68);
    assert_eq!(records[2].level, 2);
    assert_eq!(records[2].data, &[1, 2, 3, 4, 5]);
}

#[test]
fn bit_packed_char_and_para_shape_attr_bits_roundtrip() {
    let cs = CharShapeAttrBits::default()
        .with_bold(true)
        .with_italic(true)
        .with_underline(UnderlineKind::Bottom)
        .with_strikeout(true)
        .with_outline(true)
        .with_shadow(true)
        .with_emboss(true)
        .with_engrave(true)
        .with_superscript(true)
        .with_subscript(false);

    assert!(cs.bold());
    assert!(cs.italic());
    assert_eq!(cs.underline(), UnderlineKind::Bottom);
    assert!(cs.strikeout());
    assert!(cs.outline());
    assert!(cs.shadow());
    assert!(cs.emboss());
    assert!(cs.engrave());
    assert!(cs.superscript());
    assert!(!cs.subscript());

    let cs2 = cs
        .with_superscript(false)
        .with_subscript(true)
        .with_bold(false);
    assert!(!cs2.bold());
    assert!(!cs2.superscript());
    assert!(cs2.subscript());
    assert!(cs2.italic());

    let ps = ParaShapeAttrBits::default()
        .with_alignment(Alignment::Center)
        .with_heading_kind(HeadingKind::Outline)
        .with_heading_level(3)
        .with_keep_with_next(true)
        .with_keep_lines_together(true)
        .with_page_break_before(true);

    assert_eq!(ps.alignment(), Alignment::Center);
    assert_eq!(ps.heading_kind(), HeadingKind::Outline);
    assert_eq!(ps.heading_level(), 3);
    assert!(ps.keep_with_next());
    assert!(ps.keep_lines_together());
    assert!(ps.page_break_before());
}

#[test]
fn swar_utf16le_control_scanner_accuracy() {
    // Mix Korean Hangul, ASCII, and embedded HWP control codes (< 32) across SWAR 4-unit boundaries.
    let mut units: Vec<u16> = "대한민국 Clean-Room HWP5 SWAR Scanner Test 2026"
        .encode_utf16()
        .collect();
    let ctrl_idx_1 = units.len();
    units.push(0x0009); // Tab control
    units.extend("다음문장ABCD".encode_utf16());
    let ctrl_idx_2 = units.len();
    units.push(0x000B); // Inline object control
    units.extend("끝".encode_utf16());

    let mut bytes = Vec::with_capacity(units.len() * 2);
    for &u in &units {
        bytes.extend_from_slice(&u.to_le_bytes());
    }

    assert_eq!(find_next_ctrl_u16(&units, 0), ctrl_idx_1);
    assert_eq!(find_next_ctrl_utf16le_bytes(&bytes, 0), ctrl_idx_1);
    assert_eq!(find_next_ctrl_u16(&units, ctrl_idx_1 + 1), ctrl_idx_2);
    assert_eq!(
        find_next_ctrl_utf16le_bytes(&bytes, ctrl_idx_1 + 1),
        ctrl_idx_2
    );
    assert_eq!(find_next_ctrl_u16(&units, ctrl_idx_2 + 1), units.len());
    assert_eq!(
        find_next_ctrl_utf16le_bytes(&bytes, ctrl_idx_2 + 1),
        units.len()
    );

    // Pure text with zero controls should scan to end without false positives.
    let pure = encode_utf16le("순수한글과English1234567890!@#$%^&*()");
    assert_eq!(find_next_ctrl_utf16le_bytes(&pure, 0), pure.len() / 2);
}

#[test]
fn hwp5_and_hwpx_deep_parity_roundtrip() {
    let mut doc = Document::new_blank();
    let sec = &mut doc.sections[0];
    sec.column_def = ColumnDef {
        count: 2,
        gap: HwpUnit::from_mm(6.0),
        same_width: true,
        separator_line: true,
    };
    sec.vertical_mode = VerticalTextMode::VerticalRotateLatin;
    sec.master_pages.push(MasterPage {
        target: ApplyPageTarget::Both,
        overlap: true,
        is_extension: false,
        paragraphs: vec![Paragraph::from_text("WATERMARK-MASTER")],
    });

    sec.paragraphs.clear();
    let mut p_lineseg = Paragraph::from_text("LineSeg 보존 검증 문단");
    p_lineseg.line_segs.push(LineSeg {
        text_start_pos: 0,
        vpos: HwpUnit::from_pt(0.0),
        line_height: HwpUnit::from_pt(16.0),
        text_height: HwpUnit::from_pt(10.0),
        baseline_distance: HwpUnit::from_pt(8.5),
        line_spacing: HwpUnit::from_pt(6.0),
        column_start_x: HwpUnit::ZERO,
        segment_width: HwpUnit::from_mm(140.0),
        flags: 0x0006_0000,
    });
    sec.paragraphs.push(p_lineseg);

    // Table with repeat_header, page_break, cell.vertical_align, cell.is_header
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    tbl.repeat_header = true;
    tbl.page_break = TablePageBreak::Cell;
    if let Some(c00) = tbl.cell_mut(0, 0) {
        c00.is_header = true;
        c00.vertical_align = VerticalAlign::Top;
        c00.paragraphs = vec![Paragraph::from_text("항목")];
    }
    if let Some(c10) = tbl.cell_mut(1, 0) {
        c10.is_header = false;
        c10.vertical_align = VerticalAlign::Bottom;
        c10.paragraphs = vec![Paragraph::from_text("하단정렬값")];
    }
    sec.paragraphs.push(Paragraph::with_table(tbl));

    // Shape with explicit x/y offsets, stroke width, and polyline points
    let shape = ShapeObject {
        kind: ShapeKind::Polygon,
        width: HwpUnit::from_mm(35.0),
        height: HwpUnit::from_mm(20.0),
        x_offset: HwpUnit::from_mm(5.0),
        y_offset: HwpUnit::from_mm(3.0),
        stroke_color: ColorRef::rgb(20, 90, 180),
        stroke_width: HwpUnit::from_mm(0.5),
        fill_color: Some(ColorRef::rgb(230, 240, 255)),
        points: vec![
            (HwpUnit::ZERO, HwpUnit::ZERO),
            (HwpUnit::from_mm(35.0), HwpUnit::ZERO),
            (HwpUnit::from_mm(17.5), HwpUnit::from_mm(20.0)),
        ],
        treat_as_char: true,
        wrap_mode: TextWrapMode::TopAndBottom,
        paragraphs: Vec::new(),
    };
    let mut p_shape = Paragraph::default();
    p_shape
        .runs
        .push(Run::control(0, InlineControl::Shape(Box::new(shape))));
    sec.paragraphs.push(p_shape);

    // --- HWP 5.0 round-trip ---
    let hwp5_bytes = serializer::serialize_hwp5(&doc).expect("serialize hwp5");
    let hwp5_doc = parser::parse_bytes(&hwp5_bytes).expect("parse hwp5");
    let h5_sec = &hwp5_doc.sections[0];
    assert_eq!(h5_sec.column_def.count, 2);
    assert!(h5_sec.column_def.separator_line);
    assert!(
        !h5_sec.paragraphs[0].line_segs.is_empty(),
        "HWP5 PARA_LINE_SEG must survive round-trip"
    );
    assert_eq!(
        h5_sec.paragraphs[0].line_segs[0].line_height,
        HwpUnit::from_pt(16.0)
    );
    let h5_tbl = h5_sec
        .paragraphs
        .iter()
        .flat_map(|p| &p.runs)
        .find_map(|r| match &r.control {
            Some(InlineControl::Table(t)) => Some(t.as_ref()),
            _ => None,
        })
        .expect("HWP5 table present");
    assert!(h5_tbl.repeat_header);
    assert_eq!(h5_tbl.page_break, TablePageBreak::Cell);
    assert!(h5_tbl.rows[0].cells[0].is_header);
    assert_eq!(h5_tbl.rows[0].cells[0].vertical_align, VerticalAlign::Top);
    assert_eq!(
        h5_tbl.rows[1].cells[0].vertical_align,
        VerticalAlign::Bottom
    );
    let h5_shape = h5_sec
        .paragraphs
        .iter()
        .flat_map(|p| &p.runs)
        .find_map(|r| match &r.control {
            Some(InlineControl::Shape(s)) => Some(s.as_ref()),
            _ => None,
        })
        .expect("HWP5 shape present");
    assert_eq!(h5_shape.x_offset, HwpUnit::from_mm(5.0));
    assert_eq!(h5_shape.y_offset, HwpUnit::from_mm(3.0));
    assert_eq!(h5_shape.points.len(), 3);

    // --- HWPX round-trip ---
    let hwpx_bytes = serializer::serialize_hwpx(&doc).expect("serialize hwpx");
    let hwpx_doc = parser::parse_bytes(&hwpx_bytes).expect("parse hwpx");
    let hx_sec = &hwpx_doc.sections[0];
    assert_eq!(hx_sec.column_def.count, 2);
    assert!(hx_sec.column_def.separator_line);
    assert_eq!(hx_sec.vertical_mode, VerticalTextMode::VerticalRotateLatin);
    assert_eq!(hx_sec.master_pages.len(), 1);
    assert!(
        hx_sec.master_pages[0].paragraphs[0]
            .plain_text()
            .contains("WATERMARK-MASTER")
    );
    let hx_ls_para = hx_sec
        .paragraphs
        .iter()
        .find(|p| p.plain_text().contains("LineSeg 보존 검증 문단"))
        .expect("HWPX LineSeg paragraph present");
    assert!(
        !hx_ls_para.line_segs.is_empty(),
        "HWPX <hp:linesegarray> must survive round-trip"
    );
    assert_eq!(hx_ls_para.line_segs[0].line_height, HwpUnit::from_pt(16.0));
    let hx_tbl = hx_sec
        .paragraphs
        .iter()
        .flat_map(|p| &p.runs)
        .find_map(|r| match &r.control {
            Some(InlineControl::Table(t)) => Some(t.as_ref()),
            _ => None,
        })
        .expect("HWPX table present");
    assert_eq!(hx_tbl.page_break, TablePageBreak::Cell);
    assert_eq!(hx_tbl.rows[0].cells[0].vertical_align, VerticalAlign::Top);
    assert_eq!(
        hx_tbl.rows[1].cells[0].vertical_align,
        VerticalAlign::Bottom
    );
}

#[test]
fn hml_textbox_footnote_endnote_header_footer_tab_linebreak_roundtrip() {
    let mut doc = Document::new_blank();
    let sec = &mut doc.sections[0];
    sec.headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("HML 상단 머리말")],
    });
    sec.footers.push(HeaderFooter {
        is_footer: true,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("HML 하단 꼬리말")],
    });
    sec.paragraphs.clear();

    let mut p = Paragraph::default();
    p.runs.push(Run::text(0, "앞부분"));
    p.runs.push(Run::control(0, InlineControl::Tab));
    p.runs.push(Run::text(0, "탭이후"));
    p.runs.push(Run::control(0, InlineControl::LineBreak));
    p.runs.push(Run::text(0, "줄바꿈이후"));
    p.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("각주 본문")],
        })),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: true,
            paragraphs: vec![Paragraph::from_text("미주 본문")],
        })),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::TextBox(Box::new(TextBoxObject {
            width: HwpUnit::from_mm(50.0),
            height: HwpUnit::from_mm(20.0),
            border_fill_id: 1,
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            paragraphs: vec![Paragraph::from_text("글상자 내용")],
        })),
    ));
    sec.paragraphs.push(p);

    let hml = serializer::serialize_hml(&doc, false).expect("serialize hml");
    assert!(hml.contains("<RECTANGLE"));
    assert!(hml.contains("<DRAWTEXT"));
    assert!(hml.contains("<FOOTNOTE"));
    assert!(hml.contains("<ENDNOTE"));
    assert!(hml.contains("<HEADER"));
    assert!(hml.contains("<FOOTER"));
    assert!(hml.contains("<TAB"));
    assert!(hml.contains("<LINEBREAK"));

    let parsed = parser::parse_bytes(hml.as_bytes()).expect("parse hml");
    let ps = &parsed.sections[0];
    assert_eq!(ps.headers.len(), 1);
    assert_eq!(ps.footers.len(), 1);
    let runs = &ps.paragraphs[0].runs;
    assert!(
        runs.iter()
            .any(|r| matches!(r.control, Some(InlineControl::Tab)))
    );
    assert!(
        runs.iter()
            .any(|r| matches!(r.control, Some(InlineControl::LineBreak)))
    );
    assert!(runs.iter().any(|r| matches!(
        r.control,
        Some(InlineControl::Footnote(ref f)) if !f.is_endnote && f.paragraphs[0].plain_text().contains("각주 본문")
    )));
    assert!(runs.iter().any(|r| matches!(
        r.control,
        Some(InlineControl::Footnote(ref f)) if f.is_endnote && f.paragraphs[0].plain_text().contains("미주 본문")
    )));
    assert!(runs.iter().any(|r| matches!(
        r.control,
        Some(InlineControl::TextBox(ref tb)) if tb.paragraphs[0].plain_text().contains("글상자 내용")
    )));
}

// ============================================================================
// 2. Rendering Fidelity & Bit-Level Layout Optimizations
// ============================================================================

#[test]
fn font_metrics_bit_cache_consistency_and_speed() {
    font_metrics::clear_metrics_caches();
    let sample_chars: Vec<char> =
        "The quick brown fox jumps over 1234567890 대한민국 한글 측정 테스트!"
            .chars()
            .collect();

    // Cold pass populates ASCII fast-path table + bit-keyed HashMap cache.
    let cold_widths: Vec<f64> = sample_chars
        .iter()
        .map(|&ch| font_metrics::measure_glyph_advance_px(ch, 14.0, false))
        .collect();
    let (ascii_tables, adv_entries, _) = font_metrics::cache_stats();
    assert!(
        ascii_tables >= 1,
        "ASCII fast-path table should be populated"
    );
    assert!(
        adv_entries >= 1,
        "Non-ASCII bit-keyed cache should be populated"
    );

    // Warm pass: exact bit-identical results & high throughput.
    let t0 = Instant::now();
    for _ in 0..200 {
        for (&ch, &expected) in sample_chars.iter().zip(&cold_widths) {
            let w = font_metrics::measure_glyph_advance_px(ch, 14.0, false);
            assert_eq!(w, expected);
        }
    }
    let warm_ms = t0.elapsed().as_millis();
    assert!(
        warm_ms < 1000,
        "200x cached glyph measurement pass should finish well under 1s, took {warm_ms}ms"
    );
}

#[test]
fn table_row_col_span_merged_grid_vertical_align_and_double_triple_borders() {
    let mut doc = Document::new_blank();
    // BorderFill id 10: DoubleSlim top/right, SlimThick bottom, SlimThickSlim left
    doc.doc_info.border_fills.push(BorderFill {
        id: 10,
        left: BorderEdge {
            kind: BorderLineKind::SlimThickSlim,
            width: HwpUnit::from_mm(0.4),
            color: ColorRef::BLACK,
        },
        right: BorderEdge {
            kind: BorderLineKind::DoubleSlim,
            width: HwpUnit::from_mm(0.4),
            color: ColorRef::BLACK,
        },
        top: BorderEdge {
            kind: BorderLineKind::DoubleSlim,
            width: HwpUnit::from_mm(0.4),
            color: ColorRef::BLACK,
        },
        bottom: BorderEdge {
            kind: BorderLineKind::SlimThick,
            width: HwpUnit::from_mm(0.4),
            color: ColorRef::BLACK,
        },
        background_color: Some(ColorRef::rgb(245, 248, 255)),
    });

    // 3x3 table where cell (0,0) spans 2 rows x 2 cols, and col 2 tests Top vs Bottom VerticalAlign.
    let mut tbl = Table::new_grid(1, 3, 3, HwpUnit::from_mm(120.0));
    if let Some(c) = tbl.cell_mut(0, 0) {
        c.row_span = 2;
        c.col_span = 2;
        c.border_fill_id = 10;
        c.vertical_align = VerticalAlign::Center;
        c.paragraphs = vec![Paragraph::from_text("MERGED-2X2")];
    }
    if let Some(c) = tbl.cell_mut(0, 2) {
        c.vertical_align = VerticalAlign::Top;
        c.paragraphs = vec![Paragraph::from_text("TOP-CELL")];
    }
    if let Some(c) = tbl.cell_mut(1, 2) {
        c.vertical_align = VerticalAlign::Bottom;
        c.paragraphs = vec![Paragraph::from_text("BOTTOM-CELL")];
    }
    // Remove covered cells from row 0 col 1 and row 1 cols 0..2 to reflect merged storage
    tbl.rows[0].cells.retain(|c| c.col != 1);
    tbl.rows[1].cells.retain(|c| c.col == 2);

    let block = layout::layout_table_rows(&tbl, &[0, 1, 2], &doc.doc_info, 40.0, 40.0, 450.0);
    assert!(block.height_px > 40.0);

    // Merged cell text must be drawn exactly once.
    let merged_draws = block
        .ops
        .iter()
        .filter(
            |(_, op)| matches!(op, PaintOp::TextRun { text, .. } if text.contains("MERGED-2X2")),
        )
        .count();
    assert_eq!(merged_draws, 1);

    // DoubleSlim / SlimThick / SlimThickSlim must emit multiple parallel StrokeLine ops.
    let stroke_lines: Vec<_> = block
        .ops
        .iter()
        .filter(|(_, op)| matches!(op, PaintOp::StrokeLine { .. }))
        .collect();
    assert!(
        stroke_lines.len() >= 18,
        "Expected parallel multi-line borders to emit >=18 StrokeLine ops, got {}",
        stroke_lines.len()
    );

    // VerticalAlign check: TOP-CELL baseline y < BOTTOM-CELL baseline y
    let top_y = block
        .ops
        .iter()
        .find_map(|(_, op)| match op {
            PaintOp::TextRun { text, y, .. } if text.contains("TOP-CELL") => Some(*y),
            _ => None,
        })
        .expect("TOP-CELL rendered");
    let bottom_y = block
        .ops
        .iter()
        .find_map(|(_, op)| match op {
            PaintOp::TextRun { text, y, .. } if text.contains("BOTTOM-CELL") => Some(*y),
            _ => None,
        })
        .expect("BOTTOM-CELL rendered");
    assert!(bottom_y > top_y);
}

#[test]
fn kinsoku_line_breaking_and_text_effects() {
    assert!(layout::is_kinsoku_no_line_start('.'));
    assert!(layout::is_kinsoku_no_line_start(')'));
    assert!(layout::is_kinsoku_no_line_start('」'));
    assert!(layout::is_kinsoku_no_line_end('('));
    assert!(layout::is_kinsoku_no_line_end('「'));

    let mut doc = Document::new_blank();
    let cs_sup = doc.doc_info.push_char_shape(CharShape {
        superscript: true,
        shadow: true,
        ..CharShape::default()
    });
    let cs_sub = doc.doc_info.push_char_shape(CharShape {
        subscript: true,
        ..CharShape::default()
    });

    let mut p = Paragraph::default();
    p.runs.push(Run::text(0, "가나다라마바사아자차카타파하."));
    p.runs.push(Run::text(cs_sup, "SUP"));
    p.runs.push(Run::text(cs_sub, "SUB"));

    let laid = layout::layout_paragraph_with_context(
        &p,
        &doc.doc_info,
        40.0,
        100.0,
        110.0,
        None,
        VerticalTextMode::Horizontal,
    );

    // No wrapped line should start with a forbidden closing punctuation '.'
    for (_, op) in &laid.ops {
        if let PaintOp::TextRun { text, .. } = op {
            assert!(
                !text.starts_with('.'),
                "Kinsoku violation: line started with '.' in {text:?}"
            );
        }
    }

    // Superscript baseline should be higher (smaller y) than subscript baseline on the same line,
    // and shadow text should emit at least 2 TextRun ops for "SUP".
    let sup_ys: Vec<f64> = laid
        .ops
        .iter()
        .filter_map(|(_, op)| match op {
            PaintOp::TextRun { text, y, .. } if text == "SUP" => Some(*y),
            _ => None,
        })
        .collect();
    let sub_y = laid
        .ops
        .iter()
        .find_map(|(_, op)| match op {
            PaintOp::TextRun { text, y, .. } if text == "SUB" => Some(*y),
            _ => None,
        })
        .expect("SUB rendered");
    assert!(
        sup_ys.len() >= 2,
        "Shadow effect should emit shadow + foreground TextRun ops for SUP"
    );
    assert!(
        sup_ys.iter().copied().fold(f64::INFINITY, f64::min) < sub_y,
        "Superscript baseline must sit above subscript baseline"
    );
}

#[test]
fn advanced_hancom_equations_and_pdf_embedded_png_xobject() {
    // 1. Advanced equation syntax: LEFT/RIGHT, ATOP, FROM/TO, CASES, LONGDIV, decorations, font mods
    let scripts = [
        "LEFT ( {a + b} OVER {c + d} RIGHT )",
        "n ATOP k",
        "SUM FROM {i=1} TO {n} i^2 + INT FROM 0 TO inf e^{-x} dx",
        "CASES { x^2 , x >= 0 # -x , x < 0 }",
        "LONGDIV {1234} {12}",
        "HAT a + BAR b + VEC v + TILDE x + DOT y + DDOT z + UNDER u + OVERLINE w + BOX m",
        "CHECK c + ACUTE a + GRAVE g + BREVE b + ARCH r + DYAD d",
        "BOLD F = RM m cdot IT a",
    ];
    for script in scripts {
        let bx = equation::layout_equation(script, 14.0, ColorRef::BLACK);
        assert!(
            bx.width > 0.0 && bx.height > 0.0 && !bx.ops.is_empty(),
            "Equation failed to lay out: {script}"
        );
    }

    // 2. PDF embedded PNG Image XObject with alpha SMask + byte-for-byte determinism
    let mut doc = Document::new_blank();
    let mut pix = tiny_skia::Pixmap::new(6, 6).unwrap();
    pix.fill(tiny_skia::Color::from_rgba8(220, 40, 60, 180)); // semi-transparent triggers /SMask
    let png_bytes = pix.encode_png().unwrap();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: png_bytes,
    });
    doc.sections[0].paragraphs.clear();
    let mut p = Paragraph::default();
    p.runs.push(Run::text(0, "PDF PNG XObject Test"));
    p.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 1,
            width: HwpUnit::from_mm(25.0),
            height: HwpUnit::from_mm(25.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "red-alpha".to_string(),
        }),
    ));
    doc.sections[0].paragraphs.push(p);

    let core = DocumentCore::new(doc);
    let tree = core.build_page_layer_tree(0).expect("page 0 tree");
    let pdf1 = pdf::render_pdf_bytes(std::slice::from_ref(&tree));
    let pdf2 = pdf::render_pdf_bytes(std::slice::from_ref(&tree));
    assert_eq!(
        pdf1, pdf2,
        "PDF with embedded PNG must be byte-deterministic"
    );

    let pdf_str = String::from_utf8_lossy(&pdf1);
    assert!(pdf_str.contains("/XObject"));
    assert!(pdf_str.contains("/Subtype /Image"));
    assert!(pdf_str.contains("/ColorSpace /DeviceRGB"));
    assert!(pdf_str.contains("/SMask"));
    assert!(pdf_str.contains("/FlateDecode"));
    let _ = paint::PAINT_IR_SCHEMA_VERSION;
}

// ============================================================================
// 3. Query Optimizer, Layout Cache, DocumentBuilder, Diagnostics & Diff
// ============================================================================

#[test]
fn query_optimizer_stress_500_paragraphs_selectivity_and_linear_equivalence() {
    let mut builder = DocumentBuilder::new()
        .title("500-Paragraph Stress Benchmark")
        .author("Audit Verifier")
        .header("Clean-Room Stress Report")
        .footer("Confidential");

    // Section 0: 350 paragraphs + 1 rare needle + 1 table + 1 equation + 1 field
    for i in 0..350 {
        if i == 173 {
            builder =
                builder.paragraph("common_report_body uniqueneedle999 quarterly financial summary");
        } else {
            builder = builder.paragraph(format!(
                "common_report_body paragraph number {i} standard Korean 공문서 본문 내용"
            ));
        }
    }
    builder = builder
        .table_from_rows(
            ["항목", "수량", "비고"],
            [
                ["서버", "10", "common_report_body table_rare_alpha"],
                ["합계", "=SUM(ABOVE)", "자동계산"],
            ],
        )
        .equation("SUM FROM {i=1} TO {n} x_i")
        .field("승인자", "김영희");

    // Section 1: 150 more paragraphs (total 500 body paragraphs)
    builder = builder.new_section();
    for i in 350..500 {
        builder = builder.paragraph(format!(
            "common_report_body section_two item {i} 부록 데이터"
        ));
    }

    let core = builder.build_core();

    // 1. Verify selectivity ordering in And: broad predicate listed first MUST be reordered
    //    behind the rare selective predicate by QueryPlanner.
    let and_expr = QueryExpr::And(vec![
        QueryExpr::TextContains("common_report_body".to_string()),
        QueryExpr::ExactToken("uniqueneedle999".to_string()),
    ]);
    let res = core.run_query(&and_expr);
    assert_eq!(res.hits.len(), 1);
    let explain = res.plan.explain();
    assert!(explain.contains("QUERY PLAN"));
    assert_eq!(res.plan.root.children.len(), 2);
    assert!(
        res.plan.root.children[0].estimated_cost <= res.plan.root.children[1].estimated_cost,
        "Planner must order cheaper/more-selective child first:\n{explain}"
    );
    assert!(
        res.plan.root.children[0]
            .predicate
            .contains("uniqueneedle999"),
        "Expected selective token first in plan:\n{explain}"
    );

    // 2. Verify exact equivalence between indexed QueryPlanner and linear scan across all operators
    let queries = vec![
        and_expr,
        QueryExpr::TextContains("부록 데이터".to_string()),
        QueryExpr::TextContains("ab".to_string()), // < 3 chars linear fallback
        QueryExpr::FieldEquals {
            name: "승인자".to_string(),
            value: "김영희".to_string(),
        },
        QueryExpr::And(vec![
            QueryExpr::InSection(0),
            QueryExpr::InTable,
            QueryExpr::TextContains("table_rare_alpha".to_string()),
        ]),
        QueryExpr::HasEquation,
        QueryExpr::Or(vec![
            QueryExpr::ExactToken("uniqueneedle999".to_string()),
            QueryExpr::HasEquation,
        ]),
        QueryExpr::And(vec![
            QueryExpr::InSection(1),
            QueryExpr::Not(Box::new(QueryExpr::TextContains("item 400".to_string()))),
            QueryExpr::TextContains("item 40".to_string()),
        ]),
    ];

    for q in &queries {
        let indexed = core.run_query(q).hits;
        let linear = run_linear_scan(core.document(), q);
        let norm = |hits: &[hwp2x::SearchHit]| -> Vec<_> {
            let mut v: Vec<_> = hits
                .iter()
                .map(|h| (h.section, h.paragraph, h.table_cell, h.snippet.clone()))
                .collect();
            v.sort();
            v
        };
        assert_eq!(
            norm(&indexed),
            norm(&linear),
            "Indexed query diverged from linear scan for {q:?}"
        );
    }
}

#[test]
fn layout_cache_o1_hit_speedup_and_invalidation() {
    let mut builder = DocumentBuilder::new().title("Layout Cache Stress");
    for i in 0..80 {
        builder = builder.paragraph(format!(
            "문단 #{i}: Clean-Room pagination & revision-keyed LayoutCache performance validation."
        ));
    }
    let mut core = builder.build_core();

    let t_cold = Instant::now();
    let pages_cold = core.layout_pages_shared();
    let cold_us = t_cold.elapsed().as_micros();
    assert!(!pages_cold.is_empty());

    let t_warm = Instant::now();
    let pages_warm = core.layout_pages_shared();
    let warm_us = t_warm.elapsed().as_micros();

    assert!(
        Arc::ptr_eq(&pages_cold, &pages_warm),
        "Same-revision LayoutCache hit must return exact Arc without recomputing"
    );
    let stats = core.layout_cache_stats();
    assert_eq!(stats.page_misses, 1);
    assert_eq!(stats.page_hits, 1);
    assert!(
        warm_us <= cold_us.max(50),
        "Cached hit ({warm_us}us) should not be slower than cold layout ({cold_us}us)"
    );

    let tree0_a = core.build_page_layer_tree_shared(0).expect("page 0");
    let tree0_b = core.build_page_layer_tree_shared(0).expect("page 0 cached");
    assert!(Arc::ptr_eq(&tree0_a, &tree0_b));

    // Mutate document -> revision increments -> cache automatically invalidates
    core.execute(EditCommand::InsertParagraph {
        section: 0,
        index: 0,
        text: "New top paragraph triggering invalidation".to_string(),
    })
    .unwrap();
    let pages_after = core.layout_pages_shared();
    assert!(!Arc::ptr_eq(&pages_cold, &pages_after));
    assert_eq!(
        core.layout_cache_stats().cached_revision,
        Some(core.revision())
    );
}

#[test]
fn document_builder_diagnostics_and_structural_diff() {
    let doc_a = DocumentBuilder::new()
        .title("Report v1")
        .author("Alice")
        .heading(1, "Overview")
        .styled_paragraph(
            "Styled lead paragraph",
            ParagraphStyle::new()
                .font_size_pt(12.0)
                .bold(true)
                .alignment(Alignment::Left),
        )
        .table_from_rows(["Item", "Price"], [["A", "100"], ["Total", "=SUM(ABOVE)"]])
        .labeled_field("Reviewer: ", "reviewer", "Bob")
        .build();

    let doc_b = DocumentBuilder::new()
        .title("Report v2")
        .author("Alice")
        .heading(1, "Overview")
        .styled_paragraph(
            "Updated lead paragraph",
            ParagraphStyle::new()
                .font_size_pt(12.0)
                .bold(true)
                .alignment(Alignment::Left),
        )
        .table_from_rows(["Item", "Price"], [["A", "250"], ["Total", "=SUM(ABOVE)"]])
        .labeled_field("Reviewer: ", "reviewer", "Carol")
        .paragraph("Added closing remarks")
        .build();

    let diff = diff_documents(&doc_a, &doc_b);
    assert!(!diff.identical);
    assert_eq!(diff.metadata_changes.len(), 1);
    assert_eq!(diff.metadata_changes[0].field, "title");
    assert!(
        diff.paragraph_diffs
            .iter()
            .any(|d| d.kind == DiffKind::Modified)
    );
    assert!(
        diff.paragraph_diffs
            .iter()
            .any(|d| d.kind == DiffKind::Added)
    );
    assert!(
        diff.table_cell_diffs
            .iter()
            .any(|d| d.row == 1 && d.col == 1 && d.kind == DiffKind::Modified)
    );
    assert!(
        diff.field_diffs
            .iter()
            .any(|d| d.name == "reviewer" && d.kind == DiffKind::Modified)
    );
    assert!(diff.total_changes() >= 4);

    // DiagnosticContext + Hwp2xResultExt formatting check
    let res: hwp2x::Result<()> = Err(Hwp2xError::InvalidFormat("corrupt header".into()))
        .with_diagnostic(
            DiagnosticContext::new()
                .with_file("sample.hwp")
                .with_section(0)
                .with_offset(0x40)
                .with_hint("check FileHeader signature"),
        );
    let err = res.unwrap_err();
    let diag = err.format_diagnostic();
    assert!(diag.contains("sample.hwp"));
    assert!(diag.contains("byte offset 0x40"));
    assert!(diag.contains("check FileHeader signature"));
}

// ============================================================================
// 4. Wave 2 P0 Spec Errata, Rendering Parity & Security/DX Regression Tests
// ============================================================================

#[test]
fn wave2_strikeout_3d_placeholder_and_bounded_deflate_guard() {
    // Hancom 3D placeholder shapes (13..=15) in bits 26..=29 MUST NOT trigger strikeout.
    let raw_3d_placeholder: u32 = (1 << 18) | (13 << 26);
    assert!(!CharShapeAttrBits::new(raw_3d_placeholder).strikeout());

    let raw_shape15: u32 = (1 << 18) | (15 << 26);
    assert!(!CharShapeAttrBits::new(raw_shape15).strikeout());

    // Valid strikeout shape (0..=12) MUST trigger strikeout.
    let raw_valid: u32 = (1 << 18) | (1 << 26);
    assert!(CharShapeAttrBits::new(raw_valid).strikeout());

    // Bounded deflate guard rejects payloads exceeding max_bytes.
    let payload = vec![b'A'; 4096];
    let compressed = hwp2x::parser::hwp5::record::compress_stream(&payload).expect("compress");
    let ok = hwp2x::parser::hwp5::record::decompress_stream_bounded(&compressed, 8192)
        .expect("within cap");
    assert_eq!(ok.len(), 4096);
    let err = hwp2x::parser::hwp5::record::decompress_stream_bounded(&compressed, 512)
        .expect_err("must reject payload over 512-byte cap");
    assert_eq!(err.exit_code(), 4);
}

#[test]
fn wave2_hwpx_inverted_landscape_and_hwp5_hwpx_1to1_paragraph_index_parity() {
    // 1. Sample document round-tripped to BOTH HWP5 and HWPX must diff as structurally identical
    //    (proving <hp:secPr> is embedded in the first real paragraph with zero index shift).
    let sample = Document::sample_demo();
    let hwp5_bytes = serializer::serialize_hwp5(&sample).expect("hwp5");
    let hwpx_bytes = serializer::serialize_hwpx(&sample).expect("hwpx");
    let d5 = parser::parse_bytes(&hwp5_bytes).expect("parse hwp5");
    let dx = parser::parse_bytes(&hwpx_bytes).expect("parse hwpx");
    let diff = diff_documents(&d5, &dx);
    assert!(
        diff.identical,
        "HWP5 and HWPX round-trips must be structurally identical, got: {}",
        diff.summary
    );

    // 2. Inverted HWPX landscape parity: landscape=true serializes NARROWLY and parses back true;
    //    landscape=false serializes WIDELY and parses back false.
    let mut land_doc = DocumentBuilder::new()
        .page_size(210.0, 297.0, true)
        .paragraph("Landscape page test")
        .build();
    let land_hwpx = serializer::serialize_hwpx(&land_doc).expect("serialize landscape hwpx");
    let parsed_land = parser::parse_bytes(&land_hwpx).expect("parse landscape hwpx");
    assert!(parsed_land.sections[0].page_def.landscape);

    land_doc.sections[0].page_def.landscape = false;
    let port_hwpx = serializer::serialize_hwpx(&land_doc).expect("serialize portrait hwpx");
    let parsed_port = parser::parse_bytes(&port_hwpx).expect("parse portrait hwpx");
    assert!(!parsed_port.sections[0].page_def.landscape);
}

#[test]
fn wave2_lenient_cfb_reads_valid_and_truncated_hwp5_container() {
    let sample = Document::sample_demo();
    let bytes = serializer::serialize_hwp5(&sample).expect("serialize hwp5");
    let cfb = hwp2x::parser::hwp5::lenient_cfb::LenientCfb::parse(&bytes)
        .expect("LenientCfb parses valid HWP5");
    assert!(cfb.read_stream("/FileHeader").is_some());
    assert!(cfb.read_stream("/DocInfo").is_some());
    assert!(cfb.read_stream("/BodyText/Section0").is_some());

    // Truncate final 200 bytes (simulating a slightly truncated real-world Hancom file)
    let truncated = &bytes[..bytes.len().saturating_sub(200)];
    let cfb_trunc = hwp2x::parser::hwp5::lenient_cfb::LenientCfb::parse(truncated)
        .expect("LenientCfb survives truncated tail without panic");
    assert!(cfb_trunc.read_stream("/FileHeader").is_some());
}

#[test]
fn wave2_print_vs_screen_clickhere_suppression_and_exact_tab_align() {
    use hwp2x::model::{FieldControl, FieldKind, TabAlign, TabDef, TabStop};
    use hwp2x::renderer::{layout::RenderProfile, svg};

    let mut doc = Document::new_blank();
    doc.doc_info.tab_defs.push(TabDef {
        id: 1,
        auto_tab_left: false,
        auto_tab_right: false,
        stops: vec![
            TabStop {
                position: HwpUnit::from_mm(70.0),
                align: TabAlign::Center,
                leader: BorderLineKind::Dot,
            },
            TabStop {
                position: HwpUnit::from_mm(130.0),
                align: TabAlign::Right,
                leader: BorderLineKind::None,
            },
        ],
    });
    doc.doc_info.para_shapes[0].tab_def_id = 1;

    doc.sections[0].paragraphs.clear();
    let mut p = Paragraph::default();
    // Unmodified ClickHere guide (text == instruction) -> shown in Screen, suppressed in Print.
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::ClickHere,
            name: "guide_only".to_string(),
            command: "clickhere".to_string(),
            instruction: "여기에 성명을 입력하세요".to_string(),
            text: "여기에 성명을 입력하세요".to_string(),
        }),
    ));
    // User-filled ClickHere field -> shown in BOTH Screen and Print.
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::ClickHere,
            name: "filled_user".to_string(),
            command: "clickhere".to_string(),
            instruction: "부서를 입력하세요".to_string(),
            text: "플랫폼엔지니어링팀".to_string(),
        }),
    ));
    p.runs.push(Run::control(0, InlineControl::Tab));
    p.runs.push(Run::text(0, "가운데"));
    p.runs.push(Run::control(0, InlineControl::Tab));
    p.runs.push(Run::text(0, "우측끝"));
    doc.sections[0].paragraphs.push(p);

    let core = DocumentCore::new(doc);
    let tree = core.build_page_layer_tree(0).expect("page 0");
    let svg_screen = svg::render_page_svg_with_profile(&tree, false, false, RenderProfile::Screen);
    let svg_print = svg::render_page_svg_with_profile(&tree, false, false, RenderProfile::Print);

    assert!(svg_screen.contains("여기에 성명을 입력하세요"));
    assert!(!svg_print.contains("여기에 성명을 입력하세요"));
    assert!(svg_print.contains("플랫폼엔지니어링팀"));
    assert!(svg_print.contains("우측끝"));
}

#[test]
fn wave2_security_inspect_redact_sanitize_and_exit_codes() {
    use hwp2x::document_core::SanitizeOptions;

    let mut core = DocumentBuilder::new()
        .title("기밀 보고서")
        .author("홍길동")
        .paragraph("담당자 홍길동 연락처 010-1234-5678")
        .field("작성자", "홍길동")
        .header("기밀 헤더")
        .build_core();

    let report = core.inspect();
    assert!(report.paragraph_count >= 1);
    assert_eq!(report.field_count, 1);
    assert_eq!(report.header_count, 1);
    assert!(report.validation.valid);

    let red = core.redact("홍길동", "[MASKED]");
    assert!(red.occurrences_replaced >= 2);
    assert!(!core.to_plain_text().contains("홍길동"));
    assert!(core.to_plain_text().contains("[MASKED]"));

    // Undo restores redacted content cleanly.
    assert!(core.undo());
    assert!(core.to_plain_text().contains("홍길동"));

    let san = core.sanitize(&SanitizeOptions {
        strip_metadata: true,
        clear_fields: true,
        strip_headers_footers: true,
    });
    assert!(san.metadata_fields_cleared.iter().any(|f| f == "title"));
    assert!(san.metadata_fields_cleared.iter().any(|f| f == "author"));
    assert_eq!(san.fields_cleared, 1);
    assert_eq!(san.headers_footers_removed, 1);
    assert_eq!(core.document().summary.author, "");

    // Deterministic CLI exit code mapping
    assert_eq!(Hwp2xError::InvalidFormat("bad".into()).exit_code(), 4);
    assert_eq!(Hwp2xError::Unsupported("enc".into()).exit_code(), 3);
    assert_eq!(Hwp2xError::Command("cmd".into()).exit_code(), 1);
}
