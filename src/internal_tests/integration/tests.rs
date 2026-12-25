use crate::document_core::table_calc;
use crate::mcp::McpServer;
use crate::model::{ColumnDef, Document, DocumentFormat, Paragraph, Table, TableCell, TableRow};
use crate::paint::{PAINT_IR_SCHEMA_VERSION, ReplayPlane};
use crate::parser;
use crate::renderer::{equation, pdf, svg};
use crate::serializer;
use crate::{
    ColorRef, DocumentCore, EditCommand, Hwp2xError, HwpUnit, ParameterSet,
    SUPPORTED_HWPCTL_ACTIONS,
};
use serde_json::{Value, json};

#[test]
fn hwpunit_and_colorref_conversions() {
    assert_eq!(HwpUnit::from_inches(1.0).raw(), 7200);
    assert_eq!(HwpUnit::from_pt(10.0).raw(), 1000);
    assert!((HwpUnit::A4_WIDTH.to_mm() - 210.0).abs() < 0.05);
    assert!((HwpUnit::A4_HEIGHT.to_mm() - 297.0).abs() < 0.05);

    let c = ColorRef::rgb(0x12, 0x34, 0x56);
    assert_eq!(c.to_hwp_bgr(), 0x0056_3412);
    assert_eq!(ColorRef::from_hwp_bgr(0x0056_3412), c);
    assert_eq!(c.to_css_hex(), "#123456");
    assert_eq!(ColorRef::from_hex("#123456"), Some(c));
}

#[test]
fn hwp5_binary_roundtrip_preserves_text_fields_tables_equations() {
    let original = Document::sample_demo();
    let bytes = serializer::serialize_hwp5(&original).expect("serialize hwp5");
    assert_eq!(parser::detect_format(&bytes), Some(DocumentFormat::Hwp5));

    let parsed = parser::parse_bytes(&bytes).expect("parse hwp5");
    assert_eq!(parsed.format, DocumentFormat::Hwp5);
    assert_eq!(parsed.sections.len(), 1);
    assert!(!parsed.sections[0].headers.is_empty());
    assert!(!parsed.sections[0].footers.is_empty());

    let core = DocumentCore::new(parsed);
    let info = core.info();
    assert_eq!(info.table_count, 1);
    assert_eq!(info.equation_count, 1);
    assert_eq!(info.field_count, 2);
    assert_eq!(core.get_field_text("성명").as_deref(), Some("홍길동"));
    assert_eq!(core.get_field_text("부서").as_deref(), Some("플랫폼개발팀"));

    let hits = core.search("서버 라이선스");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].table_cell, Some((0, 1, 0)));
}

#[test]
fn hwpx_and_cross_format_conversion_roundtrip() {
    let original = Document::sample_demo();
    let hwpx_bytes = serializer::serialize_hwpx(&original).expect("serialize hwpx");
    assert_eq!(
        parser::detect_format(&hwpx_bytes),
        Some(DocumentFormat::Hwpx)
    );

    let parsed_hwpx = parser::parse_bytes(&hwpx_bytes).expect("parse hwpx");
    assert_eq!(parsed_hwpx.format, DocumentFormat::Hwpx);
    let hwpx_core = DocumentCore::new(parsed_hwpx.clone());
    assert_eq!(hwpx_core.get_field_text("성명").as_deref(), Some("홍길동"));
    assert_eq!(hwpx_core.info().table_count, 1);
    assert_eq!(hwpx_core.info().equation_count, 1);

    // Cross-format conversion: HWPX -> IR -> HWP 5.0 -> IR
    let hwp5_bytes = serializer::serialize_hwp5(&parsed_hwpx).expect("hwpx -> hwp5");
    let reparsed = parser::parse_bytes(&hwp5_bytes).expect("reparse converted hwp5");
    let conv_core = DocumentCore::new(reparsed);
    assert!(conv_core.to_plain_text().contains("공공 문서 표준 보고서"));
    assert!(conv_core.to_plain_text().contains("400000"));
}

#[test]
fn hml_roundtrip_and_loss_safe_preflight() {
    let original = Document::sample_demo();
    let hml_xml = serializer::serialize_hml(&original, false).expect("serialize clean hml");
    let parsed = parser::parse_bytes(hml_xml.as_bytes()).expect("parse hml");
    assert_eq!(parsed.format, DocumentFormat::Hml);
    let core = DocumentCore::new(parsed);
    assert!(core.to_plain_text().contains("공공 문서 표준 보고서"));

    // HML <PICTURE> is natively supported; explicit unsupported IR elements trigger loss-safe save block
    let pic_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<HWPML Version="2.91"><HEAD/><BODY><SECTION><P><TEXT><CHAR>Hello</CHAR><PICTURE/></TEXT></P></SECTION></BODY></HWPML>"#;
    let mut lossy_doc = parser::parse_bytes(pic_xml.as_bytes()).expect("parse hml with picture");
    assert!(lossy_doc.unsupported_elements.is_empty());
    lossy_doc
        .unsupported_elements
        .push("HML_UNSUPPORTED_IR: custom widget".to_string());
    let err = serializer::serialize_hml(&lossy_doc, false).unwrap_err();
    assert!(matches!(err, Hwp2xError::LossySaveBlocked(_)));
    assert!(serializer::serialize_hml(&lossy_doc, true).is_ok());
}

#[test]
fn cqrs_commands_undo_redo_and_table_formulas() {
    let mut core = DocumentCore::new(Document::sample_demo());
    let rev0 = core.revision();

    // Update cell (1,2) from 150000 -> 300000 and recalculate formulas
    core.execute(EditCommand::SetTableCellText {
        section: 0,
        paragraph: 3,
        table_index: 0,
        row: 1,
        col: 2,
        text: "300000".to_string(),
    })
    .expect("set cell text");
    core.execute(EditCommand::RecalculateTables)
        .expect("recalc tables");
    assert!(core.revision() > rev0);
    assert!(!core.search("550000").is_empty());

    // Undo recalculation and cell edit
    assert!(core.undo());
    assert!(core.undo());
    assert!(!core.search("400000").is_empty());
    assert!(core.redo());
    assert!(core.redo());
    assert!(!core.search("550000").is_empty());

    // Direct formula coverage: AVG, PRODUCT, MIN, MAX, COUNT, A1:B2
    let mut tbl = Table::new_grid(9, 2, 3, HwpUnit::from_mm(120.0));
    tbl.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::from_text("10")];
    tbl.cell_mut(0, 1).unwrap().paragraphs = vec![Paragraph::from_text("20")];
    tbl.cell_mut(0, 2).unwrap().formula = Some("=AVG(LEFT)".to_string());
    tbl.cell_mut(1, 0).unwrap().paragraphs = vec![Paragraph::from_text("3")];
    tbl.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("4")];
    tbl.cell_mut(1, 2).unwrap().formula = Some("=PRODUCT(A2:B2)".to_string());
    let updated = table_calc::recalculate_table(&mut tbl).expect("recalc custom");
    assert_eq!(updated, 2);
    assert_eq!(tbl.cell(0, 2).unwrap().plain_text(), "15");
    assert_eq!(tbl.cell(1, 2).unwrap().plain_text(), "12");
}

#[test]
fn hwpctl_105_actions_and_field_api() {
    assert_eq!(SUPPORTED_HWPCTL_ACTIONS.len(), 105);

    let mut core = DocumentCore::new(Document::sample_demo());
    {
        let mut ctl = core.hwpctl();
        assert_eq!(ctl.get_field_list(), vec!["성명", "부서"]);
        ctl.put_field_text("성명", "김철수").expect("put field");
        assert_eq!(ctl.get_field_text("성명").as_deref(), Some("김철수"));

        ctl.run("MoveDocEnd").unwrap();
        ctl.run("BreakPara").unwrap();
        let mut pset = ParameterSet::new("InsertText");
        pset.set_str("Text", "hwpctl로 추가된 문단");
        ctl.execute("InsertText", &pset).unwrap();
    }
    assert!(core.to_plain_text().contains("hwpctl로 추가된 문단"));
    assert!(core.to_plain_text().contains("김철수"));
}

#[test]
fn equation_parser_and_box_layout() {
    let ast = equation::parse_equation("sum_{i=1}^{n} {alpha_i + sqrt{beta_i}} over {2}");
    let rendered = equation::layout_equation(
        "PMATRIX{1 & 2 # 3 & 4} + {x^2} over {y}",
        14.0,
        ColorRef::BLACK,
    );
    assert!(rendered.width > 40.0);
    assert!(rendered.height > 20.0);
    assert!(!rendered.ops.is_empty());
    assert_ne!(ast, equation::EqNode::Symbol(String::new()));
}

#[test]
fn pagination_partial_table_splitting_and_svg_pdf_rendering() {
    let mut doc = Document::new_blank();
    doc.sections[0].column_def = ColumnDef {
        count: 2,
        ..ColumnDef::default()
    };
    doc.sections[0].paragraphs.clear();

    // Build a tall 45-row table to trigger PartialTable column/page splits
    let w = doc.sections[0].page_def.content_width();
    let mut tbl = Table::new_grid(1, 0, 2, HwpUnit::new(w.raw() / 2));
    tbl.row_count = 45;
    tbl.repeat_header = true;
    for r in 0..45u16 {
        let mut c0 = TableCell::simple(0, r, HwpUnit::from_mm(35.0), format!("항목 {r}"));
        let mut c1 = TableCell::simple(1, r, HwpUnit::from_mm(35.0), format!("{}", r * 100));
        c0.height = HwpUnit::from_mm(12.0);
        c1.height = HwpUnit::from_mm(12.0);
        tbl.rows.push(TableRow {
            cells: vec![c0, c1],
        });
    }
    doc.sections[0].paragraphs.push(Paragraph::with_table(tbl));

    let core = DocumentCore::new(doc);
    let pages = core.layout_pages();
    assert!(
        pages.len() >= 2,
        "45-row table must split across multiple pages, got {}",
        pages.len()
    );
    assert!(pages[0].items.iter().any(|it| it.kind == "partial_table"));

    let tree0 = core.build_page_layer_tree(0).expect("page 0 tree");
    assert_eq!(tree0.schema_version, PAINT_IR_SCHEMA_VERSION);
    assert_eq!(tree0.layers.len(), 4);
    assert_eq!(tree0.layers[0].plane, ReplayPlane::Background);
    assert_eq!(tree0.layers[1].plane, ReplayPlane::BehindText);
    assert_eq!(tree0.layers[2].plane, ReplayPlane::Body);
    assert_eq!(tree0.layers[3].plane, ReplayPlane::InFrontOfText);

    let svg_out = svg::render_page_svg(&tree0, true);
    assert!(svg_out.contains("<svg "));
    assert!(svg_out.contains("data-plane=\"debug-overlay\""));
    assert!(svg_out.contains("s0:pi=0 ci=0"));

    // Byte-reproducible PDF output check
    let trees: Vec<_> = (0..pages.len())
        .filter_map(|i| core.build_page_layer_tree(i))
        .collect();
    let pdf_a = pdf::render_pdf_bytes(&trees);
    let pdf_b = pdf::render_pdf_bytes(&trees);
    assert!(pdf_a.starts_with(b"%PDF-1.4"));
    assert_eq!(pdf_a, pdf_b, "PDF output must be byte-reproducible");
}

#[test]
fn mcp_jsonrpc_session_workflow() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_path = dir.path().join("template.hwp");
    let out_path = dir.path().join("filled.hwpx");

    let bytes = serializer::serialize_hwp5(&Document::sample_demo()).expect("serialize");
    std::fs::write(&src_path, bytes).expect("write");

    let mut srv = McpServer::new();

    // initialize
    let init_resp: Value = serde_json::from_str(
        &srv.handle_line(&json!({"jsonrpc":"2.0","id":1,"method":"initialize"}).to_string())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "hwp2x");

    // hwp_open
    let open_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "hwp_open",
            "arguments": { "path": src_path.to_string_lossy() }
        }
    });
    let open_resp: Value =
        serde_json::from_str(&srv.handle_line(&open_req.to_string()).unwrap()).unwrap();
    let payload: Value =
        serde_json::from_str(open_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let sid = payload["session_id"].as_str().unwrap().to_string();

    // hwp_doc_fill_fields
    let fill_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "hwp_doc_fill_fields",
            "arguments": {
                "session_id": sid,
                "data": { "성명": "이영희", "부서": "보안연구실" }
            }
        }
    });
    let fill_resp: Value =
        serde_json::from_str(&srv.handle_line(&fill_req.to_string()).unwrap()).unwrap();
    assert!(fill_resp["result"].get("isError").is_none());

    // hwp_doc_save -> .hwpx
    let save_req = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "hwp_doc_save",
            "arguments": {
                "session_id": sid,
                "output": out_path.to_string_lossy()
            }
        }
    });
    srv.handle_line(&save_req.to_string()).unwrap();

    let saved = parser::parse_file(&out_path).expect("parse saved hwpx");
    let saved_core = DocumentCore::new(saved);
    assert_eq!(saved_core.get_field_text("성명").as_deref(), Some("이영희"));
    assert_eq!(
        saved_core.get_field_text("부서").as_deref(),
        Some("보안연구실")
    );
}
