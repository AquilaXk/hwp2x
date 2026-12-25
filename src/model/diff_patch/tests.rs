//! Comprehensive unit & integration test suite for `model::diff_patch`.

use super::*;
use crate::model::Document;
use crate::model::docinfo::{
    Alignment, BinDataItem, BorderFill, CharShape, FontFace, ParaShape, StyleDef,
};
use crate::model::paragraph::{EquationObject, InlineControl, Paragraph, PictureObject, Run};
use crate::model::section::{ApplyPageTarget, HeaderFooter, Section};
use crate::model::table::{Table, TableCell, TableRow, TextWrapMode, VerticalAlign};
use crate::units::{ColorRef, HwpUnit};

fn make_doc_with_paragraphs(texts: &[&str]) -> Document {
    let mut doc = Document::new_blank();
    doc.summary.title = "Base Report".to_string();
    doc.summary.author = "Alice".to_string();
    doc.sections[0].paragraphs = texts.iter().map(|t| Paragraph::from_text(*t)).collect();
    doc
}

// ── Test 1: Exact apply(A, diff(A, B)) == B round-trip ──────────────────────

#[test]
fn test_01_apply_diff_exact_roundtrip_paragraphs_and_metadata() {
    let doc_a = make_doc_with_paragraphs(&[
        "First paragraph of the specification.",
        "Second paragraph remains unchanged.",
        "Third paragraph will be deleted.",
        "Fourth paragraph is at the end.",
    ]);

    let mut doc_b = doc_a.clone();
    doc_b.summary.title = "Updated Specification v2".to_string();
    doc_b.summary.keywords = "hwp, diff, patch".to_string();
    doc_b.sections[0].paragraphs[0] =
        Paragraph::from_text("First paragraph of the revised specification.");
    doc_b.sections[0].paragraphs.remove(2);
    doc_b.sections[0]
        .paragraphs
        .push(Paragraph::from_text("Fifth newly appended paragraph."));

    let patch = diff_documents(&doc_a, &doc_b);
    assert!(!patch.is_empty());
    assert!(patch.stats.metadata_fields_changed >= 2);
    assert_eq!(patch.stats.paragraphs_deleted, 1);
    assert_eq!(patch.stats.paragraphs_inserted, 1);

    let mut patched = doc_a.clone();
    let report = apply_patch(&mut patched, &patch).expect("apply_patch should succeed");
    assert!(report.pre_image_verified);
    assert!(report.post_image_verified);
    assert_eq!(report.resulting_hash, document_revision_hash(&doc_b));
    assert!(documents_structurally_equal(&patched, &doc_b));
}

// ── Test 2: Exact apply(B, invert(diff(A, B))) == A reversibility ───────────

#[test]
fn test_02_invert_patch_exact_reversibility() {
    let doc_a = make_doc_with_paragraphs(&[
        "Alpha section intro",
        "Beta body content",
        "Gamma closing remark",
    ]);

    let mut doc_b = doc_a.clone();
    doc_b.summary.author = "Bob".to_string();
    doc_b.sections[0]
        .paragraphs
        .insert(0, Paragraph::from_text("Executive Summary"));
    doc_b.sections[0].paragraphs[2] = Paragraph::from_text("Beta body content — revised!");
    doc_b.sections[0].paragraphs.pop();

    let forward = diff_documents(&doc_a, &doc_b);
    let inverse = invert_patch(&forward);
    assert_eq!(inverse.base_hash, forward.target_hash);
    assert_eq!(inverse.target_hash, forward.base_hash);

    let mut restored = doc_b.clone();
    let report = apply_patch(&mut restored, &inverse).expect("inverse patch should succeed");
    assert!(report.pre_image_verified);
    assert!(report.post_image_verified);
    assert!(documents_structurally_equal(&restored, &doc_a));
}

// ── Test 3: Paragraph Move Detection (Move vs Delete+Insert) ────────────────

#[test]
fn test_03_paragraph_move_detection_vs_delete_insert() {
    let doc_a = make_doc_with_paragraphs(&[
        "Clause 1: Scope and Definitions",
        "Clause 2: Licensing Terms",
        "Clause 3: Warranty Disclaimer",
        "Clause 4: Governing Law",
    ]);

    // Move paragraph 0 ("Clause 1...") to the end (index 3)
    let mut doc_b = doc_a.clone();
    let moved = doc_b.sections[0].paragraphs.remove(0);
    doc_b.sections[0].paragraphs.push(moved);

    let patch = diff_documents(&doc_a, &doc_b);
    assert!(
        patch
            .ops
            .iter()
            .any(|op| matches!(op, PatchOp::MoveParagraph { .. })),
        "expected MoveParagraph op, got: {:?}",
        patch.ops
    );
    assert_eq!(patch.stats.paragraphs_moved, 1);
    assert_eq!(patch.stats.paragraphs_deleted, 0);
    assert_eq!(patch.stats.paragraphs_inserted, 0);

    let mut applied = doc_a.clone();
    apply_patch(&mut applied, &patch).expect("move patch apply");
    assert!(documents_structurally_equal(&applied, &doc_b));

    let inv = invert_patch(&patch);
    apply_patch(&mut applied, &inv).expect("move patch invert");
    assert!(documents_structurally_equal(&applied, &doc_a));
}

// ── Test 4: Granular Run-Level Text & Formatting Diff ───────────────────────

#[test]
fn test_04_granular_run_text_and_style_delta() {
    let mut doc_a = Document::new_blank();
    let bold_cs = doc_a.doc_info.push_char_shape(CharShape {
        bold: true,
        ..CharShape::default()
    });
    let mut para = Paragraph::default();
    para.runs
        .push(Run::text(0, "안녕하세요 순수 Rust 엔진 테스트입니다."));
    para.runs.push(Run::text(0, " Highlighted phrase"));
    doc_a.sections[0].paragraphs = vec![para];

    let mut doc_b = doc_a.clone();
    doc_b.sections[0].paragraphs[0].runs[0].text =
        "안녕하세요 순수 Rust Diff 엔진 테스트입니다.".to_string();
    doc_b.sections[0].paragraphs[0].runs[1].char_shape_id = bold_cs;

    let patch = diff_documents(&doc_a, &doc_b);
    assert!(
        patch
            .ops
            .iter()
            .any(|op| matches!(op, PatchOp::EditRunText { .. })),
        "expected EditRunText op"
    );
    assert!(
        patch.ops.iter().any(|op| matches!(
            op,
            PatchOp::SetRunCharShape {
                old_char_shape_id: 0,
                new_char_shape_id,
                ..
            } if *new_char_shape_id == bold_cs
        )),
        "expected SetRunCharShape op"
    );
    assert_eq!(patch.stats.paragraphs_replaced, 0);

    let mut applied = doc_a.clone();
    apply_patch(&mut applied, &patch).expect("apply run delta");
    assert!(documents_structurally_equal(&applied, &doc_b));

    let inv = invert_patch(&patch);
    apply_patch(&mut applied, &inv).expect("invert run delta");
    assert!(documents_structurally_equal(&applied, &doc_a));
}

// ── Test 5: Table Row / Col / Cell / Merge Structural Diff & Invert ─────────

#[test]
fn test_05_table_row_col_cell_and_merge_span_roundtrip() {
    let mut doc_a = Document::new_blank();
    let content_w = doc_a.sections[0].page_def.content_width();
    let mut tbl = Table::new_grid(1, 3, 2, content_w);
    tbl.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::from_text("Item")];
    tbl.cell_mut(0, 1).unwrap().paragraphs = vec![Paragraph::from_text("Price")];
    tbl.cell_mut(1, 0).unwrap().paragraphs = vec![Paragraph::from_text("Widget A")];
    tbl.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("100")];
    tbl.cell_mut(2, 0).unwrap().paragraphs = vec![Paragraph::from_text("Widget B")];
    tbl.cell_mut(2, 1).unwrap().paragraphs = vec![Paragraph::from_text("200")];
    doc_a.sections[0].paragraphs = vec![Paragraph::with_table(tbl)];

    // Variant 1: insert a column on a regular grid
    let mut doc_col = doc_a.clone();
    if let Some(t) = doc_col.sections[0].paragraphs[0].tables_mut().next() {
        for (r_idx, row) in t.rows.iter_mut().enumerate() {
            row.cells.push(TableCell::simple(
                2,
                r_idx as u16,
                HwpUnit::from_mm(30.0),
                format!("Note {r_idx}"),
            ));
        }
        t.col_count = 3;
    }
    let col_patch = diff_documents(&doc_a, &doc_col);
    assert_eq!(col_patch.stats.table_cols_inserted, 1);
    let mut check_col = doc_a.clone();
    apply_patch(&mut check_col, &col_patch).expect("apply col insert");
    assert!(documents_structurally_equal(&check_col, &doc_col));
    apply_patch(&mut check_col, &invert_patch(&col_patch)).expect("invert col insert");
    assert!(documents_structurally_equal(&check_col, &doc_a));

    // Variant 2: append a row, edit cell text & formula, and set span merge
    let mut doc_b = doc_a.clone();
    if let Some(t) = doc_b.sections[0].paragraphs[0].tables_mut().next() {
        t.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("150")];
        t.cell_mut(2, 1).unwrap().formula = Some("=SUM(ABOVE)".to_string());
        t.cell_mut(0, 0).unwrap().col_span = 2;
        let new_row = TableRow {
            cells: vec![
                TableCell::simple(0, 3, HwpUnit::from_mm(40.0), "Total"),
                TableCell::simple(1, 3, HwpUnit::from_mm(40.0), "350"),
            ],
        };
        t.rows.push(new_row);
        t.row_count = 4;
    }

    let patch = diff_documents(&doc_a, &doc_b);
    assert!(patch.stats.table_rows_inserted >= 1);
    assert!(patch.stats.table_cells_modified >= 1);
    assert!(patch.stats.table_merges_changed >= 1);

    let mut applied = doc_a.clone();
    apply_patch(&mut applied, &patch).expect("apply table ops");
    assert!(documents_structurally_equal(&applied, &doc_b));

    let inv = invert_patch(&patch);
    apply_patch(&mut applied, &inv).expect("invert table ops");
    assert!(documents_structurally_equal(&applied, &doc_a));
}

// ── Test 6: DocInfo Stylesheet Upsert & Granular Field Deltas ───────────────

#[test]
fn test_06_docinfo_stylesheet_upsert_and_granular_field_delta() {
    let doc_a = Document::new_blank();
    let mut doc_b = doc_a.clone();

    // Mutate existing CharShape[0] and ParaShape[0] in-place + push new ones
    doc_b.doc_info.char_shapes[0].bold = true;
    doc_b.doc_info.char_shapes[0].text_color = ColorRef::rgb(12, 34, 56);
    doc_b.doc_info.push_char_shape(CharShape {
        italic: true,
        base_size: HwpUnit::from_pt(14.0),
        ..CharShape::default()
    });
    doc_b.doc_info.para_shapes[0].alignment = Alignment::Center;
    doc_b.doc_info.push_para_shape(ParaShape {
        space_after: HwpUnit::from_pt(8.0),
        ..ParaShape::default()
    });
    doc_b
        .doc_info
        .border_fills
        .push(BorderFill::solid_box(3, Some(ColorRef::rgb(255, 240, 200))));
    doc_b.doc_info.fonts.push(FontFace::new(2, "Noto Sans KR"));
    doc_b.doc_info.styles.push(StyleDef {
        id: 1,
        name: "제목 1".to_string(),
        english_name: "Heading 1".to_string(),
        para_shape_id: 1,
        char_shape_id: 1,
    });
    doc_b.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "logo.png".to_string(),
        ext: "png".to_string(),
        data: vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4],
    });

    let patch = diff_documents(&doc_a, &doc_b);
    assert!(
        patch
            .ops
            .iter()
            .any(|op| matches!(op, PatchOp::PatchCharShapeFields { index: 0, .. }))
    );
    assert!(
        patch
            .ops
            .iter()
            .any(|op| matches!(op, PatchOp::PatchParaShapeFields { index: 0, .. }))
    );
    assert!(patch.stats.bin_data_upserted >= 1);

    let mut applied = doc_a.clone();
    apply_patch(&mut applied, &patch).expect("apply docinfo ops");
    assert!(documents_structurally_equal(&applied, &doc_b));

    apply_patch(&mut applied, &invert_patch(&patch)).expect("invert docinfo ops");
    assert!(documents_structurally_equal(&applied, &doc_a));
}

// ── Test 7: Section Page-Setup, Headers/Footers & Multi-Section ─────────────

#[test]
fn test_07_section_page_setup_headers_footers_and_multi_section() {
    let doc_a = make_doc_with_paragraphs(&["Section 0 content"]);
    let mut doc_b = doc_a.clone();

    doc_b.sections[0].page_def.landscape = true;
    doc_b.sections[0].page_def.margins.left = HwpUnit::from_mm(20.0);
    doc_b.sections[0].column_def.count = 2;
    doc_b.sections[0].headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("Confidential Header")],
    });
    let mut sec1 = Section::new(1);
    sec1.paragraphs
        .push(Paragraph::from_text("Appendix in Section 1"));
    doc_b.sections.push(sec1);

    let patch = diff_documents(&doc_a, &doc_b);
    assert_eq!(patch.stats.page_setups_changed, 1);
    assert_eq!(patch.stats.headers_footers_changed, 1);
    assert_eq!(patch.stats.sections_added, 1);

    let mut applied = doc_a.clone();
    apply_patch(&mut applied, &patch).expect("apply section ops");
    assert!(documents_structurally_equal(&applied, &doc_b));

    apply_patch(&mut applied, &invert_patch(&patch)).expect("invert section ops");
    assert!(documents_structurally_equal(&applied, &doc_a));
}

// ── Test 8: Patience + Myers Sequence Differ & Unicode Tokenization ─────────

#[test]
fn test_08_patience_myers_unique_anchors_lis_and_unicode_tokenization() {
    let old = ["A", "x", "B", "y", "C", "x", "D"];
    let new = ["A", "x", "C", "z", "B", "x", "D"];
    let anchors = patience_unique_anchors(&old, &new);
    // Unique common items: A(0->0), B(2->4), C(4->2), D(6->6); LIS length is 3 (A, B|C, D)
    assert_eq!(anchors.len(), 3);
    assert_eq!(anchors[0], (0, 0));
    assert_eq!(anchors[2], (6, 6));

    // Myers exact reconstruction check
    let raw = myers_diff(&old, &new, 256);
    let mut reconstructed = Vec::new();
    for op in &raw {
        match *op {
            RawEditOp::Keep { old_idx, .. } => reconstructed.push(old[old_idx]),
            RawEditOp::Insert { new_idx } => reconstructed.push(new[new_idx]),
            RawEditOp::Delete { .. } => {}
        }
    }
    assert_eq!(reconstructed, new);

    // Unicode grapheme clustering: CRLF, combining mark, Hangul Jamo, ZWJ emoji
    let sample = "e\u{0301}\r\n\u{1112}\u{1161}\u{11AB}👨‍👩‍👧";
    let graphemes = segment_graphemes(sample);
    assert_eq!(graphemes.len(), 4);
    assert_eq!(graphemes[0].text, "e\u{0301}");
    assert_eq!(graphemes[1].text, "\r\n");
    assert_eq!(graphemes[2].text, "\u{1112}\u{1161}\u{11AB}");
    assert_eq!(graphemes[3].text, "👨‍👩‍👧");

    // Sequential TextSpanEdit round-trip & inverse
    let cfg = SequenceDiffConfig::default();
    let s1 = "The quick brown fox jumps over the lazy dog.";
    let s2 = "The very quick red fox leaped over the lazy cat.";
    let edits = diff_text_spans(s1, s2, &cfg);
    assert!(!edits.is_empty());
    let mut cur = s1.to_string();
    assert!(patience_myers::apply_text_span_edits(&mut cur, &edits));
    assert_eq!(cur, s2);
    let inv_edits = patience_myers::invert_text_span_edits(&edits);
    assert!(patience_myers::apply_text_span_edits(&mut cur, &inv_edits));
    assert_eq!(cur, s1);
}

// ── Test 9: 3-Way Merge Disjoint Paragraphs & Insertions ────────────────────

#[test]
fn test_09_three_way_merge_disjoint_paragraphs_and_insertions() {
    let base = make_doc_with_paragraphs(&[
        "Paragraph 1 original",
        "Paragraph 2 unchanged",
        "Paragraph 3 original",
    ]);

    let mut ours = base.clone();
    ours.summary.title = "Title by Ours".to_string();
    ours.sections[0].paragraphs[0] = Paragraph::from_text("Paragraph 1 edited by Ours");
    ours.sections[0]
        .paragraphs
        .insert(0, Paragraph::from_text("Prologue inserted by Ours"));

    let mut theirs = base.clone();
    theirs.summary.author = "Charlie".to_string();
    theirs.sections[0].paragraphs[2] = Paragraph::from_text("Paragraph 3 edited by Theirs");
    theirs.sections[0]
        .paragraphs
        .push(Paragraph::from_text("Epilogue appended by Theirs"));

    let outcome = merge_documents(&base, &ours, &theirs);
    assert!(
        outcome.is_clean(),
        "expected zero conflicts, got: {:?}",
        outcome.conflicts
    );
    assert_eq!(outcome.document.summary.title, "Title by Ours");
    assert_eq!(outcome.document.summary.author, "Charlie");

    let texts: Vec<String> = outcome.document.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect();
    assert_eq!(
        texts,
        vec![
            "Prologue inserted by Ours",
            "Paragraph 1 edited by Ours",
            "Paragraph 2 unchanged",
            "Paragraph 3 edited by Theirs",
            "Epilogue appended by Theirs",
        ]
    );
}

// ── Test 10: 3-Way Field-Level Formatting Merge (Bold + Color!) ─────────────

#[test]
fn test_10_three_way_merge_independent_formatting_fields_bold_and_color() {
    let base = make_doc_with_paragraphs(&["Shared formatted heading"]);

    // Case A: ours pushes a bold CharShape, theirs pushes a red text_color CharShape
    let mut ours = base.clone();
    let ours_cs = ours.doc_info.push_char_shape(CharShape {
        bold: true,
        ..CharShape::default()
    });
    ours.sections[0].paragraphs[0].runs[0].char_shape_id = ours_cs;

    let mut theirs = base.clone();
    let red = ColorRef::rgb(210, 24, 24);
    let theirs_cs = theirs.doc_info.push_char_shape(CharShape {
        text_color: red,
        ..CharShape::default()
    });
    theirs.sections[0].paragraphs[0].runs[0].char_shape_id = theirs_cs;

    // Also test independent ParaShape fields: ours sets Center alignment, theirs sets space_after
    let ours_ps = ours.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Center,
        ..ParaShape::default()
    });
    ours.sections[0].paragraphs[0].para_shape_id = ours_ps;

    let theirs_ps = theirs.doc_info.push_para_shape(ParaShape {
        space_after: HwpUnit::from_pt(12.0),
        ..ParaShape::default()
    });
    theirs.sections[0].paragraphs[0].para_shape_id = theirs_ps;

    let outcome = merge_documents(&base, &ours, &theirs);
    assert!(
        outcome.is_clean(),
        "expected clean field-level merge, got conflicts: {:?}",
        outcome.conflicts
    );

    let merged_para = &outcome.document.sections[0].paragraphs[0];
    let resolved_cs = outcome
        .document
        .doc_info
        .char_shape(merged_para.runs[0].char_shape_id);
    assert!(resolved_cs.bold, "ours bold flag must be preserved");
    assert_eq!(
        resolved_cs.text_color, red,
        "theirs color must be preserved"
    );

    let resolved_ps = outcome
        .document
        .doc_info
        .para_shape(merged_para.para_shape_id);
    assert_eq!(resolved_ps.alignment, Alignment::Center);
    assert_eq!(resolved_ps.space_after, HwpUnit::from_pt(12.0));

    // Case B: in-place mutation of CharShape[0]
    let mut ours_ip = base.clone();
    ours_ip.doc_info.char_shapes[0].bold = true;
    let mut theirs_ip = base.clone();
    theirs_ip.doc_info.char_shapes[0].text_color = red;

    let outcome_ip = merge_documents(&base, &ours_ip, &theirs_ip);
    assert!(outcome_ip.is_clean());
    let cs_ip = outcome_ip
        .document
        .doc_info
        .char_shape(outcome_ip.document.sections[0].paragraphs[0].runs[0].char_shape_id);
    assert!(cs_ip.bold);
    assert_eq!(cs_ip.text_color, red);
}

// ── Test 11: 3-Way Merge Same Paragraph (Different Runs + Token Diff3) ──────

#[test]
fn test_11_three_way_merge_same_paragraph_different_runs_and_token_diff3() {
    let mut base = Document::new_blank();
    let mut p = Paragraph::default();
    p.runs.push(Run::text(0, "Prefix: "));
    p.runs.push(Run::text(0, "alpha beta gamma delta epsilon"));
    p.runs.push(Run::text(0, " [suffix]"));
    base.sections[0].paragraphs = vec![p];

    let mut ours = base.clone();
    ours.sections[0].paragraphs[0].runs[0].text = "Lead: ".to_string();
    ours.sections[0].paragraphs[0].runs[1].text = "ALPHA beta gamma delta epsilon".to_string();

    let mut theirs = base.clone();
    theirs.sections[0].paragraphs[0].runs[1].text = "alpha beta gamma delta EPSILON".to_string();
    theirs.sections[0].paragraphs[0].runs[2].text = " [done]".to_string();

    let outcome = merge_documents(&base, &ours, &theirs);
    assert!(
        outcome.is_clean(),
        "disjoint run & token edits should merge cleanly: {:?}",
        outcome.conflicts
    );
    assert_eq!(
        outcome.document.sections[0].paragraphs[0].plain_text(),
        "Lead: ALPHA beta gamma delta EPSILON [done]"
    );
}

// ── Test 12: 3-Way Merge Table Different Cells & Same-Cell Independent Props ─

#[test]
fn test_12_three_way_merge_table_different_cells_and_same_cell_independent_props() {
    let mut base = Document::new_blank();
    let w = base.sections[0].page_def.content_width();
    let mut tbl = Table::new_grid(1, 3, 3, w);
    tbl.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("10")];
    tbl.cell_mut(1, 2).unwrap().paragraphs = vec![Paragraph::from_text("100")];
    tbl.cell_mut(2, 2).unwrap().paragraphs = vec![Paragraph::from_text("200")];
    base.sections[0].paragraphs = vec![Paragraph::with_table(tbl)];

    // Ours edits cell (1,1) text and cell (1,2) text
    let mut ours = base.clone();
    if let Some(t) = ours.sections[0].paragraphs[0].tables_mut().next() {
        t.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("15")];
        t.cell_mut(1, 2).unwrap().paragraphs = vec![Paragraph::from_text("150")];
    }

    // Theirs edits cell (2,2) text and cell (1,2) vertical_align + formula (disjoint from text!)
    let mut theirs = base.clone();
    if let Some(t) = theirs.sections[0].paragraphs[0].tables_mut().next() {
        t.cell_mut(2, 2).unwrap().paragraphs = vec![Paragraph::from_text("275")];
        let c12 = t.cell_mut(1, 2).unwrap();
        c12.vertical_align = VerticalAlign::Bottom;
        c12.formula = Some("=B2*10".to_string());
    }

    let outcome = merge_documents(&base, &ours, &theirs);
    assert!(
        outcome.is_clean(),
        "expected zero table merge conflicts, got: {:?}",
        outcome.conflicts
    );

    let merged_tbl = outcome.document.sections[0].paragraphs[0]
        .tables()
        .next()
        .expect("merged table present");
    assert_eq!(merged_tbl.cell(1, 1).unwrap().plain_text(), "15");
    assert_eq!(merged_tbl.cell(1, 2).unwrap().plain_text(), "150");
    assert_eq!(
        merged_tbl.cell(1, 2).unwrap().vertical_align,
        VerticalAlign::Bottom
    );
    assert_eq!(
        merged_tbl.cell(1, 2).unwrap().formula.as_deref(),
        Some("=B2*10")
    );
    assert_eq!(merged_tbl.cell(2, 2).unwrap().plain_text(), "275");
}

// ── Test 13: 3-Way Conflict Detection & All 4 ConflictPolicy Modes ──────────

#[test]
fn test_13_three_way_merge_conflicts_and_all_four_policies() {
    let base = make_doc_with_paragraphs(&["Original text"]);

    let mut ours = base.clone();
    ours.sections[0].paragraphs[0] = Paragraph::from_text("Ours version");
    let ours_cs = ours.doc_info.push_char_shape(CharShape {
        text_color: ColorRef::rgb(255, 0, 0),
        ..CharShape::default()
    });
    ours.sections[0].paragraphs[0].runs[0].char_shape_id = ours_cs;

    let mut theirs = base.clone();
    theirs.sections[0].paragraphs[0] = Paragraph::from_text("Theirs version");
    let theirs_cs = theirs.doc_info.push_char_shape(CharShape {
        text_color: ColorRef::rgb(0, 0, 255),
        ..CharShape::default()
    });
    theirs.sections[0].paragraphs[0].runs[0].char_shape_id = theirs_cs;

    // 1. Policy::Ours
    let res_ours =
        merge_documents_with_policy(&base, &ours, &theirs, ConflictPolicy::Ours).unwrap();
    assert!(!res_ours.is_clean());
    assert!(res_ours.conflicts.len() >= 2);
    assert!(
        res_ours
            .conflicts
            .iter()
            .any(|c| c.kind == ConflictKind::RunText)
    );
    assert!(
        res_ours
            .conflicts
            .iter()
            .any(|c| c.kind == ConflictKind::CharShapeField)
    );
    assert_eq!(
        res_ours.document.sections[0].paragraphs[0].plain_text(),
        "Ours version"
    );

    // 2. Policy::Theirs
    let res_theirs =
        merge_documents_with_policy(&base, &ours, &theirs, ConflictPolicy::Theirs).unwrap();
    assert_eq!(
        res_theirs.document.sections[0].paragraphs[0].plain_text(),
        "Theirs version"
    );
    let cs_t = res_theirs
        .document
        .doc_info
        .char_shape(res_theirs.document.sections[0].paragraphs[0].runs[0].char_shape_id);
    assert_eq!(cs_t.text_color, ColorRef::rgb(0, 0, 255));

    // 3. Policy::MarkInline
    let res_mark =
        merge_documents_with_policy(&base, &ours, &theirs, ConflictPolicy::MarkInline).unwrap();
    let marked_text = res_mark.document.sections[0].paragraphs[0].plain_text();
    assert!(marked_text.contains("<<<<<<< OURS"));
    assert!(marked_text.contains("Ours version"));
    assert!(marked_text.contains("======="));
    assert!(marked_text.contains("Theirs version"));
    assert!(marked_text.contains(">>>>>>> THEIRS"));

    // 4. Policy::Fail
    let err = merge_documents_with_policy(&base, &ours, &theirs, ConflictPolicy::Fail)
        .expect_err("ConflictPolicy::Fail must return Err");
    assert!(matches!(err, PatchError::MergeConflictFailure(n) if n >= 2));
}

// ── Test 14: H2MP Binary Codec Deterministic Round-Trip & CRC32 Check ───────

#[test]
fn test_14_h2mp_binary_codec_deterministic_roundtrip_and_crc32_corruption() {
    let doc_a = Document::sample_demo();
    let mut doc_b = doc_a.clone();
    doc_b.summary.title = "H2MP Binary Patch Verification".to_string();
    doc_b.doc_info.char_shapes[0].italic = true;
    doc_b.sections[0].paragraphs.push(Paragraph::from_text(
        "Appended binary codec test paragraph.",
    ));

    let patch = diff_documents(&doc_a, &doc_b);
    let encoded_1 = encode_h2mp(&patch).expect("H2MP encode 1");
    let encoded_2 = encode_h2mp(&patch).expect("H2MP encode 2");
    assert_eq!(encoded_1, encoded_2, "H2MP encoding must be deterministic");
    assert_eq!(&encoded_1[0..4], &H2MP_MAGIC);

    let hdr = peek_h2mp_header(&encoded_1).expect("peek header");
    assert_eq!(hdr.format_version, H2MP_FORMAT_VERSION);
    assert_eq!(hdr.base_hash, patch.base_hash);
    assert_eq!(hdr.target_hash, patch.target_hash);

    let decoded = decode_h2mp(&encoded_1).expect("H2MP decode");
    assert_eq!(decoded.base_hash, patch.base_hash);
    assert_eq!(decoded.target_hash, patch.target_hash);
    assert_eq!(decoded.ops.len(), patch.ops.len());
    assert_eq!(decoded.stats, patch.stats);

    let mut applied = doc_a.clone();
    apply_patch(&mut applied, &decoded).expect("apply decoded H2MP patch");
    assert!(documents_structurally_equal(&applied, &doc_b));

    // Flip a single bit in the payload -> CRC32 must reject!
    let mut corrupted = encoded_1;
    let mid = corrupted.len() / 2;
    corrupted[mid] ^= 0x01;
    let err = decode_h2mp(&corrupted).expect_err("corrupted H2MP must fail CRC32 check");
    assert!(matches!(err, PatchError::CodecError(msg) if msg.contains("CRC32")));
}

// ── Test 15: Pre-Image SHA-256 Hash Mismatch Rejection & Atomicity ──────────

#[test]
fn test_15_pre_image_hash_mismatch_rejection_and_transactional_safety() {
    let doc_v1 = make_doc_with_paragraphs(&["Revision 1"]);
    let doc_v2 = make_doc_with_paragraphs(&["Revision 2"]);
    let mut doc_wrong = make_doc_with_paragraphs(&["Diverged Revision X"]);
    let wrong_snapshot = doc_wrong.clone();

    let patch_v1_to_v2 = diff_documents(&doc_v1, &doc_v2);
    let err = apply_patch(&mut doc_wrong, &patch_v1_to_v2)
        .expect_err("wrong pre-image revision must be rejected");
    assert!(matches!(err, PatchError::PreImageHashMismatch { .. }));
    assert!(
        documents_structurally_equal(&doc_wrong, &wrong_snapshot),
        "failed patch must leave target document completely untouched"
    );
}

// ── Test 16: JSON-Patch, RFC 6902 Export & Unified Diff Formatter ───────────

#[test]
fn test_16_json_patch_rfc6902_and_unified_diff_formatter() {
    let doc_a = make_doc_with_paragraphs(&["Line one", "Line two", "Line three"]);
    let mut doc_b = doc_a.clone();
    doc_b.summary.title = "Unified Diff Doc".to_string();
    let moved = doc_b.sections[0].paragraphs.remove(0);
    doc_b.sections[0].paragraphs.push(moved);
    doc_b.sections[0]
        .paragraphs
        .push(Paragraph::from_text("Line four"));

    let patch = diff_documents(&doc_a, &doc_b);

    // JSON-Patch round-trip
    let json = encode_json_patch(&patch, true).expect("encode JSON");
    let decoded = decode_json_patch(&json).expect("decode JSON");
    let mut applied = doc_a.clone();
    apply_patch(&mut applied, &decoded).expect("apply decoded JSON patch");
    assert!(documents_structurally_equal(&applied, &doc_b));

    // RFC 6902 projection
    let rfc_ops = to_rfc6902_ops(&patch);
    assert!(
        rfc_ops
            .iter()
            .any(|op| matches!(op, Rfc6902Op::Move { .. }))
    );
    let rfc_json = to_rfc6902_json(&patch, false).expect("RFC 6902 JSON");
    assert!(rfc_json.contains("\"op\":\"move\""));

    // Unified diff formatters
    let summary = format_unified_diff(&patch);
    assert!(summary.contains("--- base"));
    assert!(summary.contains("+++ target"));
    assert!(summary.contains("MOVE paragraph"));
    assert!(summary.contains("pre-image  sha256:"));

    let ctx_diff = format_document_unified_diff(&doc_a, &doc_b, &UnifiedDiffOptions::default());
    assert!(ctx_diff.contains("@@ -1,3 +1,4 @@"));
    assert!(ctx_diff.contains("+Line four"));
}

// ── Test 17: Canonicalizer — Merge Adjacent Runs & Strip Ghost Runs ─────────

#[test]
fn test_17_canonicalizer_merge_adjacent_runs_and_strip_ghost_runs() {
    let mut doc = Document::new_blank();
    let bold_cs = doc.doc_info.push_char_shape(CharShape {
        bold: true,
        ..CharShape::default()
    });

    let mut p = Paragraph::default();
    p.runs.push(Run::text(0, "")); // ghost run
    p.runs.push(Run::text(0, "Hello, "));
    p.runs.push(Run::text(0, "")); // ghost run between identical styles
    p.runs.push(Run::text(0, "world!"));
    p.runs.push(Run::text(bold_cs, " Bold "));
    p.runs.push(Run::text(bold_cs, "Part"));
    p.runs.push(Run::control(0, InlineControl::Tab)); // control run must NOT be stripped or merged!
    p.runs.push(Run::text(0, "After tab"));
    doc.sections[0].paragraphs = vec![p];

    let before = doc.clone();
    let report = canonicalize_document(&mut doc).expect("canonicalize succeeds");
    assert_eq!(report.ghost_runs_stripped, 2);
    assert_eq!(report.adjacent_runs_merged, 2);
    assert!(report.semantic_equivalent);

    let runs = &doc.sections[0].paragraphs[0].runs;
    assert_eq!(runs.len(), 4);
    assert_eq!(runs[0].text, "Hello, world!");
    assert_eq!(runs[1].text, " Bold Part");
    assert!(matches!(runs[2].control, Some(InlineControl::Tab)));
    assert_eq!(runs[3].text, "After tab");

    let eq = verify_semantic_equivalence(&before, &doc, false);
    assert!(eq.equivalent);
}

// ── Test 18: Canonicalizer — Style Deduplication, Remapping & BinData Prune ─

#[test]
fn test_18_canonicalizer_deduplicate_styles_remapping_and_prune_bin_data() {
    let mut doc = Document::new_blank();

    // Create duplicate BorderFills (id 3 and id 4 identical to id 1)
    let dup_bf_3 = BorderFill::solid_box(3, None);
    let dup_bf_4 = BorderFill::solid_box(4, None);
    doc.doc_info.border_fills.push(dup_bf_3);
    doc.doc_info.border_fills.push(dup_bf_4);

    // Create duplicate CharShapes (cs1 and cs2 both bold + blue)
    let blue = ColorRef::rgb(10, 40, 160);
    let cs1 = doc.doc_info.push_char_shape(CharShape {
        bold: true,
        text_color: blue,
        ..CharShape::default()
    });
    let cs2 = doc.doc_info.push_char_shape(CharShape {
        bold: true,
        text_color: blue,
        ..CharShape::default()
    });
    // Plus an unreferenced CharShape
    let _unused_cs = doc.doc_info.push_char_shape(CharShape {
        strikeout: true,
        ..CharShape::default()
    });

    // Create duplicate ParaShapes (ps1 and ps2 both centered, pointing to duplicate BorderFills!)
    let ps1 = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Center,
        border_fill_id: 3,
        ..ParaShape::default()
    });
    let ps2 = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Center,
        border_fill_id: 4,
        ..ParaShape::default()
    });

    // Add 3 BinDataItems, only ID 2 is referenced by a PictureObject!
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "orphan1.png".to_string(),
        ext: "png".to_string(),
        data: vec![1, 2, 3],
    });
    doc.doc_info.bin_data.push(BinDataItem {
        id: 2,
        name: "live.png".to_string(),
        ext: "png".to_string(),
        data: vec![0x89, b'P', b'N', b'G'],
    });
    doc.doc_info.bin_data.push(BinDataItem {
        id: 3,
        name: "orphan3.jpg".to_string(),
        ext: "jpg".to_string(),
        data: vec![0xFF, 0xD8, 0xFF],
    });

    // Paragraph with adjacent runs using cs1 and cs2 (should remap to same ID AND merge!)
    let mut p0 = Paragraph {
        para_shape_id: ps1,
        ..Paragraph::default()
    };
    p0.runs.push(Run::text(cs1, "Part A "));
    p0.runs.push(Run::text(cs2, "Part B"));

    let mut p1 = Paragraph {
        para_shape_id: ps2,
        ..Paragraph::default()
    };
    p1.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 2,
            width: HwpUnit::from_mm(20.0),
            height: HwpUnit::from_mm(15.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "Live image".to_string(),
        }),
    ));

    let mut tbl = Table::new_grid(1, 1, 1, HwpUnit::from_mm(80.0));
    tbl.border_fill_id = 3;
    tbl.cell_mut(0, 0).unwrap().border_fill_id = 4;
    tbl.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::styled_text(ps2, cs2, "Cell")];

    doc.sections[0].paragraphs = vec![p0, p1, Paragraph::with_table(tbl)];

    let before = doc.clone();
    let report = canonicalize_document(&mut doc).expect("canonicalize succeeds");
    assert!(report.semantic_equivalent);
    // CharShape deduplicated: only default(0) + bold-blue(1) remain
    assert_eq!(report.char_shapes_after, 2);
    // ParaShape deduplicated: default(0) + centered(1) remain
    assert_eq!(report.para_shapes_after, 2);
    // BorderFill deduplicated: default(0) + solid_box(1) remain
    assert_eq!(report.border_fills_after, 2);
    // Adjacent runs with duplicate cs1/cs2 merged into 1 run!
    assert_eq!(doc.sections[0].paragraphs[0].runs.len(), 1);
    assert_eq!(doc.sections[0].paragraphs[0].runs[0].text, "Part A Part B");
    // Unreferenced BinData IDs 1 and 3 pruned; live ID 2 compacted to 1 and remapped on PictureObject!
    assert_eq!(report.bin_data_pruned_ids, vec![1, 3]);
    assert_eq!(doc.doc_info.bin_data.len(), 1);
    assert_eq!(doc.doc_info.bin_data[0].id, 1);
    if let Some(InlineControl::Picture(pic)) = &doc.sections[0].paragraphs[1].runs[0].control {
        assert_eq!(pic.bin_item_id, 1);
    } else {
        panic!("expected PictureObject");
    }

    // Idempotence: a second canonicalization should report already canonical!
    let report2 = canonicalize_document(&mut doc).expect("second canonicalize");
    assert!(report2.is_already_canonical());
    assert!(verify_semantic_equivalence(&before, &doc, false).equivalent);
}

// ── Test 19: Canonicalizer — Unicode NFC Normalization & Equivalence ────────

#[test]
fn test_19_canonicalizer_unicode_nfc_hangul_and_latin_with_equivalence() {
    // Decomposed Hangul NFD: ㅎㅏㄴㄱㅡㄹ (U+1112 U+1161 U+11AB U+1100 U+1173 U+11AF) -> 한글
    let nfd_hangul = "\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}";
    assert_eq!(normalize_nfc(nfd_hangul), "한글");

    // Decomposed Latin & Kana Dakuten
    assert_eq!(
        normalize_nfc("Cafe\u{0301} na\u{0069}\u{0308}ve"),
        "Café naïve"
    );
    assert_eq!(normalize_nfc("か\u{3099}は\u{309A}"), "がぱ");

    let mut doc = Document::new_blank();
    doc.summary.title = format!("{nfd_hangul} 보고서");
    doc.sections[0].paragraphs = vec![Paragraph::from_text(format!("{nfd_hangul} & Cafe\u{0301}"))];

    let cfg = CanonicalizeConfig {
        normalize_unicode_nfc: true,
        ..CanonicalizeConfig::default()
    };
    let report = canonicalize_document_with_config(&mut doc, &cfg).expect("NFC canonicalize");
    assert!(report.semantic_equivalent);
    assert_eq!(report.unicode_nfc_strings_normalized, 2);
    assert_eq!(doc.summary.title, "한글 보고서");
    assert_eq!(doc.sections[0].paragraphs[0].plain_text(), "한글 & Café");
}

// ── Test 20: Full End-to-End Lifecycle on Document::sample_demo() ───────────

#[test]
fn test_20_sample_demo_full_lifecycle_diff_h2mp_invert_canonicalize() {
    let base = Document::sample_demo();
    let mut target = base.clone();

    target.summary.title = "공공 문서 표준 보고서 (개정판)".to_string();
    target.sections[0].page_def.margins.top = HwpUnit::from_mm(25.0);
    // Edit a table cell inside sample_demo
    if let Some(tbl) = target.sections[0].paragraphs[3].tables_mut().next() {
        tbl.cell_mut(1, 2).unwrap().paragraphs = vec![Paragraph::from_text("180000")];
        tbl.cell_mut(3, 2).unwrap().paragraphs = vec![Paragraph::from_text("430000")];
    }
    // Append an equation paragraph
    target.sections[0]
        .paragraphs
        .push(Paragraph::with_equation(EquationObject::new("E = mc^2")));

    let patch = diff_documents(&base, &target);
    let wire = encode_h2mp(&patch).expect("encode sample_demo H2MP");
    let decoded = decode_h2mp(&wire).expect("decode sample_demo H2MP");

    let mut cur = base.clone();
    apply_patch(&mut cur, &decoded).expect("apply H2MP onto sample_demo");
    assert!(documents_structurally_equal(&cur, &target));

    let inv = invert_patch(&decoded);
    let inv_wire = encode_h2mp(&inv).expect("encode inverse H2MP");
    let inv_decoded = decode_h2mp(&inv_wire).expect("decode inverse H2MP");
    apply_patch(&mut cur, &inv_decoded).expect("apply inverse H2MP");
    assert!(documents_structurally_equal(&cur, &base));

    let canon_report = canonicalize_document(&mut cur).expect("canonicalize sample_demo");
    assert!(canon_report.semantic_equivalent);
}
