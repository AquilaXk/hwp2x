//! Clean-room Rust implementation of an HWP 5.0 / HWP 3.x / HWPX / HML / PDF document engine.
//!
//! Built independently from public file format specifications (Hancom HWP 5.0 binary spec,
//! HWP 3.x legacy format, KS X 6101 / OWPML HWPX standard, HWPML 2.91 XML structure, and
//! ISO 32000-1 PDF 1.4–1.7), providing:
//! - Lossless parsers & deterministic multi-format serializers (`HWP 5.0`, `HWPX`, `HML 2.x`,
//!   `HWP 3.x`, `HTML5` fixed & semantic, `EPUB 3.3`, `DOCX`, `ODT`, `RTF`, `XeLaTeX`,
//!   `GFM Markdown`, `doclang`/OTSL)
//! - Deep typesetting, 2D float placement, irregular/nested table layout, Equation Script v6.0
//!   with LaTeX/MathML/OMML/Typst/AsciiMath/SymPy bridges, MS-WMF/EMF/EMF+ & OOXML chart engines,
//!   and Paint IR v2 (`layout_document_to_paint_document`, `render_paint_document_to_svg`,
//!   `render_paint_page_to_png`, `render_paint_document_to_pdf`, `render_document_to_fixed_html`,
//!   `render_document_to_semantic_html`, `WebPublisherPro`, `VisualDiffProEngine`)
//! - CQRS `DocumentCore` with transactions, delta undo/redo, dirty-region `LayoutCache`,
//!   interactive hit-testing, 60+ function table formula DAG engine, 105 `hwpctl` actions,
//!   Query Optimizer v4 (`DocumentIndexV4`, `HQL`, multi-document `CorpusIndex` BM25F/WAND),
//!   AI/RAG layout-aware chunker, ergonomic `dx` (`HwpDoc`, `TemplateEngine`, `HwpDiagnostic`),
//!   sandboxed `HwpScript` VM, interactive `FormRuntime`, real-time `KoreanLinter`,
//!   structural AST diff/patch/3-way merge/canonicalizer, CFB defragmenter, forensic/polyglot
//!   security scanner, automated document auto-fixer, and a 57-tool MCP server.

pub mod document_core;
pub mod dx;
pub mod emf;
pub mod error;
pub mod interop;
pub mod mcp;
pub mod model;
pub mod ooxml_chart;
pub mod paint;
pub mod parser;
pub mod pdf_import;
pub mod renderer;
pub mod serializer;
pub mod units;
pub mod validator;
pub mod wasm_api;

/// Ergonomic single-import prelude (`use hwp2x::prelude::*;`).
pub use dx::prelude;

pub use document_core::editor::pro::{
    KoreanLinter, LintCategory, LintDiagnostic, LintSeverity, LinterConfig, QuickFix,
};
pub use document_core::forms::{
    BindReport, FlattenOptions, FlattenReport, FormFieldState, FormRuntime, FormSchema,
    FormValidationReport, FormValue, export_form_json, export_xfdf, flatten_forms,
    import_form_json, import_xfdf,
};
pub use document_core::query_opt::corpus::{
    CorpusConfig, CorpusDocId, CorpusDocInput, CorpusIndex, CorpusSearchHit, CorpusSearchRequest,
    CorpusSearchResponse, FederatedQueryResult, execute_corpus_hql,
};
pub use document_core::query_opt::ext::{
    CompiledHql, HqlError, HqlExecutionResult, HqlExecutor, HqlQuery, KoreanAnalyzer, compile_hql,
    execute_hql, parse_hql,
};
pub use document_core::query_opt::{
    DocumentIndexV4, ExplainAnalyzeReport, ExplainPlanV4, QueryExprV4, QueryPlannerV4,
    QueryResultV4, QueryV4, RoaringBitSet,
};
pub use document_core::query_optimizer::{
    Bm25Result, BoundedRegex, ControlKindFilter, ExplainNode, ExplainPlan, QueryPredicate,
    StyleFilter,
};
pub use document_core::rag::{
    ChunkId, ChunkKind, ChunkOptions, CitationBox, DocumentOutlineTree, GroundedCitation,
    LinearizeFormat, RagChunk, build_outline_tree, chunk_document, chunk_document_to_jsonl,
    chunks_to_jsonl, ground_chunk, linearize_table,
};
pub use document_core::scripting::{
    ExecutionResult, HwpVm, ScriptError, ScriptResult, VmLimits, VmStats, run_script,
    run_script_with_limits,
};
pub use document_core::{
    AccessStrategy, BitSet, BitSetOnesIter, CaretPos, CaretPosition, CaretRect, ConflictLocation,
    ConflictPolicy, DeepSanitizeOptions, DeepSanitizeReport, DiffKind, DocLangLossReport,
    DocumentBuilder, DocumentCore, DocumentDiff, DocumentEvent, DocumentIndex, DocumentInfo,
    EditCommand, FieldDiff, FieldIndexEntry, FormulaClock, FormulaError, FormulaValue, HwpCtl,
    IncrementalLayoutStats, IndexedEntry, InspectReport, InspectValidationSummary, LayoutCache,
    LayoutCacheStats, MergeConflict, MergeResult, MetadataChange, ParagraphDiff, ParagraphStyle,
    ParameterSet, ParameterValue, PiiKind, PiiMatch, PiiRedactionReport, PlanNode, QueryBuilder,
    QueryCache, QueryCacheStats, QueryExpr, QueryOptions, QueryPlan, QueryPlanner, QueryResult,
    RecalcReport, RedactionReport, RenderDiffReport, SUPPORTED_HWPCTL_ACTIONS, SanitizeOptions,
    SanitizeReport, ScoredSearchHit, SearchHit, TableCellDiff, TextRange, ThreatCategory,
    ThreatFinding, ThreatReport, ThreatSeverity, UndoFrameSummary, canonical_query_hash,
    caret_geometry, compare_png_bytes, diff_documents, eval_cell_formula, eval_cell_formula_value,
    export_doclang, export_doclang_xml, export_otsl_tables, hit_test_point, inspect_document,
    merge_documents, merge_documents_with_policy, parse_doclang, parse_doclang_with_vars,
    recalculate_table, recalculate_table_report, redact_document, redact_pii, rewrite_query,
    run_linear_scan, sanitize_document, sanitize_document_deep, scan_threats, selection_rects,
};
pub use dx::{
    DiagnosticCode, DiagnosticLocale, DiagnosticSeverity, DiagnosticSpan, DocumentStats,
    HwpDiagnostic, HwpDoc, HwpDocBuilder, ImageFitMode, ImageSlotFit, MissingVarPolicy,
    RelatedSpan, RenderFormat, RenderOptions, SaveFormat, SaveOptions, SourceSpan, TemplateContext,
    TemplateEngine, TemplateImage, TemplateOptions, TemplateReport, TemplateSchema, TemplateValue,
    TocEntry, damerau_levenshtein, did_you_mean, did_you_mean_limit, suggest_cli_flag,
    suggest_formula_function, suggest_hwpctl_action, suggest_template_filter,
};
pub use error::{DiagnosticContext, Hwp2xError, Hwp2xResultExt, Result};
pub use interop::{
    EpubOptions, LatexOptions, export_docx, export_epub, export_latex, export_odt, export_rtf,
    parse_docx, parse_odt, parse_rtf,
};
pub use model::diff_patch::{
    CanonicalizeConfig, CanonicalizeReport, DocPatch, ModelDiffConfig, PatchApplyReport,
    PatchError, apply_patch, canonicalize_document, decode_h2mp, encode_h2mp,
    format_document_unified_diff, format_unified_diff, invert_patch,
};
pub use model::{Document, DocumentFormat, DocumentLossless, DocumentVersion};
pub use paint::{
    BackendCapabilities, BackendKind, GlyphOutlineRun, PAINT_IR_SCHEMA_VERSION,
    PAINT_IR_V2_SCHEMA_VERSION, PageLayerTree, PaintBrush, PaintColor, PaintCommand, PaintDocument,
    PaintLayer, PaintOp, PaintPage, PaintPlane, PaintValidator, PathCmd, RenderProfile,
    ReplayPlane, ResourceArena, SceneLayerTree, SelectionRect, TextSourceTable,
    validate_paint_document,
};
pub use parser::forensics_pro::{
    DetectedContainerKind, ForensicFinding, ForensicsConfig, ForensicsReport, ForensicsVerdict,
    ParserForensicsEngine, RiskSeverity,
};
pub use parser::hml::{parse_hml, parse_hml_lossless, parse_hml_lossless_with_limits};
pub use parser::hwp3::{parse_hwp3, parse_hwp3_lossless, parse_hwp3_with_password};
pub use parser::hwp5::{
    parse_hwp5, parse_hwp5_lossless, parse_hwp5_lossless_with_password, parse_hwp5_with_password,
};
pub use parser::hwpx::{parse_hwpx, parse_hwpx_lossless, parse_hwpx_with_password};
pub use parser::{
    detect_format, parse_bytes, parse_bytes_with_password, parse_file, parse_file_with_password,
};
pub use pdf_import::{
    ImportProfile, PdfImportOptions, PdfImportResult, PdfImportStats, PdfResourceProfile,
    import_pdf_bytes, import_pdf_bytes_with_progress,
};
pub use renderer::html_export::epub_pro::{
    ChapterSplitPolicy, PublishedBundle, WebPublishConfig, WebPublishMode, WebPublisherPro,
};
pub use renderer::html_export::{
    FixedHtmlOptions, SemanticHtmlOptions, render_document_lossless_to_semantic_html,
    render_document_to_fixed_html, render_document_to_semantic_html,
    render_paint_document_to_fixed_html,
};
pub use renderer::layout::{layout_document_to_paint_document, layout_lossless_to_paint_document};
pub use renderer::pdf::{PdfRenderOptions, render_paint_document_to_pdf};
pub use renderer::png::{
    render_paint_document_to_pngs, render_paint_page_to_png, render_paint_page_to_png_with_options,
};
pub use renderer::svg::{
    SvgRenderOptions, render_paint_document_to_svg, render_paint_document_to_svg_with_options,
};
pub use renderer::visual_diff_pro::{
    DiagnosticImageKind, DiffImageOwned, DiffImageRef, DiffVerdict, PerceptualDiffReport,
    VisualDiffBundle, VisualDiffConfig, VisualDiffProEngine, VisualDiffThresholds,
};
pub use serializer::archive_pro::cfb_defrag::{
    CfbDefragOptions, CfbDefragOutput, CfbDefragReport, CfbSlackAudit, defragment_cfb,
    defragment_cfb_with_options, inspect_cfb_slack,
};
pub use serializer::{
    HtmlLayoutMode, HtmlOptions, Hwp3SerializeOptions, Hwp5SerializeOptions, HwpxSerializeOptions,
    MarkdownOptions, SerializeFormat, SerializeOptions, preflight_hml, serialize_document,
    serialize_document_lossless, serialize_hml, serialize_hml_lossless, serialize_html,
    serialize_html_lossless, serialize_hwp3, serialize_hwp5, serialize_hwp5_distribution,
    serialize_hwp5_lossless, serialize_hwpx, serialize_hwpx_lossless, serialize_markdown,
    serialize_markdown_lossless,
};
pub use units::{ColorRef, HwpUnit, Margins, RectPx};
pub use validator::pro::{
    AppliedFix, AutoFixOptions, AutoFixReport, FixCategory, KoreanGovConfig, KoreanGovReport,
    ProAuditSummary, auto_fix_document, run_pro_audit, validate_korean_gov_rules,
};
pub use validator::{
    Severity, ValidationFinding, ValidationProfile, ValidationReport, validate_document,
    validate_document_lossless,
};
