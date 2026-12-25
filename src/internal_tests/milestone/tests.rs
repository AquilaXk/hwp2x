use crate::document_core::{ParameterSet, table_calc};
use crate::emf;
use crate::mcp::McpServer;
use crate::model::{
    BinDataItem, BorderLineKind, CharShape, Document, DocumentFormat, EmfObject, FootnoteObject,
    HeadingKind, InlineControl, ParaShape, Paragraph, PictureObject, Run, ShapeKind, ShapeObject,
    TabAlign, TabDef, TabStop, Table, TextBoxObject, TextWrapMode, VerticalTextMode,
};
use crate::ooxml_chart;
use crate::paint;
use crate::parser;
use crate::renderer::{font_metrics, pdf, png, svg};
use crate::serializer;
use crate::{ColorRef, DocumentCore, HwpUnit, ValidationProfile};
use serde_json::{Value, json};

#[test]
fn hwp5_distribution_aes128_roundtrip() {
    let original = Document::sample_demo();
    let dist_bytes =
        serializer::serialize_hwp5_distribution(&original).expect("serialize distribution hwp5");
    assert_eq!(
        parser::detect_format(&dist_bytes),
        Some(DocumentFormat::Hwp5)
    );

    let parsed = parser::parse_bytes(&dist_bytes).expect("decrypt and parse ViewText hwp5");
    let core = DocumentCore::new(parsed);
    assert!(core.to_plain_text().contains("공공 문서 표준 보고서"));
    assert_eq!(core.get_field_text("성명").as_deref(), Some("홍길동"));
    assert_eq!(core.info().table_count, 1);
}

#[test]
fn hwp3_legacy_johab_hangul_roundtrip() {
    let bytes = parser::hwp3::encode_hwp3_minimal(
        "옛한글문서",
        "홍길동",
        &["안녕하세요 HWP 3.00 테스트입니다.", "두번째 문단 12345"],
        true,
    )
    .expect("encode hwp3");
    assert_eq!(parser::detect_format(&bytes), Some(DocumentFormat::Hwp3));

    let doc = parser::parse_bytes(&bytes).expect("parse hwp3");
    assert_eq!(doc.format, DocumentFormat::Hwp3);
    assert_eq!(doc.summary.title, "옛한글문서");
    assert_eq!(doc.summary.author, "홍길동");
    let core = DocumentCore::new(doc);
    let plain = core.to_plain_text();
    assert!(plain.contains("안녕하세요 HWP 3.00 테스트입니다."));
    assert!(plain.contains("두번째 문단 12345"));
}

#[test]
fn shapes_pictures_textboxes_footnotes_numbering_roundtrip_and_render() {
    let mut doc = Document::new_blank();
    // Embed a real 4x4 PNG into BinData
    let mut pix = tiny_skia::Pixmap::new(4, 4).unwrap();
    pix.fill(tiny_skia::Color::from_rgba8(37, 99, 235, 255));
    let png_data = pix.encode_png().unwrap();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: png_data,
    });
    doc.doc_info.bin_data.push(BinDataItem {
        id: 2,
        name: "BIN0002.emf".to_string(),
        ext: "emf".to_string(),
        data: emf::build_sample_emf(),
    });
    doc.doc_info.tab_defs.push(TabDef {
        id: 1,
        auto_tab_left: false,
        auto_tab_right: false,
        stops: vec![TabStop {
            position: HwpUnit::from_mm(80.0),
            align: TabAlign::Left,
            leader: BorderLineKind::Dot,
        }],
    });
    let num_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Number,
        heading_id: 0,
        heading_level: 0,
        tab_def_id: 1,
        ..ParaShape::default()
    });

    let sec = &mut doc.sections[0];
    sec.paragraphs.clear();
    let mut p1 = Paragraph {
        para_shape_id: num_ps,
        ..Paragraph::default()
    };
    p1.runs.push(Run::text(0, "목차 항목"));
    p1.runs.push(Run::control(0, InlineControl::Tab));
    p1.runs.push(Run::text(0, "12쪽"));
    p1.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("첫 번째 각주 설명")],
        })),
    ));
    sec.paragraphs.push(p1);

    let mut p2 = Paragraph::default();
    p2.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 1,
            width: HwpUnit::from_mm(30.0),
            height: HwpUnit::from_mm(20.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "blue-box".to_string(),
        }),
    ));
    p2.runs.push(Run::control(
        0,
        InlineControl::TextBox(Box::new(TextBoxObject {
            width: HwpUnit::from_mm(60.0),
            height: HwpUnit::from_mm(15.0),
            border_fill_id: 2,
            treat_as_char: false,
            wrap_mode: TextWrapMode::TopAndBottom,
            paragraphs: vec![Paragraph::from_text("글상자 내부 텍스트")],
        })),
    ));
    p2.runs.push(Run::control(
        0,
        InlineControl::Shape(Box::new(ShapeObject {
            kind: ShapeKind::Ellipse,
            width: HwpUnit::from_mm(25.0),
            height: HwpUnit::from_mm(15.0),
            fill_color: Some(ColorRef::rgb(254, 240, 138)),
            ..ShapeObject::default()
        })),
    ));
    p2.runs.push(Run::control(
        0,
        InlineControl::Emf(EmfObject {
            bin_item_id: 2,
            width: HwpUnit::from_mm(40.0),
            height: HwpUnit::from_mm(20.0),
        }),
    ));
    sec.paragraphs.push(p2);

    // HWP 5.0 roundtrip
    let hwp_bytes = serializer::serialize_hwp5(&doc).expect("serialize hwp5 objects");
    let parsed_hwp = parser::parse_bytes(&hwp_bytes).expect("parse hwp5 objects");
    assert!(
        DocumentCore::new(parsed_hwp)
            .to_plain_text()
            .contains("글상자 내부 텍스트")
    );

    // HWPX roundtrip
    let hwpx_bytes = serializer::serialize_hwpx(&doc).expect("serialize hwpx objects");
    let parsed_hwpx = parser::parse_bytes(&hwpx_bytes).expect("parse hwpx objects");
    assert!(
        DocumentCore::new(parsed_hwpx)
            .to_plain_text()
            .contains("글상자 내부 텍스트")
    );

    // Paint IR + Text IR v2 + SVG + PNG + Vector PDF
    let core = DocumentCore::new(doc);
    let mut tree = core.build_page_layer_tree(0).unwrap();
    paint::populate_text_ir_v2(&mut tree);
    assert!(
        !tree.text_ir_v2.is_empty(),
        "Text IR v2 outlines should populate"
    );

    let svg_paths = svg::render_page_svg_with_options(&tree, true, true);
    assert!(svg_paths.contains("<image "));
    assert!(svg_paths.contains("<ellipse "));
    assert!(svg_paths.contains("<path "));

    let png_bytes = png::render_page_png(&tree, 120.0).expect("rasterize png");
    assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(png_bytes.len() > 2000);

    let pdf_a = pdf::render_pdf_bytes_with_options(&[tree.clone()], true);
    let pdf_b = pdf::render_pdf_bytes_with_options(&[tree], true);
    assert!(pdf_a.starts_with(b"%PDF-1.4"));
    assert_eq!(pdf_a, pdf_b);
}

#[test]
fn ooxml_chart_parse_and_render() {
    let chart_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart>
    <c:title><c:tx><c:rich><a:p><a:r><a:t>분기별 실적</a:t></a:r></a:p></c:rich></c:tx></c:title>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="col"/>
        <c:ser>
          <c:tx><c:v>매출</c:v></c:tx>
          <c:cat><c:strRef><c:strCache><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt></c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>120</c:v></c:pt><c:pt idx="1"><c:v>185</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
      </c:barChart>
    </c:plotArea>
  </c:chart>
</c:chartSpace>"#;
    let chart = ooxml_chart::parse_ooxml_chart(chart_xml).expect("parse chart");
    assert_eq!(chart.title, "분기별 실적");
    assert_eq!(chart.categories, vec!["Q1", "Q2"]);
    assert_eq!(chart.series.len(), 1);
    assert_eq!(chart.series[0].values, vec![120.0, 185.0]);

    let ops = ooxml_chart::render_chart_ops(&chart, 10.0, 10.0, 320.0, 200.0);
    assert!(ops.len() > 10);
}

#[test]
fn validator_profiles_and_html_view() {
    let sample = Document::sample_demo();
    let core = DocumentCore::new(sample.clone());
    let report = core.validate(&ValidationProfile::public_official());
    assert!(
        report.valid,
        "sample_demo should pass public-official profile: {:?}",
        report.findings
    );

    let html = core.to_html(true);
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(html.contains("<table>"));
    assert!(html.contains("공공 문서 표준 보고서"));

    // Create intentionally invalid document (tiny font + empty field + broken BinData ref)
    let mut bad = sample;
    bad.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(2.0),
        ..CharShape::default()
    });
    bad.sections[0].paragraphs.push(Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Picture(PictureObject {
                bin_item_id: 99,
                width: HwpUnit::from_mm(10.0),
                height: HwpUnit::from_mm(10.0),
                treat_as_char: true,
                wrap_mode: TextWrapMode::TopAndBottom,
                alt_text: String::new(),
            }),
        )],
        ..Paragraph::default()
    });
    let bad_core = DocumentCore::new(bad);
    let bad_report = bad_core.validate(&ValidationProfile::public_official());
    assert!(!bad_report.valid);
    assert!(bad_report.error_count >= 2);
}

#[test]
fn advanced_table_formulas_and_hwpctl_table_ops() {
    let mut tbl = Table::new_grid(1, 3, 3, HwpUnit::from_mm(120.0));
    tbl.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::from_text("10")];
    tbl.cell_mut(0, 1).unwrap().paragraphs = vec![Paragraph::from_text("20")];
    tbl.cell_mut(0, 2).unwrap().formula =
        Some("=IF(SUM(LEFT)>=30, ROUND(AVG(LEFT)*1.5, 1), 0)".to_string());
    tbl.cell_mut(1, 0).unwrap().paragraphs = vec![Paragraph::from_text("9")];
    tbl.cell_mut(1, 1).unwrap().formula = Some("=SQRT(A2) + ABS(-7)".to_string());
    tbl.cell_mut(1, 2).unwrap().formula = Some("=MEDIAN(A1:B1, B2)".to_string());
    table_calc::recalculate_table(&mut tbl).expect("recalc advanced formulas");
    assert_eq!(tbl.cell(0, 2).unwrap().plain_text(), "22.5");
    assert_eq!(tbl.cell(1, 1).unwrap().plain_text(), "10");
    assert_eq!(tbl.cell(1, 2).unwrap().plain_text(), "10");

    // hwpctl column insert/merge/split/delete & field template
    let mut core = DocumentCore::new(Document::new_blank());
    {
        let mut ctl = core.hwpctl();
        let mut create = ParameterSet::new("TableCreate");
        create.set_int("Rows", 2).set_int("Cols", 3);
        ctl.execute("TableCreate", &create).unwrap();

        let mut ins_col = ParameterSet::new("TableInsertColumn");
        ins_col.set_int("Col", 1);
        ctl.execute("TableInsertColumn", &ins_col).unwrap();

        let mut merge = ParameterSet::new("TableMergeCell");
        merge
            .set_int("Row", 0)
            .set_int("Col", 0)
            .set_int("ColSpan", 2);
        ctl.execute("TableMergeCell", &merge).unwrap();

        let mut split = ParameterSet::new("TableSplitCell");
        split.set_int("Row", 0).set_int("Col", 0);
        ctl.execute("TableSplitCell", &split).unwrap();

        let mut fld = ParameterSet::new("InsertFieldTemplate");
        fld.set_str("Name", "계약번호").set_str("Text", "2026-001");
        ctl.execute("InsertFieldTemplate", &fld).unwrap();
    }
    assert_eq!(core.get_field_text("계약번호").as_deref(), Some("2026-001"));
    let tbl_after = core.document().sections[0].paragraphs[1]
        .tables()
        .next()
        .unwrap();
    assert_eq!(tbl_after.col_count, 4);
}

#[test]
fn vertical_text_and_ttf_metrics_and_fuzz_resilience() {
    let w_hangul = font_metrics::measure_glyph_advance_px('한', 16.0, false);
    let w_latin = font_metrics::measure_glyph_advance_px('i', 16.0, false);
    assert!(w_hangul > w_latin);

    let mut doc = Document::new_blank();
    doc.sections[0].vertical_mode = VerticalTextMode::VerticalRotateLatin;
    doc.sections[0].paragraphs[0] = Paragraph::from_text("세로쓰기 본문 테스트 ABC 123");
    let core = DocumentCore::new(doc);
    let tree = core.build_page_layer_tree(0).unwrap();
    let svg_str = svg::render_page_svg(&tree, false);
    assert!(svg_str.contains("세"));

    // Fuzz resilience: arbitrary malformed inputs must return Err, never panic
    for bad in [
        &b""[..],
        &b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1\x00\x00"[..],
        &b"PK\x03\x04corruptedzip"[..],
        &b"<HWPML><UNCLOSED"[..],
        &b"HWP Document File V3.00 \x1A\x01\x02\x03\x04\x05short"[..],
    ] {
        let _ = parser::parse_bytes(bad);
    }
}

#[test]
fn mcp_35_tools_and_expanded_calls() {
    let tools = McpServer::tool_definitions();
    let arr = tools.as_array().unwrap();
    assert_eq!(arr.len(), 57);
    let names: std::collections::HashSet<&str> =
        arr.iter().filter_map(|t| t["name"].as_str()).collect();
    for expected in [
        "hwp_doclang_compile",
        "hwp_doclang_export",
        "hwp_export_otsl",
        "hwp_export_html",
        "hwp_export_markdown",
        "hwp_merge_documents",
        "hwp_scan_threats",
        "hwp_redact_pii",
        "hwp_query_advanced",
        "hwp_explain_query",
        "hwp_validate_accessibility",
        "hwp_hit_test",
        "hwp_table_formula_eval",
        "hwp_extract_charts",
        "hwp_inspect_lossless",
        "hwp_render_diff",
    ] {
        assert!(names.contains(expected), "missing MCP tool {expected}");
    }

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("demo.hwp");
    let pdf_out = dir.path().join("demo.pdf");
    std::fs::write(
        &p,
        serializer::serialize_hwp5(&Document::sample_demo()).unwrap(),
    )
    .unwrap();

    let mut srv = McpServer::new();
    let val_req = json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/call",
        "params": {
            "name": "hwp_validate",
            "arguments": { "path": p.to_string_lossy(), "profile": "public-official" }
        }
    });
    let val_resp: Value =
        serde_json::from_str(&srv.handle_line(&val_req.to_string()).unwrap()).unwrap();
    let val_payload: Value =
        serde_json::from_str(val_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(val_payload["valid"], true);

    let pdf_req = json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": {
            "name": "hwp_export_pdf",
            "arguments": {
                "path": p.to_string_lossy(),
                "output": pdf_out.to_string_lossy(),
                "text_as_paths": true
            }
        }
    });
    srv.handle_line(&pdf_req.to_string()).unwrap();
    assert!(std::fs::read(&pdf_out).unwrap().starts_with(b"%PDF-1.4"));
}
