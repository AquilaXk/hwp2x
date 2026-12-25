use super::*;
use crate::document_core::rag::ChunkOptions;
use crate::document_core::{DocumentBuilder, DocumentCore, EditCommand};
use crate::dx::template::TemplateContext;
use crate::model::{Document, WatermarkSpec};
use crate::serializer::{SerializeFormat, serialize_hwpx};
use crate::units::{ColorRef, HwpUnit};
use crate::validator::ValidationProfile;
use crate::validator::pro::AutoFixOptions;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn sample_invoice_doc() -> Document {
    let mut core = DocumentBuilder::new()
        .title("2026년 {{quarter}} 정산 보고서")
        .author("홍길동")
        .paragraph("수신: {{customer.name}} 담당자님 (연락처: 010-1234-5678, alice@example.com)")
        .paragraph("문서 상태: DRAFT")
        .table_from_rows(
            ["품목", "수량", "단가", "금액"],
            [
                ["서버", "2", "1000", "2000"],
                ["스토리지", "3", "500", "1500"],
                ["합계", "", "", "0"],
            ],
        )
        .build_core();

    core.execute(EditCommand::SetTableCellFormula {
        section: 0,
        paragraph: 2,
        table_index: 0,
        row: 3,
        col: 3,
        formula: Some("=SUM(ABOVE)".to_string()),
    })
    .expect("attach SUM formula");

    core.document().clone()
}

fn sample_text_watermark(label: &str) -> WatermarkSpec {
    WatermarkSpec::Text {
        text: label.to_string(),
        font_name: "Noto Sans KR".to_string(),
        font_size: HwpUnit::from_pt(48.0),
        color: ColorRef::rgb(180, 180, 180),
        alpha: 90,
        rotation_deg: -45.0,
        behind_text: true,
    }
}

fn plain_text_of(doc: &Document) -> String {
    DocumentCore::new(doc.clone()).to_plain_text()
}

#[test]
fn fluent_end_to_end_multi_stage_pipeline_all_stages() {
    let raw_hwpx = serialize_hwpx(&sample_invoice_doc()).expect("serialize seed HWPX");
    let ctx = TemplateContext::from_json(serde_json::json!({
        "quarter": "4분기",
        "customer": { "name": "한컴엔터프라이즈" }
    }))
    .expect("template context");

    let pipeline = DocumentPipeline::new()
        .parse()
        .normalize_quirks()
        .bind_template(ctx)
        .run_script(r#"doc_replace_all("DRAFT", "APPROVED")"#)
        .recalc_formulas()
        .auto_fix(AutoFixOptions::default())
        .validate(ValidationProfile::default_structural())
        .scan_threats()
        .redact_pii()
        .sanitize()
        .watermark(sample_text_watermark("CONFIDENTIAL"))
        .export(SerializeFormat::Hwpx)
        .export(SerializeFormat::Markdown)
        .export_pdf()
        .export_png(72.0)
        .export_svg()
        .export_rag_jsonl(ChunkOptions::default());

    let out = pipeline
        .run_bytes(raw_hwpx)
        .expect("full pipeline must succeed");
    assert!(out.is_ok(), "unexpected errors: {:?}", out.errors);
    assert_eq!(out.telemetry.len(), 17);
    assert!(
        out.telemetry
            .iter()
            .all(|t| t.status == StageStatus::Succeeded)
    );

    let final_doc = out.document.as_ref().expect("final document present");
    let text = plain_text_of(final_doc);
    assert!(text.contains("한컴엔터프라이즈"));
    assert!(text.contains("APPROVED"));
    assert!(!text.contains("DRAFT"));
    assert!(text.contains("3500"));
    assert!(!text.contains("010-1234-5678"));
    assert!(!text.contains("alice@example.com"));
    assert!(text.contains(DEFAULT_PII_REPLACEMENT));

    // Sanitize clears summary author/title metadata.
    assert!(final_doc.summary.author.is_empty());
    assert!(final_doc.summary.title.is_empty());

    // Reports & multi-format outputs present.
    assert!(out.quirk_report().is_some());
    assert!(out.template_report().is_some());
    assert!(out.auto_fix_report().is_some());
    assert!(out.validation_report().expect("validation report").valid);
    assert!(
        !out.threat_report()
            .expect("threat report")
            .pii_matches
            .is_empty()
    );
    assert!(out.pii_report().expect("pii report").total_redacted >= 2);
    assert!(out.sanitize_report().expect("sanitize report").modified());

    let hwpx_out = out
        .exported_bytes(SerializeFormat::Hwpx)
        .expect("hwpx export");
    assert!(hwpx_out.starts_with(b"PK"));
    let md_out = out
        .exported_bytes(SerializeFormat::Markdown)
        .expect("markdown export");
    let md_str = String::from_utf8_lossy(md_out);
    assert!(md_str.contains("한컴엔터프라이즈"));

    let pdf_out = out.pdf_bytes().expect("pdf export");
    assert!(pdf_out.starts_with(b"%PDF-"));
    let png_pages = out.png_pages().expect("png export");
    assert!(!png_pages.is_empty());
    assert!(png_pages[0].starts_with(&[0x89, b'P', b'N', b'G']));

    let svg_pages = out.svg_pages().expect("svg export");
    assert!(!svg_pages.is_empty());
    assert!(svg_pages[0].contains("<svg"));
    assert!(svg_pages[0].contains("CONFIDENTIAL"));

    let rag = out.rag_jsonl().expect("rag jsonl export");
    assert!(!rag.trim().is_empty());
}

#[test]
fn template_script_and_formula_recalc_pipeline() {
    let doc = sample_invoice_doc();
    let ctx = TemplateContext::from_json(serde_json::json!({
        "quarter": "2분기",
        "customer": { "name": "한국전자" }
    }))
    .unwrap();

    let script = r#"
        doc_table_set_cell(0, 1, 3, "4000");
        doc_append_paragraph("자동 스크립트 추가 문단");
        doc_paragraph_count()
    "#;

    let out = DocumentPipeline::new()
        .bind_template(ctx)
        .run_script(script)
        .recalc_formulas()
        .run_document(doc)
        .expect("pipeline should succeed");

    let text = plain_text_of(out.document.as_ref().unwrap());
    assert!(text.contains("한국전자"));
    assert!(text.contains("자동 스크립트 추가 문단"));
    // 4000 + 1500 = 5500 after script updated row 1 col 3 and recalc ran.
    assert!(text.contains("5500"));

    match out.artifacts.get("recalc_formulas") {
        Some(StageArtifact::FormulaRecalc { evaluated_cells }) => assert_eq!(*evaluated_cells, 1),
        other => panic!("expected FormulaRecalc artifact, got {other:?}"),
    }
    match out.artifacts.get("run_script") {
        Some(StageArtifact::Script {
            value_json,
            fuel_used,
            ..
        }) => {
            assert_eq!(*value_json, serde_json::json!(4));
            assert!(*fuel_used > 0);
        }
        other => panic!("expected Script artifact, got {other:?}"),
    }
}

#[test]
fn fail_fast_mode_halts_immediately_and_skips_remaining_stages() {
    let doc = DocumentBuilder::new().paragraph("Hello").build();
    let pipeline = DocumentPipeline::new()
        .fail_fast()
        .run_script("let x = 1 / 0;")
        .sanitize()
        .export_pdf();

    let err = pipeline
        .run_document(doc.clone())
        .expect_err("FailFast must return Err on script division by zero");
    assert!(err.to_string().contains("run_script"));

    // run_detailed exposes telemetry showing subsequent stages were skipped.
    let detailed = pipeline.run_detailed(PipelineInput::from_document(doc), None);
    assert!(!detailed.is_ok());
    assert_eq!(detailed.errors.len(), 1);
    assert_eq!(detailed.telemetry.len(), 3);
    assert_eq!(detailed.telemetry[0].status, StageStatus::Failed);
    assert_eq!(detailed.telemetry[1].status, StageStatus::Skipped);
    assert_eq!(detailed.telemetry[2].status, StageStatus::Skipped);
    assert!(detailed.pdf_bytes().is_none());
}

#[test]
fn collect_all_mode_accumulates_all_errors_and_keeps_valid_artifacts() {
    let mut broken_doc = DocumentBuilder::new()
        .title("Broken Doc")
        .paragraph("Body text")
        .build();
    // Introduce a real structural validation error (STR-008: non-positive base_size).
    if let Some(cs) = broken_doc.doc_info.char_shapes.first_mut() {
        cs.base_size = HwpUnit::new(0);
    }

    let pipeline = DocumentPipeline::new()
        .collect_all()
        .fail_on_validation_errors(true)
        .validate(ValidationProfile::default_structural()) // error #1 (soft validation gate)
        .run_script("syntax error {{{") // error #2 (compile error)
        .export_png(-10.0) // error #3 (invalid DPI)
        .export(SerializeFormat::Markdown); // succeeds!

    let out = pipeline
        .run_document(broken_doc)
        .expect("CollectAll returns Ok(PipelineOutput) with errors list");
    assert!(!out.is_ok());
    assert_eq!(out.errors.len(), 3, "errors: {:?}", out.errors);
    assert_eq!(out.telemetry[0].status, StageStatus::Failed);
    assert_eq!(out.telemetry[1].status, StageStatus::Failed);
    assert_eq!(out.telemetry[2].status, StageStatus::Failed);
    assert_eq!(out.telemetry[3].status, StageStatus::Succeeded);

    // Partial artifacts from both failing validation gate and subsequent export are preserved.
    assert!(!out.validation_report().expect("validation report").valid);
    let md = out
        .exported_bytes(SerializeFormat::Markdown)
        .expect("markdown export should still succeed");
    assert!(String::from_utf8_lossy(md).contains("Body text"));
}

#[test]
fn auto_fix_repairs_broken_document_before_strict_validation() {
    let mut doc = DocumentBuilder::new().paragraph("Broken char size").build();
    if let Some(cs) = doc.doc_info.char_shapes.first_mut() {
        cs.base_size = HwpUnit::new(0);
    }

    let out = DocumentPipeline::new()
        .fail_fast()
        .fail_on_validation_errors(true)
        .auto_fix(AutoFixOptions::default())
        .validate(ValidationProfile::default_structural())
        .run_document(doc)
        .expect("auto_fix should repair document so strict validation passes");

    assert!(out.is_ok());
    assert!(out.auto_fix_report().unwrap().total_fixes() > 0);
    assert!(out.validation_report().unwrap().valid);
}

#[test]
fn watermark_stage_renders_into_svg_and_pdf_outputs() {
    let doc = DocumentBuilder::new()
        .title("Watermark Test")
        .paragraph("대외비 테스트 본문")
        .build();

    let out = DocumentPipeline::new()
        .watermark(sample_text_watermark("TOP SECRET"))
        .export_svg()
        .export_pdf()
        .run_document(doc)
        .expect("watermarked render should succeed");

    assert_eq!(out.watermarks.len(), 1);
    let svgs = out.svg_pages().expect("svg pages");
    assert_eq!(svgs.len(), 1);
    assert!(
        svgs[0].contains("TOP SECRET"),
        "SVG output should contain watermark text"
    );
    let pdf = out.pdf_bytes().expect("pdf bytes");
    assert!(pdf.starts_with(b"%PDF-"));
}

#[test]
fn dag_parallel_fan_out_parse_once_to_pdf_hwpx_rag_and_validation() {
    let raw_hwpx = serialize_hwpx(&sample_invoice_doc()).expect("serialize seed HWPX");
    let mut dag = PipelineDag::new();
    dag.add_node("parse", PipelineStage::Parse).unwrap();
    dag.add_node_after("pdf", PipelineStage::ExportPdf, ["parse"])
        .unwrap();
    dag.add_node_after(
        "hwpx",
        PipelineStage::Export(SerializeFormat::Hwpx),
        ["parse"],
    )
    .unwrap();
    dag.add_node_after(
        "rag",
        PipelineStage::ExportRagJsonl(ChunkOptions::default()),
        ["parse"],
    )
    .unwrap();
    dag.add_node_after(
        "validate",
        PipelineStage::Validate(ValidationProfile::default_structural()),
        ["parse"],
    )
    .unwrap();

    let plan = dag.plan().expect("valid fan-out DAG");
    assert_eq!(plan.waves.len(), 2);
    assert_eq!(plan.waves[0].node_ids, vec!["parse".to_string()]);
    assert_eq!(plan.waves[1].node_ids.len(), 4);
    assert_eq!(plan.max_parallelism, 4);
    assert_eq!(plan.fan_out_nodes, vec!["parse".to_string()]);

    let explained = plan.explain();
    assert!(explained.contains("max_parallelism=4"));
    assert!(explained.contains("parallel x4"));
    assert!(explained.contains("Fan-out hubs: parse"));

    let res = dag
        .execute(PipelineInput::from_bytes(raw_hwpx))
        .expect("fan-out DAG execution should succeed");
    assert!(res.is_ok());
    assert_eq!(res.nodes.len(), 5);

    match res.artifact("pdf") {
        Some(StageArtifact::Pdf(bytes)) => assert!(bytes.starts_with(b"%PDF-")),
        other => panic!("expected Pdf artifact, got {other:?}"),
    }
    match res.artifact("hwpx") {
        Some(StageArtifact::Exported {
            format: SerializeFormat::Hwpx,
            bytes,
        }) => assert!(bytes.starts_with(b"PK")),
        other => panic!("expected Hwpx export, got {other:?}"),
    }
    match res.artifact("rag") {
        Some(StageArtifact::RagJsonl(jsonl)) => assert!(!jsonl.trim().is_empty()),
        other => panic!("expected RagJsonl artifact, got {other:?}"),
    }
    match res.artifact("validate") {
        Some(StageArtifact::Validation(rep)) => assert!(rep.valid),
        other => panic!("expected Validation artifact, got {other:?}"),
    }
}

#[test]
fn dag_diamond_join_propagates_mutated_state() {
    let raw_hwpx = serialize_hwpx(&sample_invoice_doc()).expect("serialize seed HWPX");
    let mut dag = PipelineDag::new();
    dag.add_node("parse", PipelineStage::Parse).unwrap();
    dag.add_node_after("redact", PipelineStage::RedactPii, ["parse"])
        .unwrap();
    dag.add_node_after("scan", PipelineStage::ScanThreats, ["parse"])
        .unwrap();
    dag.add_node_after(
        "export_md",
        PipelineStage::Export(SerializeFormat::Markdown),
        ["redact", "scan"],
    )
    .unwrap();

    let plan = dag.plan().unwrap();
    assert_eq!(plan.waves.len(), 3);
    assert_eq!(plan.critical_path_len, 3);

    let res = dag
        .execute(PipelineInput::from_bytes(raw_hwpx))
        .expect("diamond DAG should succeed");
    assert!(res.is_ok());

    // Downstream join prefers mutating parent (`redact`), so exported markdown has PII redacted.
    match res.artifact("export_md") {
        Some(StageArtifact::Exported { bytes, .. }) => {
            let md = String::from_utf8_lossy(bytes);
            assert!(!md.contains("010-1234-5678"));
            assert!(md.contains(DEFAULT_PII_REPLACEMENT));
        }
        other => panic!("expected Markdown export, got {other:?}"),
    }
}

#[test]
fn dag_cycle_detection_and_graph_validation() {
    // 3-node cycle: a -> b -> c -> a
    let mut cyclic = PipelineDag::new();
    cyclic
        .add_node("a", PipelineStage::NormalizeQuirks)
        .unwrap();
    cyclic.add_node("b", PipelineStage::RecalcFormulas).unwrap();
    cyclic.add_node("c", PipelineStage::Sanitize).unwrap();
    cyclic.add_edge("a", "b").unwrap();
    cyclic.add_edge("b", "c").unwrap();
    cyclic.add_edge("c", "a").unwrap();

    let err = cyclic.plan().expect_err("cycle must be rejected");
    match err {
        DagError::CycleDetected { cycle } => {
            assert!(
                cycle.len() >= 4,
                "expected closed cycle witness, got {cycle:?}"
            );
            assert_eq!(cycle.first(), cycle.last());
        }
        other => panic!("expected CycleDetected, got {other:?}"),
    }

    // Self-loop rejected immediately.
    let mut self_loop = PipelineDag::new();
    self_loop.add_node("x", PipelineStage::Parse).unwrap();
    self_loop.add_edge("x", "x").unwrap();
    assert!(matches!(
        self_loop.plan(),
        Err(DagError::CycleDetected { .. })
    ));

    // Duplicate & unknown node checks.
    assert!(matches!(
        self_loop.add_node("x", PipelineStage::Sanitize),
        Err(DagError::DuplicateNode { .. })
    ));
    assert!(matches!(
        self_loop.add_edge("x", "missing"),
        Err(DagError::UnknownNode { .. })
    ));
}

#[test]
fn dag_collect_all_isolates_failed_branch_and_skips_only_its_dependents() {
    let doc = DocumentBuilder::new().paragraph("Branch test").build();
    let mut dag = PipelineDag::new().with_error_mode(ErrorMode::CollectAll);
    dag.add_node("root", PipelineStage::NormalizeQuirks)
        .unwrap();
    dag.add_node_after(
        "bad_script",
        PipelineStage::RunScript("1 / 0".to_string()),
        ["root"],
    )
    .unwrap();
    dag.add_node_after("after_bad", PipelineStage::ExportPdf, ["bad_script"])
        .unwrap();
    dag.add_node_after(
        "good_sibling",
        PipelineStage::Export(SerializeFormat::Markdown),
        ["root"],
    )
    .unwrap();

    let res = dag
        .execute(PipelineInput::from_document(doc))
        .expect("CollectAll DAG returns Ok with partial results");
    assert!(!res.is_ok());
    assert_eq!(res.node("root").unwrap().status, StageStatus::Succeeded);
    assert_eq!(res.node("bad_script").unwrap().status, StageStatus::Failed);
    assert_eq!(res.node("after_bad").unwrap().status, StageStatus::Skipped);
    assert_eq!(
        res.node("good_sibling").unwrap().status,
        StageStatus::Succeeded
    );
    assert!(res.artifact("good_sibling").is_some());
    assert!(res.artifact("after_bad").is_none());
}

#[test]
fn batch_pipeline_lpt_work_stealing_and_progress_callback() {
    let make_doc = |label: &str, paras: usize| {
        let mut b = DocumentBuilder::new().title(label);
        for i in 0..paras {
            b = b.paragraph(format!(
                "{label} paragraph #{i} with sample Korean 한글 text"
            ));
        }
        b.build()
    };

    let items = vec![
        BatchItem::from_document("small-1", make_doc("small-1", 1)).with_estimated_cost(10),
        BatchItem::from_document("huge-1", make_doc("huge-1", 8)).with_estimated_cost(5_000),
        BatchItem::from_document("medium-1", make_doc("medium-1", 4)).with_estimated_cost(500),
        BatchItem::from_document("small-2", make_doc("small-2", 1)).with_estimated_cost(20),
        BatchItem::from_document("huge-2", make_doc("huge-2", 6)).with_estimated_cost(3_000),
        BatchItem::from_document("medium-2", make_doc("medium-2", 3)).with_estimated_cost(400),
    ];

    let pipeline = DocumentPipeline::new()
        .normalize_quirks()
        .validate(ValidationProfile::default_structural())
        .export(SerializeFormat::Markdown);

    let progress_calls = AtomicUsize::new(0);
    let max_seen_completed = AtomicUsize::new(0);

    let config = BatchConfig::new()
        .with_worker_threads(3)
        .with_lpt_scheduling(true);

    let report = run_batch_pipeline_with_progress(&pipeline, items, &config, None, |p| {
        progress_calls.fetch_add(1, Ordering::Relaxed);
        max_seen_completed.fetch_max(p.completed, Ordering::Relaxed);
        assert_eq!(p.total, 6);
    });

    assert_eq!(report.total_items, 6);
    assert_eq!(report.succeeded, 6);
    assert_eq!(report.failed, 0);
    assert_eq!(report.cancelled, 0);
    assert!(!report.was_cancelled);
    assert_eq!(progress_calls.load(Ordering::Relaxed), 6);
    assert_eq!(max_seen_completed.load(Ordering::Relaxed), 6);

    // LPT schedule dispatches heaviest items first.
    assert_eq!(
        report.scheduled_order,
        vec![
            "huge-1", "huge-2", "medium-1", "medium-2", "small-2", "small-1"
        ]
    );

    // Report items are restored to original submission order!
    let ids: Vec<&str> = report.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "small-1", "huge-1", "medium-1", "small-2", "huge-2", "medium-2"
        ]
    );
    for item in &report.items {
        assert_eq!(item.status, BatchItemStatus::Succeeded);
        let md = item
            .output
            .as_ref()
            .unwrap()
            .exported_bytes(SerializeFormat::Markdown)
            .unwrap();
        assert!(String::from_utf8_lossy(md).contains(&item.id));
    }
}

#[test]
fn batch_pipeline_cooperative_atomic_cancellation() {
    let items: Vec<BatchItem> = (0..10)
        .map(|i| {
            let doc = DocumentBuilder::new()
                .paragraph(format!("Cancelable document #{i}"))
                .build();
            BatchItem::from_document(format!("doc-{i}"), doc)
        })
        .collect();

    let pipeline = DocumentPipeline::new()
        .normalize_quirks()
        .export(SerializeFormat::Markdown);

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_in_cb = Arc::clone(&cancel);

    // Single worker ensures deterministic cancellation right after the first 2 completed items.
    let config = BatchConfig::new()
        .with_worker_threads(1)
        .with_cancel_flag(Arc::clone(&cancel));

    let report = run_batch_pipeline_with_progress(&pipeline, items, &config, None, move |p| {
        if p.completed >= 2 {
            cancel_in_cb.store(true, Ordering::Release);
        }
    });

    assert!(report.was_cancelled);
    assert_eq!(report.total_items, 10);
    assert_eq!(report.succeeded, 2);
    assert_eq!(report.cancelled, 8);
    assert_eq!(report.failed, 0);
    assert_eq!(report.succeeded + report.failed + report.cancelled, 10);
}

#[test]
fn stage_cache_sha256_hits_across_identical_batch_jobs() {
    let shared_hwpx = serialize_hwpx(&sample_invoice_doc()).expect("serialize HWPX");
    let unique_hwpx = serialize_hwpx(
        &DocumentBuilder::new()
            .title("Unique Doc")
            .paragraph("Distinct content")
            .build(),
    )
    .expect("serialize unique HWPX");

    let pipeline = DocumentPipeline::new()
        .parse()
        .validate(ValidationProfile::default_structural())
        .export_svg()
        .export_pdf();

    let cache = StageCache::new();
    let items = vec![
        BatchItem::from_bytes("shared-1", shared_hwpx.clone()),
        BatchItem::from_bytes("shared-2", shared_hwpx.clone()),
        BatchItem::from_bytes("shared-3", shared_hwpx),
        BatchItem::from_bytes("unique-1", unique_hwpx),
    ];

    // Sequential workers guarantee deterministic 1st miss + 2 subsequent hits on identical docs.
    let config = BatchConfig::new().with_worker_threads(1);
    let report = run_batch_pipeline_with_cache(&pipeline, items, &config, Some(&cache));

    assert_eq!(report.succeeded, 4);
    let stats = report.cache_stats.expect("cache stats present");
    // 4 cached stages * 2 repeated identical jobs = 8 cache hits!
    assert_eq!(stats.hits, 8, "stats: {stats:?}");
    assert_eq!(stats.misses, 8, "stats: {stats:?}");
    assert!(stats.hit_rate() >= 0.49);

    // Output bytes from cache hit match original execution byte-for-byte.
    let pdf_1 = report.items[0]
        .output
        .as_ref()
        .unwrap()
        .pdf_bytes()
        .unwrap();
    let pdf_2 = report.items[1]
        .output
        .as_ref()
        .unwrap()
        .pdf_bytes()
        .unwrap();
    assert_eq!(pdf_1, pdf_2);
    assert_eq!(report.items[1].output.as_ref().unwrap().cache_hits, 4);
}

#[test]
fn stage_cache_bounded_lru_memory_ceiling_and_eviction() {
    // Each CachedPayload::Bytes(vec![0; 100]) has estimated_bytes = 96 + 100 = 196 bytes.
    // Memory ceiling of 450 bytes fits at most 2 entries (392 <= 450 < 588).
    let cache = StageCache::with_max_bytes(450);

    let k1 = StageCacheKey::from_raw_input("export_pdf", b"doc-1", b"v1");
    let k2 = StageCacheKey::from_raw_input("export_pdf", b"doc-2", b"v1");
    let k3 = StageCacheKey::from_raw_input("export_pdf", b"doc-3", b"v1");
    let k_huge = StageCacheKey::from_raw_input("export_pdf", b"doc-huge", b"v1");

    assert!(cache.insert(k1, CachedPayload::Bytes(vec![1u8; 100])));
    assert!(cache.insert(k2, CachedPayload::Bytes(vec![2u8; 100])));
    assert_eq!(cache.len(), 2);
    assert!(cache.used_bytes() <= cache.max_bytes());

    // Touch k1 so k2 becomes least-recently-used.
    assert!(cache.get(&k1).is_some());

    // Inserting k3 must evict k2 (LRU) while keeping k1 and k3!
    assert!(cache.insert(k3, CachedPayload::Bytes(vec![3u8; 100])));
    assert_eq!(cache.len(), 2);
    assert!(cache.contains(&k1));
    assert!(!cache.contains(&k2));
    assert!(cache.contains(&k3));
    assert!(cache.used_bytes() <= cache.max_bytes());

    // Single entry larger than max_bytes is skipped without panicking or breaking invariant.
    assert!(!cache.insert(k_huge, CachedPayload::Bytes(vec![9u8; 1_000])));
    assert!(!cache.contains(&k_huge));
    assert!(cache.used_bytes() <= cache.max_bytes());

    let stats = cache.stats();
    assert_eq!(stats.hits, 1);
    assert_eq!(stats.evictions, 1);
    assert_eq!(stats.oversized_skips, 1);
}

#[test]
fn batch_dag_processor_runs_fan_out_across_multiple_documents() {
    let mut dag = PipelineDag::new();
    dag.add_node("fix", PipelineStage::AutoFix(AutoFixOptions::default()))
        .unwrap();
    dag.add_node_after(
        "md",
        PipelineStage::Export(SerializeFormat::Markdown),
        ["fix"],
    )
    .unwrap();
    dag.add_node_after(
        "rag",
        PipelineStage::ExportRagJsonl(ChunkOptions::default()),
        ["fix"],
    )
    .unwrap();

    let items = vec![
        BatchItem::from_document(
            "d1",
            DocumentBuilder::new()
                .paragraph("첫 번째 문서 본문")
                .build(),
        ),
        BatchItem::from_document(
            "d2",
            DocumentBuilder::new()
                .paragraph("두 번째 문서 본문")
                .build(),
        ),
        BatchItem::from_document(
            "d3",
            DocumentBuilder::new()
                .paragraph("세 번째 문서 본문")
                .build(),
        ),
    ];

    let report = run_batch_dag(
        &dag,
        items,
        &BatchConfig::new().with_worker_threads(2),
        None,
        |_| {},
    );
    assert_eq!(report.total_items, 3);
    assert_eq!(report.succeeded, 3);
    assert_eq!(report.failed, 0);
    for item in &report.items {
        let res = item.result.as_ref().expect("dag result");
        assert!(res.is_ok());
        assert!(res.artifact("md").is_some());
        assert!(res.artifact("rag").is_some());
    }
}
